//! The writer connection: one URL from the environment, one connection, and the
//! two rules that keep `--apply` off a database it was not meant for.
//!
//! The URL is never an argument and never printed: it reaches `ps` and the
//! journal of whoever looks. Errors go through [`redact`] before they leave.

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
/// The only database `--apply` may write when it is not the test database.
pub const PRODUCTION_DATABASE: &str = "pokoin_marketplace";
/// Migration 149: the table this tool notes into.
pub const NOTES_SQL_FILE: &str = "scripts/sql/149_newset_pipeline_notes.sql";
pub const NOTES_TABLE: &str = "marketplace_card_pipeline_notes";
/// A statement that reads the whole artist book must not be killed by an idle
/// writer, and must not hold a connection forever either.
pub const STATEMENT_TIMEOUT: &str = "600s";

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
    pub fn table(&self, name: &str) -> String {
        format!("\"{}\".{}", self.0, name)
    }
}

/// `NEWSET_SCHEMA`, or `public`. Only a plain identifier is accepted: this value
/// is the one part of a query that cannot be a bind parameter.
pub fn schema_ident() -> Result<Schema, String> {
    let raw = std::env::var(SCHEMA_ENV).unwrap_or_default();
    let value = raw.trim();
    if value.is_empty() {
        return Ok(Schema(DEFAULT_SCHEMA));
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

/// An open connection to the writer, the schema in force, and whether migration
/// 149 has been applied.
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
        let mut conn = PgConnection::connect_with(&options)
            .await
            .map_err(|error| {
                redact(
                    &format!("cannot connect to the marketplace writer: {error}"),
                    &url,
                )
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

    /// The database-name rule for `--apply`, checked on the server so a URL
    /// cannot claim to be something it is not.
    pub async fn require_writable(&mut self) -> Result<(), String> {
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
