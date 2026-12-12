//! The writer connection: one URL from the environment, one connection, the two
//! timeouts, and the one schema the nightly finds.
//!
//! The URL is never an argument and never printed, also not inside an error: every
//! message this crate raises about the connection goes through [`redact`] first.

use std::time::Duration;

use sqlx::postgres::PgConnectOptions;
use sqlx::{Connection, PgConnection, Row};

use crate::derive;

/// The writer URL, read the way `pokoin-rust/apps/newset/src/db.rs` reads it.
pub const WRITER_URL_ENV: &str = "MARKETPLACE_WRITER_DATABASE_URL";
/// One statement of one card must not hold the catalogue for longer than this.
pub const STATEMENT_TIMEOUT: &str = "60s";
/// A row another writer holds is waited for, not fought over.
pub const LOCK_TIMEOUT: &str = "5s";
/// A database that does not answer is not waited for forever either.
pub const CONNECT_SECONDS: u64 = 10;
/// The schema prefix the nightly looks for
/// (`scripts/refresh-all-cardtrader-catalogues.cjs:101`).
pub const MARKETPLACE_PREFIX: &str = "marketplace_";
/// The one value that cannot be a bind parameter, and only after it matched this.
pub const SCHEMA_SHAPE: &str = "^marketplace_[a-z0-9_]+$";
/// The CardTrader source rows of one game, in that game's own schema.
pub const SOURCE_TABLE: &str = "cardtrader_blueprints";
/// The two derived rows, which every game keeps in `public`.
pub const CANDIDATES_TABLE: &str = "marketplace_search_candidates";
pub const CARD_URLS_TABLE: &str = "marketplace_card_urls";
pub const PUBLIC_SCHEMA: &str = "public";

pub fn resolve_url() -> Result<String, String> {
    match std::env::var(WRITER_URL_ENV) {
        Ok(value) if !value.trim().is_empty() => Ok(value.trim().to_string()),
        _ => Err(format!("{WRITER_URL_ENV} is not set")),
    }
}

/// Strips a connection string out of a message, so an error can be printed and
/// journalled safely. The whole URL goes first — host and database name with it —
/// and the userinfo second, for a message that carries the credential alone.
pub fn redact(text: &str, url: &str) -> String {
    let mut out = text.to_string();
    if url.len() > 8 && url.contains("://") {
        out = out.replace(url, "postgres://***");
    }
    if let Some(scheme_end) = url.find("://") {
        if let Some(at) = url[scheme_end + 3..].find('@') {
            let secret = &url[..scheme_end + 3 + at + 1];
            out = out.replace(secret, "postgres://***@");
        }
    }
    out
}

/// A message about the connection, with the URL taken out of it.
fn why(action: &str, url: &str, error: sqlx::Error) -> String {
    redact(&format!("{action}: {error}"), url)
}

/// `^marketplace_[a-z0-9_]+$`: a plain identifier, nothing that needs quoting.
pub fn schema_shape(value: &str) -> bool {
    let Some(rest) = value.strip_prefix(MARKETPLACE_PREFIX) else {
        return false;
    };
    !rest.is_empty() && rest.chars().all(plain_in_schema)
}

fn plain_in_schema(c: char) -> bool {
    c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_'
}

/// One connection to one game database, and the schema its source rows live in.
pub struct Db {
    pub conn: PgConnection,
    pub schema: String,
    url: String,
}

impl Db {
    /// Connect, set the two timeouts, check that the connection is on the database
    /// `--database` named, and find the schema the way the nightly does.
    pub async fn open(database: &str) -> Result<Self, String> {
        let url = resolve_url()?;
        let options = parse_url(&url)?;
        let mut conn = connect(&options, &url).await?;
        for (name, value) in [
            ("statement_timeout", STATEMENT_TIMEOUT),
            ("lock_timeout", LOCK_TIMEOUT),
        ] {
            set_timeout(&mut conn, name, value, &url).await?;
        }
        let actual = current_database(&mut conn, &url).await?;
        if actual != database {
            return Err(format!(
                "this connection is on database `{actual}`, not on `{database}` \
                 as `--database` asked"
            ));
        }
        let schema = find_schema(&mut conn, &url).await?;
        Ok(Self { conn, schema, url })
    }

    /// The CardTrader source rows of this game. The schema is the only identifier
    /// this crate puts into SQL text, and [`Db::open`] has already matched it.
    pub fn source(&self) -> String {
        let schema = self.schema.as_str();
        format!("{schema}.{SOURCE_TABLE}")
    }

    pub fn candidates(&self) -> String {
        format!("{PUBLIC_SCHEMA}.{CANDIDATES_TABLE}")
    }

    pub fn card_urls(&self) -> String {
        format!("{PUBLIC_SCHEMA}.{CARD_URLS_TABLE}")
    }

    /// The rarity keys this schema was projected with.
    pub fn rarity_keys(&self) -> Vec<String> {
        derive::game_rarity_keys(&self.schema)
    }

    /// A message about this connection, with the URL taken out of it.
    pub fn why(&self, action: &str, error: sqlx::Error) -> String {
        why(action, &self.url, error)
    }

    pub async fn begin(&mut self) -> Result<(), String> {
        self.execute("begin transaction").await
    }

    /// The dry run: one transaction for the whole run, and nothing in it writes.
    pub async fn begin_read_only(&mut self) -> Result<(), String> {
        self.execute("begin transaction read only").await
    }

    pub async fn commit(&mut self) -> Result<(), String> {
        self.execute("commit").await
    }

    pub async fn rollback(&mut self) -> Result<(), String> {
        self.execute("rollback").await
    }

