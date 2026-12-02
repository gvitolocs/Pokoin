//! `job account-dates [--apply]`
//!
//! The daily sign-up count. Lists every Firebase Auth account and writes one row
//! per account into `public.marketplace_account_dates` (scripts/sql/147): the day
//! it signed up, its last sign-in, its providers, whether its address is verified
//! and whether it is disabled — so "how many accounts came from 3 November, and
//! how many of them came back" is one grouped query on our own database.
//!
//! No real user reference is stored or logged (owner's rule of 2026-12-02): the
//! listing drops uid, email, name and photo while it parses the Firebase payload
//! (`pokoin_accounts::identity::AccountDates`), the table has no key column, and
//! everything this job prints is a count.
//!
//! A dry run by default, unlike the timer jobs that write unconditionally:
//! without `--apply` it lists, counts, prints, and never opens a database
//! connection. `--apply` replaces the whole table in one transaction with one
//! shared `synced_at`. A listing that fails part-way, one that comes back empty,
//! and an unconfigured service account all exit non-zero without writing.
use super::Options;
use anyhow::{bail, Context, Result};
use pokoin_accounts::config::AccountsConfig;
use pokoin_accounts::firebase::ServiceAccount;
use pokoin_accounts::http::{ReqwestTransport, RetryPolicy, SharedTransport};
use pokoin_accounts::identity::{AccountDates, AccountListing, FirebaseAuth};
use pokoin_external::time_util::iso_from_ms;
use serde_json::{json, Value};
use sqlx::PgPool;
use std::collections::BTreeMap;
use std::sync::Arc;

const TABLE: &str = "public.marketplace_account_dates";

/// UTC days of sign-ups a run reports, counting back from the day it ran.
const REPORT_DAYS: usize = 14;

const DAY_MS: i64 = 86_400_000;

const DELETE_SQL: &str = "delete from public.marketplace_account_dates";

/// The whole listing in one statement: five parallel arrays, zipped by `unnest`,
/// plus the `synced_at` every row shares. The timestamps travel as the RFC3339
/// strings Firebase reports and are cast here, and a provider list arrives
/// comma-joined because `AccountDates` only keeps values with no comma in them.
const INSERT_SQL: &str = r#"
insert into public.marketplace_account_dates
    (created_at, last_sign_in_at, provider_ids, email_verified, disabled, synced_at)
select x.created_at::timestamptz,
       nullif(x.last_sign_in_at, '')::timestamptz,
       string_to_array(x.provider_ids, ','),
       x.email_verified,
       x.disabled,
       $6::timestamptz
from unnest($1::text[], $2::text[], $3::text[], $4::boolean[], $5::boolean[])
     as x(created_at, last_sign_in_at, provider_ids, email_verified, disabled)
"#;

/// The bind list of one `--apply` run. Debug-printable on purpose: that is how
/// the test below shows no account identity is anywhere near the statement.
#[derive(Debug, Clone, Default)]
pub(super) struct Params {
    created_at: Vec<String>,
    last_sign_in: Vec<String>,
    provider_ids: Vec<String>,
    email_verified: Vec<bool>,
    disabled: Vec<bool>,
    synced_at: String,
}

impl Params {
    #[cfg(test)]
    fn rows(&self) -> usize {
        self.created_at.len()
    }
}

/// One listing, reduced to the arrays of [`INSERT_SQL`] and stamped with the
/// moment the listing ran.
fn params(rows: &[AccountDates], synced_at_ms: i64) -> Params {
    let mut params = Params {
        synced_at: iso_from_ms(synced_at_ms),
        ..Default::default()
    };
    params.created_at.reserve(rows.len());
    for row in rows {
        params.created_at.push(iso_from_ms(row.created_at_ms));
        // An account that never signed in is an empty string, which the
        // statement turns back into a null column.
        params
            .last_sign_in
            .push(row.last_sign_in_ms.map(iso_from_ms).unwrap_or_default());
        params.provider_ids.push(row.provider_ids.join(","));
        params.email_verified.push(row.email_verified);
        params.disabled.push(row.disabled);
    }
    params
}

/// `YYYY-MM-DD` → sign-ups, for the last `days` UTC days ending at the day of
/// `now_ms`. A day with no sign-up is reported as zero rather than left out, so
/// the series has the length it is asked for.
fn daily_sign_ups(rows: &[AccountDates], now_ms: i64, days: usize) -> Vec<(String, usize)> {
    let mut by_day: BTreeMap<i64, usize> = BTreeMap::new();
    for row in rows {
        *by_day
            .entry(row.created_at_ms.div_euclid(DAY_MS))
            .or_default() += 1;
    }
    let today = now_ms.div_euclid(DAY_MS);
    (0..days)
        .map(|back| today - (days as i64 - 1 - back as i64))
        .map(|day| {
            (
                iso_from_ms(day * DAY_MS).chars().take(10).collect(),
                by_day.get(&day).copied().unwrap_or(0),
            )
        })
        .collect()
}

