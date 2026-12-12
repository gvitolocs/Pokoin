//! The writer connection: one URL from the environment, one connection, and the
//! rules that keep `--apply` off a database it was not meant for and off a session
//! that is not a limited role.
//!
//! The URL is never an argument and never printed: it reaches `ps` and the
//! journal of whoever looks. Errors go through [`redact`] before they leave.

use std::time::Duration;

use sqlx::postgres::PgConnectOptions;
use sqlx::{Connection, PgConnection, Row};

/// The writer URL: what the native jobs and the listing writers use
/// (`MARKETPLACE_WRITER_DATABASE_URL`, AGENTS.md D000021).
pub const WRITER_URL_ENV: &str = "MARKETPLACE_WRITER_DATABASE_URL";
/// A database a test owns, for `tests/newset_flow.rs` and the lead's fixture.
/// Used only when the writer URL is absent, so a nightly that has both writes
/// the real book and never the throwaway one.
pub const TEST_URL_ENV: &str = "NEWSET_TEST_DATABASE_URL";
/// The schema the tool's tables live in. `public` in production; the integration
/// test points it at a throwaway schema of its own.
pub const SCHEMA_ENV: &str = "NEWSET_SCHEMA";
pub const DEFAULT_SCHEMA: &str = "public";
/// How long an `ocr/no_ocr` or `artist/no_illus_line` note keeps a card out of the
/// work lists: OCR is rerun and a card that once showed no credit line may yet
/// have one, so a note that old is a hint, not a verdict. The other reasons —
/// `unknown_name` waits for a human and `no_picture` waits for a picture — never
/// expire on their own.
pub const NOTE_EXPIRY_DAYS: i64 = 30;
/// The only database `--apply` may write when it is not the test database.
pub const PRODUCTION_DATABASE: &str = "pokoin_marketplace";
/// The role that owns the writer book. The nightly writes only as a role that is neither
/// this one nor a member of it, and that cannot widen its own rights: a superuser, a role
/// that may create roles or bypass row security, or a member of `pg_write_all_data` is
/// refused before its first read (migration 154 is the limited login).
pub const OWNER_ROLE: &str = "pokoin_marketplace";
/// How long [`Db::open`] waits for the connection before it gives up: a writer that
/// takes the socket and never answers it must not hold a nightly until morning. Every
/// command of the tool is bounded by it, not only the nightly.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// Migration 152: the table this tool notes into.
pub const NOTES_SQL_FILE: &str = "scripts/sql/152_newset_pipeline_notes.sql";
pub const NOTES_TABLE: &str = "marketplace_card_pipeline_notes";
/// A statement that reads the whole artist book must not be killed by an idle
/// writer, and must not hold a connection forever either.
pub const STATEMENT_TIMEOUT: &str = "600s";
/// The nationalities the western OCR program reads. `french` belongs here because
/// the original script says so: `WESTERN = new Set(['western', 'american',
/// 'french'])` at `scripts/fill-missing-artists-from-ocr-io.js:30`. Anything else
/// — japanese, korean, indonesian, and a set with no expansions row — is footer
/// work.
pub const WESTERN: [&str; 3] = ["western", "american", "french"];

/// Where the URL came from, which is what decides whether a non-production
/// database may be written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UrlSource {
    WriterEnv,
    TestEnv,
}

impl UrlSource {
    pub fn env(self) -> &'static str {
        match self {
            Self::WriterEnv => WRITER_URL_ENV,
            Self::TestEnv => TEST_URL_ENV,
        }
    }
}

/// A catalog table, quoted and schema-qualified for the schema in force. Only
/// [`schema_ident`] produces the inner name, so it cannot carry anything else.
#[derive(Clone, Copy, Debug)]
pub struct Schema(&'static str);

impl Schema {
    /// The schema in force when `NEWSET_SCHEMA` is unset — and the one a test URL
    /// may not write (`Db::require_writable`).
    pub const DEFAULT: Schema = Schema(DEFAULT_SCHEMA);

    pub fn table(&self, name: &str) -> String {
        format!("\"{}\".{}", self.0, name)
    }

    /// The bare name, for `to_regprocedure` and other catalog lookups.
    pub fn name(&self) -> &'static str {
        self.0
    }

    pub fn is_default(&self) -> bool {
        self.0 == DEFAULT_SCHEMA
    }
}