    /// A dry run is one read-only transaction for the whole run, and one failed
    /// statement aborts it, so every card opens a savepoint of its own.
    pub async fn savepoint(&mut self) -> Result<(), String> {
        self.execute("savepoint sp_card").await
    }

    /// Back to [`Db::savepoint`], whether the card passed or was refused: the
    /// transaction is still open for the next one.
    pub async fn rollback_to(&mut self) -> Result<(), String> {
        self.execute("rollback to savepoint sp_card").await
    }

    async fn execute(&mut self, sql: &str) -> Result<(), String> {
        let outcome = sqlx::query(sql).execute(&mut self.conn).await;
        match outcome {
            Ok(_) => Ok(()),
            Err(error) => Err(self.why("the transaction failed", error)),
        }
    }
}

fn parse_url(url: &str) -> Result<PgConnectOptions, String> {
    let parsed = url.parse::<PgConnectOptions>();
    match parsed {
        Ok(options) => Ok(options),
        Err(error) => Err(why("cannot parse the writer URL", url, error)),
    }
}

/// Connect within [`CONNECT_SECONDS`]: a database that does not answer is not
/// waited for forever.
async fn connect(options: &PgConnectOptions, url: &str) -> Result<PgConnection, String> {
    let seconds = Duration::from_secs(CONNECT_SECONDS);
    let connected = PgConnection::connect_with(options);
    let tried = tokio::time::timeout(seconds, connected).await;
    match tried {
        Ok(Ok(established)) => Ok(established),
        Ok(Err(error)) => Err(why("cannot connect", url, error)),
        Err(_) => Err(format!(
            "the connection to {WRITER_URL_ENV} did not answer in {CONNECT_SECONDS} s"
        )),
    }
}

async fn set_timeout(
    conn: &mut PgConnection,
    name: &str,
    value: &str,
    url: &str,
) -> Result<(), String> {
    let sql = format!("set {name} = '{value}'");
    let outcome = sqlx::query(&sql).execute(conn).await;
    match outcome {
        Ok(_) => Ok(()),
        Err(error) => Err(why("cannot set a timeout", url, error)),
    }
}

async fn current_database(conn: &mut PgConnection, url: &str) -> Result<String, String> {
    let sql = "select current_database()";
    let outcome = sqlx::query_scalar(sql).fetch_one(conn).await;
    match outcome {
        Ok(actual) => Ok(actual),
        Err(error) => Err(why("cannot read current_database()", url, error)),
    }
}

/// Exactly one schema `marketplace_%` holds a `cardtrader_blueprints` table
/// (`scripts/refresh-all-cardtrader-catalogues.cjs:101`); anything else stops the
/// run, because a second schema would mean a second book to correct.
async fn find_schema(conn: &mut PgConnection, url: &str) -> Result<String, String> {
    let sql = "select table_schema from information_schema.tables \
               where table_name = $1 and table_schema like $2 \
               order by table_schema";
    let pattern = format!("{MARKETPLACE_PREFIX}%");
    let query = sqlx::query(sql);
    let query = query.bind(SOURCE_TABLE).bind(&pattern);
    let outcome = query.fetch_all(conn).await;
    let rows = match outcome {
        Ok(rows) => rows,
        Err(error) => return Err(why("cannot look for the schema", url, error)),
    };
    let mut found: Vec<String> = Vec::new();
    for row in &rows {
        let name = row.try_get::<String, _>(0);
        match name {
            Ok(text) => found.push(text),
            Err(error) => return Err(why("cannot look for the schema", url, error)),
        }
    }
    if found.len() != 1 {
        return Err(many_schemas(found.len()));
    }
    let schema = found[0].clone();
    if !schema_shape(&schema) {
        return Err(format!(
            "the schema `{schema}` does not match {SCHEMA_SHAPE}"
        ));
    }
    Ok(schema)
}

fn many_schemas(found: usize) -> String {
    format!(
        "this database holds {found} schemas with a {SOURCE_TABLE} table; exactly one \
         {MARKETPLACE_PREFIX}% schema is corrected here"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_schema_shape_is_the_one_sql_text_allows() {
        assert!(schema_shape("marketplace_one_piece"));
        assert!(schema_shape("marketplace_magic"));
        assert!(schema_shape("marketplace_1"));
        assert!(!schema_shape("public"));
        assert!(!schema_shape("marketplace"));
        assert!(!schema_shape("marketplace_"));
        assert!(!schema_shape("marketplace_OnePiece"));
        assert!(!schema_shape("marketplace_one-piece"));
        assert!(!schema_shape("MARKETPLACE_MAGIC"));
        assert!(!schema_shape("marketplace_ magic"));
    }

    #[test]
    fn an_error_never_carries_the_url() {
        let url = "postgres://user:secret@127.0.0.1:5432/pokoin_one_piece";
        let text = redact(&format!("cannot connect: {url}"), url);
        assert!(!text.contains("secret"), "{text}");
        assert!(!text.contains("127.0.0.1"), "{text}");
        assert!(!text.contains("pokoin_one_piece"), "{text}");
        assert!(text.contains("postgres://***"), "{text}");
    }

    #[test]
    fn a_message_that_carries_the_credential_alone_loses_it_too() {
        let url = "postgres://user:secret@host/pokoin_one_piece?sslmode=disable";
        let text = redact("cannot parse: postgres://user:secret@", url);
        assert!(!text.contains("secret"), "{text}");
        assert!(text.contains("postgres://***@"), "{text}");
        let plain = redact("password authentication failed", url);
        assert_eq!(plain, "password authentication failed");
    }
}