/// What a run counted. `written` is null on a dry run, where nothing was written.
fn report(listing: &AccountListing, now_ms: i64, apply: bool, written: Option<u64>) -> Value {
    let days = daily_sign_ups(&listing.accounts, now_ms, REPORT_DAYS);
    json!({
        "accounts": listing.accounts.len(),
        "skipped": listing.skipped,
        "signUps": days.iter().cloned().collect::<BTreeMap<_, _>>(),
        "apply": apply,
        "written": written,
        "table": TABLE,
    })
}

/// Listing, then counts, then the write. Every `Err` returns before `write` is
/// reached, and a run without `--apply` returns before it too, so the only path
/// into the table is a complete, non-empty listing.
pub(super) async fn sync<L, LF, W, WF>(apply: bool, now_ms: i64, list: L, write: W) -> Result<Value>
where
    L: FnOnce() -> LF,
    LF: std::future::Future<Output = Result<AccountListing>>,
    W: FnOnce(Params) -> WF,
    WF: std::future::Future<Output = Result<u64>>,
{
    let listing = list().await?;
    if listing.accounts.is_empty() {
        bail!("the Firebase account listing returned 0 accounts, so {TABLE} keeps its previous content");
    }
    if !apply {
        return Ok(report(&listing, now_ms, false, None));
    }
    let written = write(params(&listing.accounts, now_ms)).await?;
    Ok(report(&listing, now_ms, true, Some(written)))
}

/// Delete everything, insert the whole listing, one transaction: a reader sees
/// the old book or the new one, never half of either.
async fn replace(pool: &PgPool, bound: Params) -> Result<u64> {
    let Params {
        created_at,
        last_sign_in,
        provider_ids,
        email_verified,
        disabled,
        synced_at,
    } = bound;
    let mut tx = pool
        .begin()
        .await
        .context("database transaction begin failed")?;
    sqlx::query(DELETE_SQL)
        .execute(&mut *tx)
        .await
        .context("clearing the account dates table failed")?;
    let inserted = sqlx::query(INSERT_SQL)
        .bind(created_at)
        .bind(last_sign_in)
        .bind(provider_ids)
        .bind(email_verified)
        .bind(disabled)
        .bind(synced_at)
        .execute(&mut *tx)
        .await
        .context("inserting the account dates failed")?;
    tx.commit()
        .await
        .context("committing the account dates failed")?;
    Ok(inserted.rows_affected())
}

/// The admin client, or a clear message when the service account is absent — the
/// job then writes nothing.
fn identity_client() -> Result<FirebaseAuth> {
    let config = AccountsConfig::from_env();
    if !config.has_service_account() {
        bail!(
            "the Firebase service account is not configured (FIREBASE_PROJECT_ID, \
             FIREBASE_CLIENT_EMAIL, FIREBASE_PRIVATE_KEY), so {TABLE} keeps its previous content"
        );
    }
    let transport: SharedTransport = Arc::new(ReqwestTransport::new(config.http_timeout));
    let account = ServiceAccount::new(&config, transport.clone())
        .map_err(|error| anyhow::anyhow!("the Firebase service account is unusable: {error}"))?;
    Ok(FirebaseAuth::new(
        &config,
        transport,
        Arc::new(account),
        RetryPolicy::default(),
    ))
}