/// `NEWSET_SCHEMA`, or `public`. Only a plain identifier is accepted: this value
/// is the one part of a query that cannot be a bind parameter.
pub fn schema_ident() -> Result<Schema, String> {
    let raw = std::env::var(SCHEMA_ENV).unwrap_or_default();
    let value = raw.trim();
    if value.is_empty() {
        return Ok(Schema::DEFAULT);
    }
    let ok = value.len() <= 63
        && value.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
        && value.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    if !ok {
        return Err(format!(
            "{SCHEMA_ENV} must be a plain table-name identifier, not {value}"
        ));
    }
    Ok(Schema(Box::leak(value.to_string().into_boxed_str())))
}

pub fn resolve_url() -> Result<(String, UrlSource), String> {
    for source in [UrlSource::WriterEnv, UrlSource::TestEnv] {
        if let Ok(value) = std::env::var(source.env()) {
            if !value.trim().is_empty() {
                return Ok((value.trim().to_string(), source));
            }
        }
    }
    Err(format!(
        "neither {} nor {} is set",
        WRITER_URL_ENV, TEST_URL_ENV
    ))
}

/// Strips the userinfo of a connection string from a message, so an error can be
/// printed and journalled safely.
pub fn redact(text: &str, url: &str) -> String {
    let mut out = text.to_string();
    if let Some(scheme_end) = url.find("://") {
        if let Some(at) = url[scheme_end + 3..].find('@') {
            let secret = &url[..scheme_end + 3 + at + 1];
            out = out.replace(secret, "postgres://***@");
        }
    }
    if url.len() > 8 && url.contains("://") {
        out = out.replace(url, "postgres://***");
    }
    out
}

/// The connection, bounded: a writer that takes the socket and never answers it must
/// not hang the command that asked for it. The limit is a parameter rather than
/// [`CONNECT_TIMEOUT`] so a test can pass a fraction of a second and still see the
/// give-up; the caller wraps the message and passes it through [`redact`].
pub async fn connect_bounded(
    options: &PgConnectOptions,
    limit: Duration,
) -> Result<PgConnection, String> {
    match tokio::time::timeout(limit, PgConnection::connect_with(options)).await {
        Ok(connected) => connected.map_err(|error| error.to_string()),
        Err(_) => Err(format!("the writer did not answer within {limit:?}")),
    }
}

/// The one query that answers the role rule: who the session is, and whether it is a
/// superuser, may create roles, may bypass row security, or is, or is a member of,
/// [`OWNER_ROLE`] or `pg_write_all_data`. A role is always a member of itself, so either
/// of those two caught by name is caught by the same answer. Both memberships are asked
/// through `pg_roles` by name, so a server that has neither role answers no rather than
/// failing on a role that is not there.
pub fn role_query() -> String {
    format!(
        "select session_user::text, (select rolsuper or rolcreaterole or rolbypassrls from \
         pg_roles where rolname = session_user) or exists (select 1 from pg_roles r where \
         r.rolname = '{OWNER_ROLE}' and pg_has_role(session_user, r.oid, 'MEMBER')) or \
         exists (select 1 from pg_roles r where r.rolname = 'pg_write_all_data' and \
         pg_has_role(session_user, r.oid, 'MEMBER'))"
    )
}

/// The role rule, decided without a database. An answer that is NULL, or a query that
/// never came back, is a refusal and not a pass: a nightly that cannot tell what it is
/// does not write. The message names the role and never holds the URL.
pub fn role_decision(
    role: &str,
    privileged: Option<bool>,
    source: UrlSource,
    apply: bool,
) -> Result<(), String> {
    // A dry run writes nothing, so its session is not asked about.
    if !apply {
        return Ok(());
    }
    // A test database is the one this tool may write, whatever the session is.
    if source == UrlSource::TestEnv {
        return Ok(());
    }
    let named = match role.trim() {
        "" => "the writer session".to_string(),
        name => format!("the writer session `{name}`"),
    };
    match privileged {
        None => Err(format!(
            "refusing to write: {named} could not be read, and the nightly writes only as a \
             limited role"
        )),
        Some(true) => Err(format!(
            "refusing to write: {named} is the owner role `{OWNER_ROLE}`, a member of it, or has \
             rights beyond a limited role, and the nightly writes only as a limited role"
        )),
        Some(false) => Ok(()),
    }
}

