//! The database half: every table of one UTC day, read in a single read-only
//! transaction and written as `<table>.csv.gz` with the identity columns keyed.

use std::io::Write;
use std::path::Path;

use flate2::write::GzEncoder;
use flate2::Compression;
use futures_util::TryStreamExt;
use sqlx::postgres::PgPoolOptions;
use sqlx::{PgConnection, PgPool, Row};

use crate::columns::{self, Policy, Table};
use crate::csv;
use crate::day::Day;
use crate::out;
use crate::salt::Salt;

pub const STATEMENT_TIMEOUT: &str = "600s";

/// The read URL, in the order the other batch jobs use. Never take a URL on the
/// command line: it reaches `ps` and the journal of whoever looks.
pub fn database_url(from_env: Option<&str>) -> Result<String, String> {
    let names: &[&str] = match from_env {
        Some(name) => &[name],
        None => &[
            "UX_COLLECT_DATABASE_URL",
            "MARKETPLACE_DATABASE_URL",
            "MARKETPLACE_WRITER_DATABASE_URL",
        ],
    };
    names
        .iter()
        .find_map(|name| {
            std::env::var(name)
                .ok()
                .filter(|value| !value.trim().is_empty())
        })
        .map(|value| value.trim().to_string())
        .ok_or_else(|| format!("none of {} is set", names.join(", ")))
}

/// One connection, read-only: the job must not be able to write, whatever it
/// logs in as.
pub async fn connect(url: &str) -> Result<PgPool, String> {
    PgPoolOptions::new()
        .max_connections(1)
        .acquire_timeout(std::time::Duration::from_secs(30))
        .connect(url)
        .await
        .map_err(|error| redact(&error.to_string(), url))
}

/// Strips the userinfo and any `password=` pair of a connection string, so an
/// error can be printed and journalled safely.
pub fn redact(text: &str, url: &str) -> String {
    let mut out = text.to_string();
    if let Some(scheme_end) = url.find("://") {
        if let Some(at) = url[scheme_end + 3..].find('@') {
            let secret = &url[..scheme_end + 3 + at + 1];
            out = out.replace(secret, "***");
        }
    }
    for needle in ["password", "sslpassword"] {
        let Some(pos) = out.find(needle) else {
            continue;
        };
        let Some(equal) = out[pos..].find('=') else {
            continue;
        };
        let value = &out[pos + equal + 1..];
        let end = value.find(['&', ' ', '"', '\'']).unwrap_or(value.len());
        out.replace_range(pos + equal + 1..pos + equal + 1 + end, "***");
    }
    out
}