pub(super) async fn run(options: &Options) -> Result<()> {
    let client = identity_client()?;
    let now = super::now_ms();
    let report = sync(
        options.apply,
        now,
        move || async move {
            client
                .list_account_dates()
                .await
                .map_err(|error| anyhow::anyhow!("the Firebase account listing failed: {error}"))
        },
        move |bound| async move {
            let read = super::read_pool().await?;
            let writer = super::writer_pool(&read).await?;
            replace(&writer, bound).await
        },
    )
    .await?;
    println!("account dates sync complete {report}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// 2025-12-01T10:30:00.123Z, a sign-in of 2025-12-01T14:40Z, and the midnight
    /// every run below is stamped to.
    const CREATED: i64 = 1_764_585_000_123;
    const SIGNED_IN: i64 = 1_764_600_000_000;
    const NOW: i64 = 1_764_633_600_000;

    fn row(created_at_ms: i64, last_sign_in_ms: Option<i64>, providers: &[&str]) -> AccountDates {
        AccountDates {
            created_at_ms,
            last_sign_in_ms,
            provider_ids: providers
                .iter()
                .map(|provider| provider.to_string())
                .collect(),
            email_verified: true,
            disabled: false,
        }
    }

    fn listing(rows: Vec<AccountDates>) -> AccountListing {
        AccountListing {
            accounts: rows,
            skipped: 0,
        }
    }

    /// A write seam that counts the call instead of opening a database: no test
    /// here has a Postgres, which is exactly what the "writes nothing" assertions
    /// are about.
    fn counting_write(
        counter: Arc<AtomicUsize>,
    ) -> impl FnOnce(Params) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<u64>> + 'static>>
    {
        move |params: Params| {
            counter.fetch_add(1, Ordering::SeqCst);
            let rows = params.rows() as u64;
            Box::pin(async move { Ok(rows) })
        }
    }

    #[tokio::test]
    async fn without_apply_it_reports_counts_and_writes_nothing() {
        let writes = Arc::new(AtomicUsize::new(0));
        let rows = vec![row(CREATED, Some(SIGNED_IN), &["password", "google.com"])];
        let report = sync(
            false,
            NOW,
            move || async move { Ok(listing(rows)) },
            counting_write(writes.clone()),
        )
        .await
        .expect("a dry run succeeds");
        assert_eq!(
            writes.load(Ordering::SeqCst),
            0,
            "the listing alone is not permission to write"
        );
        assert_eq!(report["accounts"], 1);
        assert_eq!(report["apply"], false);
        assert_eq!(report["written"], Value::Null);
        assert_eq!(report["signUps"]["2025-12-01"], 1);
        assert_eq!(
            report["signUps"].as_object().expect("object").len(),
            REPORT_DAYS
        );
    }

    #[tokio::test]
    async fn zero_accounts_is_an_error_and_writes_nothing() {
        for apply in [false, true] {
            let writes = Arc::new(AtomicUsize::new(0));
            let error = sync(
                apply,
                NOW,
                move || async move { Ok(listing(Vec::new())) },
                counting_write(writes.clone()),
            )
            .await
            .expect_err("an empty listing is not an empty book");
            assert!(error.to_string().contains(TABLE), "{error}");
            assert_eq!(writes.load(Ordering::SeqCst), 0, "apply={apply}");
        }
    }

    #[tokio::test]
    async fn a_listing_that_fails_part_way_writes_nothing() {
        let writes = Arc::new(AtomicUsize::new(0));
        let error = sync(
            true,
            NOW,
            || async move {
                anyhow::bail!("the Firebase account listing failed: page 3 of 9 was refused")
            },
            counting_write(writes.clone()),
        )
        .await
        .expect_err("half a book exits non-zero");
        assert!(error.to_string().contains("page 3"), "{error}");
        assert_eq!(writes.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn apply_writes_the_whole_listing_in_one_call() {
        let writes = Arc::new(AtomicUsize::new(0));
        let rows = vec![
            row(CREATED, Some(SIGNED_IN), &["password"]),
            row(CREATED - DAY_MS, None, &["google.com"]),
            row(CREATED - 2 * DAY_MS, Some(CREATED), &[]),
        ];
        let expected = rows.len();
        let report = sync(
            true,
            NOW,
            move || async move { Ok(listing(rows)) },
            counting_write(writes.clone()),
        )
        .await
        .expect("the write succeeds");
        assert_eq!(
            writes.load(Ordering::SeqCst),
            1,
            "one transaction, not one per row"
        );
        assert_eq!(report["written"], expected as u64);
        assert_eq!(report["apply"], true);
        assert_eq!(report["accounts"], expected as u64);
    }

    #[tokio::test]
    async fn a_write_that_fails_is_the_run_failing() {
        let rows = vec![row(CREATED, None, &[])];
        sync(
            true,
            NOW,
            move || async move { Ok(listing(rows)) },
            |_bound| {
                Box::pin(
                    async { Err::<u64, _>(anyhow::anyhow!("the database refused the insert")) },
                )
            },
        )
        .await
        .expect_err("the job does not swallow a failed replace");
    }

    #[test]
    fn the_bind_list_is_dates_and_flags_only() {
        let rows = vec![
            row(CREATED, Some(SIGNED_IN), &["password", "google.com"]),
            row(CREATED, None, &[]),
        ];
        let params = params(&rows, NOW);
        assert_eq!(
            params.created_at,
            ["2025-12-01T10:30:00.123Z", "2025-12-01T10:30:00.123Z"]
        );
        assert_eq!(params.last_sign_in, ["2025-12-01T14:40:00Z", ""]);
        assert_eq!(params.provider_ids, ["password,google.com", ""]);
        assert_eq!(params.email_verified, [true, true]);
        assert_eq!(params.disabled, [false, false]);
        assert_eq!(params.synced_at, "2025-12-02T00:00:00Z");
        // Arrays of one length are what `unnest` zips.
        assert_eq!(params.last_sign_in.len(), params.rows());
        assert_eq!(params.provider_ids.len(), params.rows());
        assert_eq!(params.email_verified.len(), params.rows());
        assert_eq!(params.disabled.len(), params.rows());
    }

    #[test]
    fn no_identity_of_an_account_reaches_the_statement() {
        let rows = vec![AccountDates {
            created_at_ms: CREATED,
            last_sign_in_ms: Some(SIGNED_IN),
            provider_ids: vec!["password".into(), "google.com".into()],
            email_verified: true,
            disabled: true,
        }];
        let debug = format!("{:?}", params(&rows, NOW));
        // `email_verified` and `provider_ids` are the only account fields the
        // bind list carries, so the words below name the ones it must not.
        for identity in [
            "uid",
            "localid",
            "local_id",
            "email_address",
            "giuseppe",
            "pokoin-mail.test",
            "giuseppe.test",
            "photo_url",
            "display_name",
            "avatar",
            "hash",
        ] {
            assert!(
                !debug
                    .to_ascii_lowercase()
                    .contains(&identity.to_ascii_lowercase()),
                "the bind list carries {identity:?}: {debug}"
            );
        }
    }

    #[test]
    fn the_millisecond_stamp_becomes_an_rfc3339_timestamptz() {
        let params = params(&[row(CREATED, Some(SIGNED_IN), &[])], NOW);
        assert_eq!(params.created_at[0], "2025-12-01T10:30:00.123Z");
        assert_eq!(params.last_sign_in[0], "2025-12-01T14:40:00Z");
        let params = params(&[], 0);
        assert_eq!(params.synced_at, "1970-01-01T00:00:00Z");
        assert_eq!(params.rows(), 0);
    }

    #[test]
    fn the_report_covers_fourteen_utc_days() {
        let rows = vec![
            row(NOW, None, &[]),
            row(NOW - DAY_MS, None, &[]),
            row(NOW - 13 * DAY_MS, None, &[]),
            row(NOW - 400 * DAY_MS, None, &[]),
        ];
        let days = daily_sign_ups(&rows, NOW, REPORT_DAYS);
        assert_eq!(days.len(), REPORT_DAYS);
        assert_eq!(days[0].0, "2025-11-19");
        assert_eq!(days[REPORT_DAYS - 1].0, "2025-12-02");
        let counts: BTreeMap<&str, usize> = days
            .iter()
            .map(|(day, count)| (day.as_str(), *count))
            .collect();
        assert_eq!(counts["2025-12-02"], 1);
        assert_eq!(counts["2025-12-01"], 1);
        assert_eq!(counts["2025-11-19"], 1);
        assert_eq!(
            counts["2025-11-25"], 0,
            "a day with no sign-up is still a day"
        );
        assert_eq!(
            counts.values().sum::<usize>(),
            3,
            "the 400-day-old account is outside the reported window"
        );
        let report = report(&listing(rows), NOW, false, None);
        assert_eq!(report["accounts"], 4);
        assert_eq!(report["skipped"], 0);
    }

    #[test]
    fn skipped_accounts_are_counted_and_never_stored() {
        let listing = AccountListing {
            accounts: vec![row(CREATED, None, &[])],
            skipped: 7,
        };
        let report = report(&listing, NOW, true, Some(1));
        assert_eq!(report["accounts"], 1);
        assert_eq!(report["skipped"], 7);
        assert_eq!(report["written"], 1);
    }

    #[test]
    fn the_statement_has_no_place_for_an_identity_column() {
        let statement = format!("{DELETE_SQL} {INSERT_SQL}").to_ascii_lowercase();
        for column in [
            "uid",
            "local_id",
            "email_address",
            "display_name",
            "photo_url",
            "phone_number",
        ] {
            assert!(
                !statement.contains(column),
                "the statement mentions {column:?}"
            );
        }
        assert!(statement.contains(TABLE));
        assert_eq!(INSERT_SQL.matches('$').count(), 6);
    }

    #[test]
    fn the_account_dates_job_is_registered() {
        let arm = "\"account-dates\" => account_dates::run(&options).await";
        assert!(include_str!("mod.rs").contains(arm));
    }
}