/// An open connection to the writer, the schema in force, and whether migration
/// 152 has been applied.
pub struct Db {
    pub conn: PgConnection,
    pub schema: Schema,
    /// A missing notes table is no notes at all for a read; `--apply` refuses.
    pub notes_exist: bool,
    source: UrlSource,
    url: String,
}

impl Db {
    pub async fn open() -> Result<Self, String> {
        let (url, source) = resolve_url()?;
        let schema = schema_ident()?;
        let options: PgConnectOptions = url
            .parse()
            .map_err(|error| redact(&format!("cannot parse the database URL: {error}"), &url))?;
        let mut conn = connect_bounded(&options, CONNECT_TIMEOUT)
            .await
            .map_err(|error| {
                let why = format!("cannot connect to the marketplace writer: {error}");
                redact(&why, &url)
            })?;
        sqlx::query(&format!("set statement_timeout = '{STATEMENT_TIMEOUT}'"))
            .execute(&mut conn)
            .await
            .map_err(|error| redact(&format!("cannot set the statement timeout: {error}"), &url))?;
        let notes_exist = has_table(&mut conn, &schema, NOTES_TABLE)
            .await
            .map_err(|error| redact(&error, &url))?;
        Ok(Self {
            conn,
            schema,
            notes_exist,
            source,
            url,
        })
    }

    /// Every write path calls this before its first statement.
    pub fn require_notes_table(&self) -> Result<(), String> {
        if self.notes_exist {
            return Ok(());
        }
        Err(format!(
            "{} does not exist, so pipeline notes cannot be written: apply \
             {NOTES_SQL_FILE} on the writer first (the read work lists ran fine \
             without it and treated every card as un-noted)",
            self.schema.table(NOTES_TABLE)
        ))
    }

    /// The role rule for `--apply`, asked of the server before the first read of a
    /// table: the session must be a limited role — not a superuser, not able to widen its
    /// own rights, and neither [`OWNER_ROLE`] nor a member of it. Called only on the write
    /// path, so [`role_decision`] is told `apply` here, and a NULL or failed answer is the
    /// refusal that rule describes.
    pub async fn require_limited_role(&mut self) -> Result<(), String> {
        let row = sqlx::query(&role_query())
            .fetch_optional(&mut self.conn)
            .await
            .map_err(|error| {
                let why = format!("cannot read the writer session: {error}");
                redact(&why, &self.url)
            })?;
        let (role, privileged) = match row {
            Some(row) => {
                let role = row.try_get::<String, _>(0).unwrap_or_default();
                let privileged = row.try_get::<Option<bool>, _>(1).ok().flatten();
                (role, privileged)
            }
            // No row is no answer: the session stays unknown, and unknown refuses.
            None => (String::new(), None),
        };
        role_decision(&role, privileged, self.source, true)
    }

    /// The database-name rule for `--apply`, checked on the server so a URL
    /// cannot claim to be something it is not.
    pub async fn require_writable(&mut self) -> Result<(), String> {
        // The schema rule comes first and asks no query: a test URL pointed at the
        // default schema is refused whatever else is true of the database.
        if self.source == UrlSource::TestEnv && self.schema.is_default() {
            return Err(format!(
                "refusing to write: the URL came from {} and {SCHEMA_ENV} is not set, so the \
                 tool would write into the default schema `{DEFAULT_SCHEMA}` — name a throwaway \
                 schema in {SCHEMA_ENV}, or use {WRITER_URL_ENV} for the real book",
                self.source.env()
            ));
        }
        self.require_notes_table()?;
        let database: String = sqlx::query_scalar("select current_database()")
            .fetch_one(&mut self.conn)
            .await
            .map_err(|error| {
                redact(
                    &format!("cannot read current_database(): {error}"),
                    &self.url,
                )
            })?;
        if database == PRODUCTION_DATABASE || self.source == UrlSource::TestEnv {
            return Ok(());
        }
        Err(format!(
            "refusing to write: this connection is on database `{database}`, not \
             `{PRODUCTION_DATABASE}`, and the URL came from {} rather than \
             {TEST_URL_ENV}",
            self.source.env()
        ))
    }