fn quote_ident(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

/// One column as text. A `timestamptz` is read back in UTC rather than in the
/// session zone, so exports of different days stay comparable.
fn text_cast(column: &str, data_type: &str) -> String {
    let ident = quote_ident(column);
    if data_type == "timestamp with time zone" {
        format!("({ident} at time zone 'utc')::text")
    } else {
        format!("{ident}::text")
    }
}

fn unclassified(spec: &Table, column: &str) -> String {
    format!(
        "{}.{} is neither kept, replaced, dropped, read as a path nor read as json: classify it in columns.rs",
        spec.name, column
    )
}

/// The kept and keyed columns of a table, in database order.
pub fn exported(spec: &Table, live: &[(String, String)]) -> Result<Vec<(String, String)>, String> {
    let mut out = Vec::new();
    for (column, data_type) in live {
        match columns::policy(spec, column).ok_or_else(|| unclassified(spec, column))? {
            Policy::Drop => {}
            Policy::Keep | Policy::Replace | Policy::Path | Policy::Json(_) => {
                out.push((column.clone(), data_type.clone()))
            }
        }
    }
    if out.is_empty() {
        return Err(format!("{} keeps no column", spec.name));
    }
    Ok(out)
}

/// The export query of one table: dropped columns are never selected, the day
/// filter is bound as parameters.
pub fn select_sql(spec: &Table, live: &[(String, String)]) -> Result<String, String> {
    let chosen = exported(spec, live)?;
    let selects = chosen
        .iter()
        .enumerate()
        .map(|(index, (column, data_type))| {
            format!(
                "{} as {}",
                text_cast(column, data_type),
                quote_ident(&format!("c{index}"))
            )
        })
        .collect::<Vec<_>>()
        .join(", ");
    let filter = match spec.time_column {
        Some(column) if live.iter().any(|(name, _)| name == column) => {
            let ident = quote_ident(column);
            format!(" where {ident} >= $1::timestamptz and {ident} < $2::timestamptz")
        }
        Some(column) => return Err(format!("{} has no column {column}", spec.name)),
        None => String::new(),
    };
    Ok(format!(
        "select {selects} from public.{}{filter}",
        quote_ident(spec.name)
    ))
}

#[derive(Clone, Debug, Default)]
pub struct FileStat {
    pub name: String,
    pub rows: u64,
    pub bytes: u64,
}

#[derive(Clone, Debug, Default)]
pub struct DbOutcome {
    pub files: Vec<FileStat>,
    /// `<table>: <reason>`, for every table that did not make it.
    pub errors: Vec<String>,
}

/// Exports every table of `day` in one snapshot. Each table runs under its own
/// savepoint, so a table that fails mid-read costs only itself and the others
/// still read at the same instant.
pub async fn export_all(pool: &PgPool, day: &Day, salt: &Salt, dir: &Path, url: &str) -> DbOutcome {
    let mut outcome = DbOutcome::default();
    let mut tx = match pool.begin().await {
        Ok(tx) => tx,
        Err(error) => {
            outcome
                .errors
                .push(format!("begin: {}", redact(&error.to_string(), url)));
            return outcome;
        }
    };
    for setup in [
        "SET TRANSACTION READ ONLY".to_string(),
        format!("set local statement_timeout = '{STATEMENT_TIMEOUT}'"),
        "set local timezone = 'UTC'".to_string(),
    ] {
        if let Err(error) = sqlx::query(&setup).execute(&mut *tx).await {
            outcome
                .errors
                .push(format!("setup: {}", redact(&error.to_string(), url)));
            return outcome;
        }
    }
    let bounds = day.bounds();
    let stamps = [Day::stamp(bounds.start), Day::stamp(bounds.end)];
    for spec in columns::TABLES {
        let savepoint = format!("sp_{}", spec.name);
        if let Err(error) = sqlx::query(&format!("savepoint {savepoint}"))
            .execute(&mut *tx)
            .await
        {
            outcome.errors.push(format!(
                "{}: {}",
                spec.name,
                redact(&error.to_string(), url)
            ));
            continue;
        }
        match export_one(&mut tx, spec, &stamps, salt, dir).await {
            Ok(stat) => {
                outcome.files.push(stat);
                let _ = sqlx::query(&format!("release savepoint {savepoint}"))
                    .execute(&mut *tx)
                    .await;
            }
            Err(reason) => {
                outcome.errors.push(reason);
                let _ = sqlx::query(&format!("rollback to savepoint {savepoint}"))
                    .execute(&mut *tx)
                    .await;
            }
        }
    }
    if let Err(error) = tx.commit().await {
        outcome
            .errors
            .push(format!("commit: {}", redact(&error.to_string(), url)));
    }
    outcome
}

async fn export_one(
    tx: &mut PgConnection,
    spec: &Table,
    stamps: &[String; 2],
    salt: &Salt,
    dir: &Path,
) -> Result<FileStat, String> {
    let found: Option<String> = sqlx::query("select to_regclass($1)::text")
        .bind(format!("public.{}", spec.name))
        .fetch_one(&mut *tx)
        .await
        .map_err(|error| error.to_string())?
        .try_get::<Option<String>, _>(0)
        .map_err(|error| error.to_string())?;
    if found.is_none() {
        return Err(format!(
            "missing table pokoin_marketplace.public.{}",
            spec.name
        ));
    }
    let live = live_columns(tx, spec.name).await?;
    if live.is_empty() {
        return Err(format!("{} has no columns", spec.name));
    }
    let chosen = exported(spec, &live)?;
    let sql = select_sql(spec, &live)?;
    let name = format!("{}.csv.gz", spec.name);
    let mut file = out::create_partial(dir, &name)?;
    let mut rows = 0u64;
    let write = |error: &std::io::Error| format!("{}: {error}", name);
    {
        let mut encoder = GzEncoder::new(file.borrow(), Compression::default());
        let header = csv::encode_record(
            &chosen
                .iter()
                .map(|(column, _)| Some(column.clone()))
                .collect::<Vec<_>>(),
        );
        encoder
            .write_all(header.as_bytes())
            .map_err(|error| write(&error))?;
        let mut query = sqlx::query(&sql);
        if spec.time_column.is_some() {
            query = query.bind(stamps[0].as_str()).bind(stamps[1].as_str());
        }
        let mut stream = query.fetch(&mut *tx);
        while let Some(row) = stream.try_next().await.map_err(|error| error.to_string())? {
            let mut record = Vec::with_capacity(chosen.len());
            for (index, (column, _)) in chosen.iter().enumerate() {
                let value = row
                    .try_get::<Option<String>, _>(index)
                    .map_err(|error| error.to_string())?;
                let policy =
                    columns::policy(spec, column).ok_or_else(|| unclassified(spec, column))?;
                record.push(crate::redact::cell(salt, policy, value));
            }
            csv::write_record(&mut encoder, &record).map_err(|error| write(&error))?;
            rows += 1;
        }
        drop(stream);
        encoder.finish().map_err(|error| write(&error))?;
    }
    let bytes = file.finish()?;
    Ok(FileStat { name, rows, bytes })
}

async fn live_columns(tx: &mut PgConnection, table: &str) -> Result<Vec<(String, String)>, String> {
    let rows = sqlx::query(
        "select column_name, data_type from information_schema.columns
         where table_schema = 'public' and table_name = $1 order by ordinal_position",
    )
    .bind(table)
    .fetch_all(&mut *tx)
    .await
    .map_err(|error| format!("information_schema: {error}"))?;
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        out.push((
            row.try_get::<String, _>(0)
                .map_err(|error| error.to_string())?,
            row.try_get::<String, _>(1)
                .map_err(|error| error.to_string())?,
        ));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::columns::table;

    fn live(columns: &[(&str, &str)]) -> Vec<(String, String)> {
        columns
            .iter()
            .map(|(name, kind)| (name.to_string(), kind.to_string()))
            .collect()
    }

    #[test]
    fn a_url_is_read_from_a_named_environment_variable_only() {
        let error = database_url(Some("UX_COLLECT_TEST_ABSENT_URL")).expect_err("unset");
        assert_eq!(error, "none of UX_COLLECT_TEST_ABSENT_URL is set");
        assert!(
            !error.contains("://"),
            "the error quoted a connection string: {error}"
        );
    }

    #[test]
    fn a_url_that_is_only_spaces_is_not_a_url() {
        std::env::set_var("UX_COLLECT_TEST_BLANK_URL", "   ");
        let error = database_url(Some("UX_COLLECT_TEST_BLANK_URL")).expect_err("blank");
        assert!(error.contains("is set"), "{error}");
        std::env::remove_var("UX_COLLECT_TEST_BLANK_URL");
    }

    #[test]
    fn a_connection_string_never_survives_into_an_error() {
        let url =
            "postgres://pokoin_read:s3cr3t-word@127.0.0.1:25432/pokoin_marketplace?sslmode=require";
        let text = format!("connection to {url} failed: password authentication failed for user \"pokoin_read\" (password=s3cr3t-word)");
        let redacted = redact(&text, url);
        assert!(!redacted.contains("s3cr3t-word"), "{redacted}");
        assert!(!redacted.contains("pokoin_read@"), "{redacted}");
        assert!(redacted.contains("***"), "{redacted}");
        assert!(
            redacted.contains("failed"),
            "the message lost its meaning: {redacted}"
        );
    }

    #[test]
    fn a_redaction_survives_a_url_without_a_password() {
        let url = "postgres://localhost/db";
        assert_eq!(redact("no secret here", url), "no secret here");
        assert_eq!(
            redact("password=hunter2 in text", "postgres://u:p@h/d"),
            "password=*** in text"
        );
    }

    #[test]
    fn a_dropped_column_is_never_selected() {
        let spec = table("marketplace_buy_orders").expect("table");
        let live = live(&[
            ("id", "uuid"),
            ("buyer_uid", "text"),
            ("buyer_name", "text"),
            ("card_id", "uuid"),
            ("created_at", "timestamp with time zone"),
        ]);
        let chosen = exported(spec, &live).expect("classified");
        let names = chosen
            .iter()
            .map(|(name, _)| name.as_str())
            .collect::<Vec<_>>();
        assert_eq!(names, vec!["id", "buyer_uid", "card_id", "created_at"]);
        let sql = select_sql(spec, &live).expect("sql");
        assert!(!sql.contains("buyer_name"), "{sql}");
        assert!(!sql.contains("where"), "a full copy is not filtered: {sql}");
        assert!(sql.contains("from public.\"marketplace_buy_orders\""));
    }

    #[test]
    fn a_day_table_is_filtered_between_the_two_midnights() {
        let spec = table("marketplace_card_events").expect("table");
        let live = live(&[
            ("id", "uuid"),
            ("user_uid", "text"),
            ("card_id", "uuid"),
            ("event_type", "text"),
            ("weight", "double precision"),
            ("metadata", "jsonb"),
            ("occurred_at", "timestamp with time zone"),
            ("ct_id", "text"),
        ]);
        let sql = select_sql(spec, &live).expect("sql");
        assert!(
            sql.contains(
                "where \"occurred_at\" >= $1::timestamptz and \"occurred_at\" < $2::timestamptz"
            ),
            "{sql}"
        );
        // a timestamptz is written in UTC whatever the session zone is
        assert!(
            sql.contains("(\"occurred_at\" at time zone 'utc')::text"),
            "{sql}"
        );
        assert!(sql.contains("\"metadata\"::text"), "{sql}");
    }

    #[test]
    fn a_column_nobody_classified_names_itself_and_refuses_the_table() {
        let spec = table("news_events").expect("table");
        let live = live(&[
            ("created_at", "timestamp with time zone"),
            ("ip_addr", "inet"),
        ]);
        let error = exported(spec, &live).expect_err("must refuse");
        assert_eq!(
            error,
            "news_events.ip_addr is neither kept, replaced, dropped, read as a path nor read as json: classify it in columns.rs"
        );
        let error = select_sql(spec, &live).expect_err("must refuse");
        assert!(error.contains("news_events.ip_addr"), "{error}");
    }

    #[test]
    fn a_path_or_json_column_is_selected_like_any_kept_one() {
        let spec = table("marketplace_card_events").expect("table");
        let events = live(&[
            ("metadata", "jsonb"),
            ("occurred_at", "timestamp with time zone"),
        ]);
        let chosen = exported(spec, &events).expect("classified");
        assert_eq!(
            chosen
                .iter()
                .map(|(name, _)| name.as_str())
                .collect::<Vec<_>>(),
            vec!["metadata", "occurred_at"],
            "the rules run on the value, not on whether the column is read"
        );
        let news = live(&[
            ("article_path", "text"),
            ("created_at", "timestamp with time zone"),
        ]);
        assert!(select_sql(table("news_events").expect("table"), &news)
            .expect("sql")
            .contains("\"article_path\"::text"));
    }

    #[test]
    fn a_missing_time_column_is_an_error_rather_than_a_whole_table_copy() {
        let spec = table("scan_sessions").expect("table");
        let live = live(&[("id", "uuid"), ("seller_uid", "text"), ("status", "text")]);
        let error = select_sql(spec, &live).expect_err("must refuse");
        assert_eq!(error, "scan_sessions has no column created_at");
    }

    #[test]
    fn a_table_that_keeps_nothing_is_an_error() {
        let spec = table("marketplace_user_carts").expect("table");
        let live = live(&[("items", "jsonb"), ("saved", "jsonb")]);
        let error = exported(spec, &live).expect_err("must refuse");
        assert_eq!(error, "marketplace_user_carts keeps no column");
    }

    #[test]
    fn an_identifier_with_a_quote_in_it_stays_one_identifier() {
        assert_eq!(quote_ident("card_id"), "\"card_id\"");
        assert_eq!(quote_ident("ev\"il"), "\"ev\"\"il\"");
    }

    #[test]
    fn every_archived_table_builds_a_query_against_its_own_declared_columns() {
        for spec in columns::TABLES {
            let live = live(
                &spec
                    .columns
                    .iter()
                    .map(|(name, _)| (*name, "text"))
                    .collect::<Vec<_>>(),
            );
            let sql =
                select_sql(spec, &live).unwrap_or_else(|error| panic!("{}: {error}", spec.name));
            let chosen = exported(spec, &live).expect("classified");
            assert_eq!(
                sql.matches("::text").count(),
                chosen.len(),
                "{}: {}",
                spec.name,
                sql
            );
            if spec.time_column.is_some() {
                assert!(sql.contains("$1::timestamptz"), "{}: {}", spec.name, sql);
            }
        }
    }
}