    pub fn t(&self, name: &str) -> String {
        self.schema.table(name)
    }

    pub fn why(&self, action: &str, error: sqlx::Error) -> String {
        redact(&format!("{action}: {error}"), &self.url)
    }
}

pub async fn has_table(
    conn: &mut PgConnection,
    schema: &Schema,
    table: &str,
) -> Result<bool, String> {
    let found: Option<Option<String>> = sqlx::query_scalar("select to_regclass($1::text)::text")
        .bind(schema.table(table))
        .fetch_optional(conn)
        .await
        .map_err(|error| format!("cannot look for table {table}: {error}"))?;
    Ok(found.flatten().is_some())
}

/// `(text, bigint)` rows, for the small aggregate reads.
pub async fn pairs(conn: &mut PgConnection, sql: &str) -> Result<Vec<(String, i64)>, String> {
    let rows = sqlx::query(sql)
        .fetch_all(conn)
        .await
        .map_err(|error| format!("query failed: {error}"))?;
    Ok(rows
        .iter()
        .map(|row: &sqlx::postgres::PgRow| {
            (
                row.try_get::<String, _>(0).unwrap_or_default(),
                row.try_get::<i64, _>(1).unwrap_or(-1),
            )
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    /// The rule as the write path asks it: the writer URL, with `--apply`.
    fn on_the_writer(role: &str, privileged: Option<bool>) -> Result<(), String> {
        role_decision(role, privileged, UrlSource::WriterEnv, true)
    }

    #[test]
    fn a_connection_string_never_leaves_in_an_error() {
        let url = "postgres://writer:sup3rs3cret@15t.internal:5432/pokoin_marketplace";
        let text = redact(
            &format!("cannot connect to the marketplace writer: {url}"),
            url,
        );
        assert!(!text.contains("sup3rs3cret"), "{text}");
        assert!(!text.contains("writer:sup3rs3cret"), "{text}");
        assert!(text.contains("postgres://***@"), "{text}");
        assert!(text.starts_with("cannot connect to the marketplace writer: "));
        // A message that does not quote the URL at all comes back unchanged.
        let plain = redact("relation does not exist", url);
        assert_eq!(plain, "relation does not exist");
    }

    #[test]
    fn a_schema_name_is_a_plain_identifier_or_nothing() {
        assert_eq!(Schema::DEFAULT.name(), DEFAULT_SCHEMA);
        assert!(Schema::DEFAULT.is_default());
        assert_eq!(
            Schema::DEFAULT.table("x"),
            "\"public\".x",
            "the write target is always schema-qualified"
        );
        assert!(!Schema("scratch_1").is_default());
        assert_eq!(UrlSource::WriterEnv.env(), WRITER_URL_ENV);
        assert_eq!(UrlSource::TestEnv.env(), TEST_URL_ENV);
        assert_eq!(NOTE_EXPIRY_DAYS, 30);
    }

    #[test]
    fn the_western_list_and_the_test_url_env_are_the_ones_the_tool_uses() {
        assert_eq!(WESTERN, ["western", "american", "french"]);
        assert_eq!(PRODUCTION_DATABASE, "pokoin_marketplace");
        assert_eq!(NOTES_TABLE, "marketplace_card_pipeline_notes");
        assert_eq!(NOTES_SQL_FILE, "scripts/sql/152_newset_pipeline_notes.sql");
    }

    #[test]
    fn a_schema_is_always_quoted_and_the_western_list_is_the_shared_one() {
        assert_eq!(Schema("scratch_1").table("x"), "\"scratch_1\".x");
        assert_eq!(WESTERN, ["western", "american", "french"]);
    }

    #[test]
    fn the_role_rule_refuses_everything_above_a_limited_role() {
        // The nightly's own login (migration 154): not a superuser, not the owner and
        // not a member of it.
        assert!(on_the_writer("pokoin_newset_writer", Some(false)).is_ok());
        // The owner itself: a role is a member of itself, so the query answers yes.
        let owner = on_the_writer(OWNER_ROLE, Some(true)).unwrap_err();
        assert!(owner.contains(OWNER_ROLE), "{owner}");
        assert!(owner.contains("limited role"), "{owner}");
        // A member of the owner role, and a superuser: one answer, one refusal, and
        // each names the role it read.
        let member = on_the_writer("pokoin_jobs", Some(true)).unwrap_err();
        assert!(member.contains("pokoin_jobs"), "{member}");
        let superuser = on_the_writer("postgres", Some(true)).unwrap_err();
        assert!(superuser.contains("postgres"), "{superuser}");
        // A NULL answer, and a query that failed: a refusal, never a pass.
        let unknown = on_the_writer("pokoin_newset_writer", None).unwrap_err();
        assert!(unknown.contains("limited role"), "{unknown}");
        // No URL is in any of them, because the rule never sees one.
        assert!(!owner.contains("://"), "{owner}");
    }

    #[test]
    fn the_role_query_asks_for_every_way_a_session_can_be_above_a_limited_role() {
        let sql = role_query();
        for asked in [
            "rolsuper",
            "rolcreaterole",
            "rolbypassrls",
            OWNER_ROLE,
            "pg_write_all_data",
            "pg_has_role",
        ] {
            assert!(sql.contains(asked), "{sql} does not ask for {asked}");
        }
        // One row of two columns, the second the whole answer: the role the message names
        // comes first, so a refusal can say who it read.
        assert!(
            sql.starts_with("select session_user::text,"),
            "{sql} does not lead with the role name"
        );
        // Both memberships are asked through pg_has_role on a row read by name, so a server
        // without one of the two roles answers no instead of failing on a role that is not
        // there.
        assert_eq!(sql.matches("pg_has_role").count(), 2, "{sql}");
    }

    #[test]
    fn the_role_rule_is_asked_only_of_a_write_to_the_real_book() {
        // A dry run writes nothing, so its session is not asked about.
        let dry = role_decision(OWNER_ROLE, Some(true), UrlSource::WriterEnv, false);
        assert!(dry.is_ok());
        // A test database is the one this tool may write, whatever the session is: the
        // owner, and an answer that never came back, both pass there.
        let test = role_decision(OWNER_ROLE, Some(true), UrlSource::TestEnv, true);
        assert!(test.is_ok());
        let blank = role_decision("postgres", None, UrlSource::TestEnv, true);
        assert!(blank.is_ok());
    }

    /// A writer that takes the connection and never answers it: the listener holds
    /// every socket it accepts, so the handshake stalls exactly as a hung writer does.
    #[tokio::test]
    async fn a_connection_that_gets_no_answer_does_not_hang() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("a loopback port");
        let addr = listener.local_addr().expect("the port the listener took");
        let held = Arc::new(std::sync::Mutex::new(Vec::<std::net::TcpStream>::new()));
        let keep = Arc::new(AtomicBool::new(true));
        let worker = {
            let held = Arc::clone(&held);
            let keep = Arc::clone(&keep);
            std::thread::spawn(move || {
                while keep.load(Ordering::Relaxed) {
                    match listener.accept() {
                        Ok((stream, _)) => held.lock().expect("the held sockets").push(stream),
                        Err(_) => break,
                    }
                }
            })
        };
        let options: PgConnectOptions = format!("postgres://newset@{addr}/newset")
            .parse()
            .expect("the loopback URL parses");
        // The limit comes in as a parameter, so the test ends in well under a second
        // instead of waiting out the ten seconds the tool itself allows.
        let limit = Duration::from_millis(50);
        let started = std::time::Instant::now();
        let outcome = connect_bounded(&options, limit).await;
        let elapsed = started.elapsed();
        // The flag and one more connection wake the listener's thread out of `accept`,
        // so the test leaves no thread of its own behind.
        keep.store(false, Ordering::Relaxed);
        let _ = std::net::TcpStream::connect(addr);
        let _ = worker.join();
        let error = outcome.expect_err("a writer that answers nothing is a refusal");
        assert!(error.contains("did not answer"), "{error}");
        let seconds = elapsed.as_secs();
        assert!(seconds < 2, "the limit was not honoured: {elapsed:?}");
    }
}
