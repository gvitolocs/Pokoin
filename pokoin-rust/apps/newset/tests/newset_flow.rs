//! The four subcommands, end to end, against a throwaway schema.
//!
//! This test only runs with `NEWSET_TEST_DATABASE_URL` set to a database the
//! runner owns; without it every subcommand would have nothing to read, so the
//! test prints the skip line and passes — a missing database is not a failing
//! change. The lead runs it against a copy of the nezopt writer.
//!
//! The schema is random, is dropped by [`Fixture::drop_schema`] at the end of the
//! happy path and by the `Drop` of [`Fixture`] — which also runs while a failing
//! assertion unwinds. Both paths carry the URL, not a session: a connection
//! belongs to the runtime that opened it, and a test that has stopped polling its
//! own cannot drive it from another thread. The tool reaches the schema through
//! `NEWSET_SCHEMA`, so the SQL that runs against `public` in production is what
//! is exercised here.

use std::path::Path;
use std::process::Command as Exec;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use newset::db::PRODUCTION_DATABASE;
use sqlx::postgres::PgConnectOptions;
use sqlx::{Connection, PgConnection, Row};

const BIN: &str = env!("CARGO_BIN_EXE_pokoin-newset");
const WESTERN: &str = "Test Set";
const OTHER: &str = "Test JP Set";
const PLACEHOLDER: &str = "newset_flow_placeholder";
/// How long the teardown may take before the fixture stops waiting on it: a
/// schema left behind is a nuisance, a test that never ends is worse.
const TEARDOWN_SECONDS: u64 = 30;

fn test_url() -> Option<String> {
    std::env::var("NEWSET_TEST_DATABASE_URL")
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

/// Run the built binary the way the nightly does: the URL only ever in the
/// environment, never in argv. Returns the exit status and both streams.
fn newset(url: &str, schema: &str, writer_url: Option<&str>, args: &[&str]) -> (i32, String) {
    let mut command = Exec::new(BIN);
    command
        .args(args)
        .env("NEWSET_SCHEMA", schema)
        .env("NEWSET_TEST_DATABASE_URL", url)
        .env_remove("MARKETPLACE_WRITER_DATABASE_URL");
    if let Some(writer) = writer_url {
        command.env("MARKETPLACE_WRITER_DATABASE_URL", writer);
    }
    let output = command.output().expect("pokoin-newset runs");
    let mut text = String::from_utf8_lossy(&output.stdout).to_string();
    text.push_str(&String::from_utf8_lossy(&output.stderr));
    (output.status.code().unwrap_or(-1), text)
}

/// A schema of our own, its connection, and the directory its output files go
/// in. Dropping it removes both, panic or not.
struct Fixture {
    schema: String,
    /// What the teardown reconnects with. A `PgConnection` belongs to the runtime
    /// that opened it: driven from another thread by a test that has stopped
    /// polling that runtime, its reply is never read and the teardown hangs.
    url: String,
    conn: Option<PgConnection>,
    dir: std::path::PathBuf,
    /// Set once the schema is gone, so the `Drop` does not report it twice.
    dropped: bool,
}

impl Fixture {
    async fn open(url: &str) -> Result<Fixture, String> {
        let options: PgConnectOptions = url
            .parse()
            .map_err(|error| format!("the test URL does not parse: {error}"))?;
        let conn = PgConnection::connect_with(&options)
            .await
            .map_err(|error| format!("cannot connect to the test database: {error}"))?;
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|value| value.as_nanos())
            .unwrap_or(0);
        let schema = format!("newset_flow_{nanos}_{}", std::process::id());
        let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(&schema);
        std::fs::create_dir_all(&dir).map_err(|error| format!("cannot make {dir:?}: {error}"))?;
        let mut fixture = Fixture {
            schema,
            url: url.to_string(),
            conn: Some(conn),
            dir,
            dropped: false,
        };
        // A fixture that is never returned has no `Drop` to run, so the schema a
        // failed `create` left behind is removed here.
        if let Err(error) = fixture.create().await {
            fixture.drop_schema().await;
            return Err(error);
        }
        Ok(fixture)
    }

    fn conn(&mut self) -> Result<&mut PgConnection, String> {
        self.conn
            .as_mut()
            .ok_or_else(|| "the fixture connection is already closed".to_string())
    }

    async fn run(&mut self, sql: &str) -> Result<(), String> {
        let conn = self.conn()?;
        // raw_sql speaks the simple protocol, so one call can carry the whole
        // migration file, its `do $$ … $$;` block included.
        sqlx::raw_sql(sql)
            .execute(conn)
            .await
            .map_err(|error| format!("fixture sql failed: {error}\n---\n{sql}"))?;
        Ok(())
    }

    /// One column, as text.
    async fn texts(&mut self, sql: &str) -> Result<Vec<String>, String> {
        let rows = sqlx::query(sql)
            .fetch_all(self.conn()?)
            .await
            .map_err(|error| format!("fixture read failed: {error}\n---\n{sql}"))?;
        Ok(rows
            .iter()
            .map(|row| {
                row.try_get::<String, _>(0).unwrap_or_else(|_| {
                    row.try_get::<i64, _>(0)
                        .map(|value| value.to_string())
                        .unwrap_or_default()
                })
            })
            .collect())
    }

    async fn create(&mut self) -> Result<(), String> {
        let schema = self.schema.clone();
        let notes = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../scripts/sql/152_newset_pipeline_notes.sql"
        ))
        .expect("152 is in the repository")
        .replace("public.", &format!("\"{schema}\"."));
        self.run(&format!("create schema \"{schema}\"")).await?;
        self.run(&DDL.replace(PLACEHOLDER, &schema)).await?;
        // After the blueprints: 152 references them, and it is the migration the
        // tool will meet in production, not a copy of it.
        self.run(&notes).await?;
        self.run(&seed(&schema)).await
    }

    fn path(&self, name: &str) -> String {
        self.dir.join(name).to_string_lossy().to_string()
    }

    /// End the test's own session. While it lives it is a second session holding
    /// locks on the schema, and the drop waits for them.
    async fn close_conn(&mut self) {
        let Some(conn) = self.conn.take() else {
            return;
        };
        if let Err(error) = conn.close().await {
            eprintln!("newset fixture: the test session did not close cleanly: {error}");
        }
    }

    /// Drop the schema from the runtime that can await it, then say what happened.
    /// The `Drop` below is the same teardown for a test that never gets here.
    async fn drop_schema(&mut self) {
        let outcome = self.teardown().run().await;
        self.dropped = outcome.is_ok();
        report_teardown(&self.schema, outcome);
    }

    /// The teardown, owned, so that either the test or the `Drop` thread can run
    /// it on the runtime they are on.
    fn teardown(&self) -> Teardown {
        Teardown {
            url: self.url.clone(),
            schema: self.schema.clone(),
        }
    }
}

/// What a teardown needs, by value: the URL to reconnect with and the schema to
/// remove.
struct Teardown {
    url: String,
    schema: String,
}

impl Teardown {
    /// Open a session of our own, drop the schema over it, close it — the whole of
    /// it inside [`TEARDOWN_SECONDS`], so this cannot hang.
    async fn run(self) -> Result<(), String> {
        let Teardown { url, schema } = self;
        let sql = format!("drop schema if exists \"{schema}\" cascade");
        let work = async move {
            let options: PgConnectOptions = url
                .parse()
                .map_err(|error| format!("the test URL does not parse: {error}"))?;
            let mut conn = PgConnection::connect_with(&options)
                .await
                .map_err(|error| format!("the teardown could not connect: {error}"))?;
            let dropped = sqlx::query(&sql)
                .execute(&mut conn)
                .await
                .map(|_| ())
                .map_err(|error| format!("{error}"));
            let _ = conn.close().await;
            dropped
        };
        match tokio::time::timeout(Duration::from_secs(TEARDOWN_SECONDS), work).await {
            Ok(result) => result,
            Err(_) => Err(format!(
                "the teardown did not answer in {TEARDOWN_SECONDS} s"
            )),
        }
    }
}

/// The one place the fixture's outcome is said out loud, so the test and the
/// unwinding `Drop` report the same way. Never panics.
fn report_teardown(schema: &str, outcome: Result<(), String>) {
    match outcome {
        Ok(()) => println!("newset fixture: schema {schema} dropped"),
        Err(why) => eprintln!("newset fixture: the schema {schema} was left behind: {why}"),
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let schema = self.schema.clone();
        let dir = self.dir.clone();
        // The test's session is not driven from here: its socket belongs to the
        // test reactor, which by now has stopped polling it, so the answer to
        // anything sent over it would never be read. Releasing it closes it.
        self.conn = None;
        if !self.dropped {
            let teardown = self.teardown();
            // Drop cannot await, so the teardown gets its own current-thread
            // runtime, its own connection and its own deadline; a panic that
            // unwinds into here still drops the schema.
            let joined = std::thread::spawn(move || {
                let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                else {
                    return Err("no runtime for the teardown".to_string());
                };
                runtime.block_on(teardown.run())
            })
            .join();
            let outcome = match joined {
                Ok(result) => result,
                Err(_) => Err("the teardown thread panicked".to_string()),
            };
            report_teardown(&schema, outcome);
        }
        std::fs::remove_dir_all(&dir).ok();
    }
}

/// The catalog tables the tool reads, with only the columns its queries name.
const DDL: &str = r#"
create table "newset_flow_placeholder".pokoin_pokemon_expansions (
    expansion_id bigint primary key,
    name text not null,
    code text not null default '',
    nationality text not null default ''
);
create table "newset_flow_placeholder".pokoin_pokemon_blueprints (
    id bigint primary key,
    name text not null default '',
    cdn_object_key text not null default '',
    card_market_ids jsonb
);
create table "newset_flow_placeholder".marketplace_cards (
    ct_id bigint primary key,
    card_id bigint,
    name text not null default '',
    set_name text not null default '',
    card_number text not null default '',
    item_kind text not null default 'single',
    product_type text not null default 'card',
    imported_at timestamptz
);
create table "newset_flow_placeholder".marketplace_blueprint_artists (
    blueprint_id bigint primary key,
    ct_id bigint not null,
    artist text not null default '',
    illustrator text not null default '',
    normalized_artist text not null default '',
    source text not null default '',
    source_card_id text not null default '',
    source_url text not null default '',
    confidence numeric,
    match_reason text not null default '',
    raw_metadata jsonb not null default '{}'::jsonb
);
create table "newset_flow_placeholder".marketplace_card_ocr (
    card_id text not null,
    leftover_id bigint,
    text text not null default '',
    ok boolean not null default true
);
create table "newset_flow_placeholder".marketplace_search_candidates (
    ct_id bigint primary key,
    card_id bigint,
    version text not null default ''
);
create table "newset_flow_placeholder".marketplace_leftover_art_layouts (
    ct_id bigint primary key
);
create table "newset_flow_placeholder".pokoin_printing_cm_links (
    public_id bigint primary key
);
create table "newset_flow_placeholder".marketplace_cm_verified_links (
    blueprint_id bigint primary key,
    confidence text not null default ''
);
create table "newset_flow_placeholder".marketplace_cm_product_parsing (
    blueprint_id bigint primary key,
    match_status text not null default ''
);
-- What the artist step is supposed to call after it writes: the real one
-- denormalizes counts onto the card rows, this one only records that it ran.
create table "newset_flow_placeholder".newset_flow_refresh_calls (
    called_at timestamptz not null default now()
);
create function "newset_flow_placeholder".refresh_marketplace_artist_card_counts()
returns void language plpgsql as $$
begin
    insert into "newset_flow_placeholder".newset_flow_refresh_calls default values;
end
$$;
"#;

/// One card per decision the pipeline can reach:
///
/// | ct_id | set | picture | OCR | artist row |
/// |-------|-----|---------|-----|------------|
/// | 9101 | western | yes | the real credit sample | no |
/// | 9102 | western | yes | credit + set-code junk | no (3 rows exist, none vote) |
/// | 9103 | western | yes | no credit line | no |
/// | 9104 | western | yes | empty | no |
/// | 9105 | western | no | none | no |
/// | 9106 | western | yes | none | yes |
/// | 9111 | japanese | yes | none | no |
/// | 9201..9203 | seed | yes | credit | yes — three votes for `Kouki Saitou` |
/// | 9211..9213 | seed | yes | junk credit | yes — three rows, `ocr_illus` and
///   `same_artwork`, so zero votes |
///
/// 9201..9203 and 9211..9213 differ only in the `source` of their artist rows, and
/// that is the point: a name this tool or CLIP wrote is not evidence, so the first
/// name is accepted and the second stays `unknown_name`.
fn seed(schema: &str) -> String {
    let cards = [
        (
            9101i64,
            WESTERN,
            "Pikachu",
            "7/10 Illustration Rare",
            Some("objects/9101.jpg"),
        ),
        (9102, WESTERN, "Charizard", "8/10", Some("objects/9102.jpg")),
        (9103, WESTERN, "Bulbasaur", "9/10", Some("objects/9103.jpg")),
        (9104, WESTERN, "Squirtle", "10/10", Some("objects/9104.jpg")),
        (9105, WESTERN, "Caterpie", "11/10", None),
        (9106, WESTERN, "Weedle", "12/10", Some("objects/9106.jpg")),
        (9111, OTHER, "Pichu", "1/28", Some("objects/9111.jpg")),
    ];
    let western = WESTERN;
    let other = OTHER;
    let mut blueprints = String::new();
    let mut rows = String::new();
    for (ct, set, name, num, key) in cards {
        let picture = match key {
            Some(object) => format!("'{object}'"),
            None => "null".to_string(),
        };
        blueprints.push_str(&format!("({ct}, '{name}', {picture}),\n"));
        rows.push_str(&format!(
            "({ct}, {}, '{name}', '{set}', '{num}', 'single', 'card', now()),\n",
            ct * 2
        ));
    }
    format!(
        r#"
insert into "{schema}".pokoin_pokemon_expansions (expansion_id, name, code, nationality) values
    (901, '{western}', 'TST', 'western'),
    (902, '{other}', 'JP1', 'japanese');

insert into "{schema}".pokoin_pokemon_blueprints (id, name, cdn_object_key) values
{blueprints}
    (9201, 'Seed One', 'objects/9201.jpg'),
    (9202, 'Seed Two', 'objects/9202.jpg'),
    (9203, 'Seed Three', 'objects/9203.jpg'),
    (9211, 'Ghost One', 'objects/9211.jpg'),
    (9212, 'Ghost Two', 'objects/9212.jpg'),
    (9213, 'Ghost Three', 'objects/9213.jpg'),
    (9221, 'Self One', 'objects/9221.jpg'),
    (9222, 'Clip One', 'objects/9222.jpg');

insert into "{schema}".marketplace_cards
    (ct_id, card_id, name, set_name, card_number, item_kind, product_type, imported_at)
values
{rows}
    (9201, 18402, 'Seed One', 'Seed Set', '1/1', 'single', 'card', now()),
    (9202, 18404, 'Seed Two', 'Seed Set', '2/1', 'single', 'card', now()),
    (9203, 18406, 'Seed Three', 'Seed Set', '3/1', 'single', 'card', now());

-- The three printings that make Kouki Saitou a known name, and 9106, which already
-- has an artist: neither is a candidate. Only the first three sources vote —
-- CardTrader, a western OCR run, pkmncards. `ocr_illus` is this tool's own output
-- and `same_artwork` is CLIP copying a neighbour, so neither is evidence.
insert into "{schema}".marketplace_blueprint_artists
    (blueprint_id, ct_id, artist, illustrator, normalized_artist, source, confidence, match_reason)
values
    (9201, 9201, 'Kouki Saitou', 'Kouki Saitou', 'kouki saitou', 'cardtrader', 0.95, 'ct_exact'),
    (9202, 9202, 'Kouki Saitou', 'Kouki Saitou', 'kouki saitou', 'ocr_western', 0.9, 'illus_ocr'),
    (9203, 9203, 'Kouki Saitou', 'Kouki Saitou', 'kouki saitou', 'pkmncards', 0.9, 'page'),
    -- Two more rows for the same name from the two sources that must not count: a
    -- known name is three outside votes, not five rows.
    (9221, 9221, 'Kouki Saitou', 'Kouki Saitou', 'kouki saitou', 'ocr_illus', 0.9, 'self'),
    (9222, 9222, 'Kouki Saitou', 'Kouki Saitou', 'kouki saitou', 'same_artwork', 0.9, 'clip'),
    -- Three rows for Zbiorek Qwertyuiop, none of which votes, so the credit 9102
    -- reads stays unknown: the tool cannot confirm itself.
    (9211, 9211, 'Zbiorek Qwertyuiop', 'Zbiorek Qwertyuiop', 'zbiorek qwertyuiop', 'ocr_illus', 0.9, 'self'),
    (9212, 9212, 'Zbiorek Qwertyuiop', 'Zbiorek Qwertyuiop', 'zbiorek qwertyuiop', 'same_artwork', 0.9, 'clip'),
    (9213, 9213, 'Zbiorek Qwertyuiop', 'Zbiorek Qwertyuiop', 'zbiorek qwertyuiop', 'ocr_illus', 0.9, 'self'),
    (9106, 9106, 'Hitoshi Arita', 'Hitoshi Arita', 'hitoshi arita', 'manual', 1.0, 'human');

insert into "{schema}".marketplace_card_ocr (card_id, leftover_id, text, ok) values
    -- The real sample: the set code sits on the line under the credit.
    ('18202', 9101, 'Pikachu 60
Illus. Kouki Saitou
G PARD 028/182 
weakness 2', true),
    -- The other real shape: a footer strip, credit and code on one line.
    ('18204', 9102, 'Illus. Zbiorek Qwertyuiop G PARD 028/182', true),
    ('18206', 9103, 'Bulbasaur 40
weakness 2
retreat 1', true),
    ('18208', 9104, '', false),
    ('18402', 9201, 'Illus. Kouki Saitou', true),
    ('18404', 9202, 'Illus. Kouki Saitou', true),
    ('18406', 9203, 'Illus. Kouki Saitou', true);

insert into "{schema}".marketplace_search_candidates (ct_id, card_id, version) values
    (9101, 18202, 'Illustration Rare'),
    (9102, 18204, ''),
    (9103, 18206, ''),
    (9104, 18208, ''),
    (9106, 18212, 'Illustration Rare'),
    (9111, 18222, 'Regular');

insert into "{schema}".marketplace_leftover_art_layouts (ct_id) values (9106);

-- 9101 has exactly one Cardmarket id, so it is the only linked card.
update "{schema}".pokoin_pokemon_blueprints
    set card_market_ids = '[123]'::jsonb where id = 9101;
"#
    )
}

#[tokio::test]
async fn the_new_set_flow_lists_writes_notes_and_reports() {
    let Some(url) = test_url() else {
        println!("skipped: NEWSET_TEST_DATABASE_URL not set");
        return;
    };
    let mut fix = match Fixture::open(&url).await {
        Ok(fixture) => fixture,
        Err(error) => {
            eprintln!("skipped: the test database refused the fixture: {error}");
            return;
        }
    };
    let schema = fix.schema.clone();
    let western = WESTERN;
    let other = OTHER;
    let nowriter: Option<&str> = None;

    // argv is not a place for a connection string.
    let (code, out) = newset(&url, &schema, nowriter, &["report", "postgres://u:p@h/d"]);
    assert_eq!(code, 2, "{out}");
    assert!(out.contains("does not belong on the command line"), "{out}");

    // ---- worklist ocr --mode full -------------------------------------------
    // 9106 is the only western single with no OCR row that has a picture: 9105
    // has none and must be noted instead of listed.
    let csv = fix.path("full.csv");
    let (code, out) = newset(
        &url,
        &schema,
        nowriter,
        &[
            "worklist", "ocr", "--mode", "full", "--out", &csv, "--set", WESTERN,
        ],
    );
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("newset worklist-ocr:"), "{out}");
    assert!(out.contains("apply=false"), "{out}");
    assert!(out.contains("would note 9105 ocr/no_picture"), "{out}");
    let body = std::fs::read_to_string(&csv).expect("the dry run still writes the list");
    assert_eq!(
        body.trim(),
        format!("901,{western},TST,western,18212,9106,Weedle,12/10,9106.jpg"),
        "the nine columns load_csv unpacks: {body}"
    );
    assert_eq!(
        fix.texts(&format!(
            "select count(*)::text from \"{schema}\".marketplace_card_pipeline_notes"
        ))
        .await
        .unwrap(),
        vec!["0".to_string()],
        "a dry run writes no note"
    );

    let (code, out) = newset(
        &url,
        &schema,
        nowriter,
        &[
            "worklist", "ocr", "--mode", "full", "--out", &csv, "--set", WESTERN, "--apply",
        ],
    );
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("note 9105 ocr/no_picture"), "{out}");
    assert_eq!(
        fix.texts(&format!(
            "select blueprint_id::text || ':' || facet || ':' || reason \
               from \"{schema}\".marketplace_card_pipeline_notes order by 1"
        ))
        .await
        .unwrap(),
        vec!["9105:ocr:no_picture".to_string()]
    );

    // ---- worklist ocr --mode footer -----------------------------------------
    let foot = fix.path("footer.csv");
    let (code, out) = newset(
        &url,
        &schema,
        nowriter,
        &["worklist", "ocr", "--mode", "footer", "--out", &foot],
    );
    assert_eq!(code, 0, "{out}");
    let body = std::fs::read_to_string(&foot).unwrap();
    assert_eq!(
        body.trim(),
        format!("902,{other},JP1,japanese,18222,9111,Pichu,1/28,9111.jpg"),
        "footer lists every other nationality, not only japanese: {body}"
    );

    // ---- worklist layout ----------------------------------------------------
    // 9101 and 9111 have a version and no layout row; 9106 has both.
    let layout = fix.path("layout.txt");
    let (code, out) = newset(
        &url,
        &schema,
        nowriter,
        &["worklist", "layout", "--out", &layout],
    );
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("newset worklist-layout: cards=2"), "{out}");
    assert_eq!(std::fs::read_to_string(&layout).unwrap(), "9101\n9111\n");

    // ---- artists ------------------------------------------------------------
    let jsonl = fix.path("ocr.jsonl");
    let records = [
        (
            9101i64,
            true,
            "Pikachu 60\nIllus. Kouki Saitou\nG PARD 028/182 \nweakness 2",
        ),
        (9102, true, "Illus. Zbiorek Qwertyuiop G PARD 028/182"),
        (9103, true, "Bulbasaur 40\nweakness 2\nretreat 1"),
        (9104, false, ""),
    ];
    let body: String = records
        .iter()
        .map(|(ct, ok, text)| {
            format!(
                "{{\"ct_id\": {ct}, \"ok\": {ok}, \"text\": {}}}\n",
                serde_json::json!(text)
            )
        })
        .collect();
    std::fs::write(&jsonl, body).expect("the jsonl fixture is written");

    let (code, out) = newset(
        &url,
        &schema,
        nowriter,
        &["artists", "--ocr-jsonl", &jsonl, "--set", WESTERN],
    );
    assert_eq!(code, 0, "{out}");
    assert!(
        out.contains("would insert 9101 artist=Kouki Saitou tokens=2 credit=Kouki Saitou G PARD"),
        "the set code under the credit line must not eat the name: {out}"
    );
    assert!(
        out.contains("would note 9102 artist/unknown_name Zbiorek Qwertyuiop G PARD"),
        "three rows this tool or CLIP wrote are not a known name: {out}"
    );
    assert!(
        out.contains("would note 9103 artist/no_illus_line"),
        "{out}"
    );
    assert!(out.contains("would note 9104 artist/no_ocr"), "{out}");
    assert!(out.contains("would note 9105 artist/no_picture"), "{out}");
    assert!(
        !out.contains("9106"),
        "a card that already has an artist row is not a candidate: {out}"
    );
    assert!(
        out.contains("newset artists: candidates=5 accepted=1 noted=4"),
        "{out}"
    );
    assert_eq!(
        fix.texts(&format!(
            "select count(*)::text from \"{schema}\".marketplace_blueprint_artists"
        ))
        .await
        .unwrap(),
        vec!["9".to_string()],
        "a dry run inserts nothing"
    );

    let (code, out) = newset(
        &url,
        &schema,
        nowriter,
        &[
            "artists",
            "--ocr-jsonl",
            &jsonl,
            "--set",
            WESTERN,
            "--apply",
        ],
    );
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("newset artists: inserted 1/1"), "{out}");
    assert!(out.contains("artist counts: refreshed"), "{out}");
    assert!(out.contains("refresh=1"), "{out}");
    assert_eq!(
        fix.texts(&format!(
            "select count(*)::text from \"{schema}\".newset_flow_refresh_calls"
        ))
        .await
        .unwrap(),
        vec!["1".to_string()],
        "the count refresh runs once, after the inserts"
    );
    let artists = fix
        .texts(&format!(
            "select blueprint_id::text || ':' || artist || ':' || illustrator || ':' || \
                    normalized_artist || ':' || source || ':' || source_card_id || ':' || \
                    source_url || ':' || coalesce(confidence::text,'') || ':' || match_reason \
                    || ':' || raw_metadata::text \
               from \"{schema}\".marketplace_blueprint_artists order by blueprint_id"
        ))
        .await
        .unwrap();
    assert_eq!(
        artists
            .iter()
            .find(|line| line.starts_with("9101:"))
            .map(String::as_str),
        Some(
            "9101:Kouki Saitou:Kouki Saitou:kouki saitou:ocr_illus:9101::0.9:ocr_illus_3plus:\
             {\"ocr_credit\": \"Kouki Saitou G PARD\", \"tokens_used\": 2}"
        ),
        "the row is the JS row, with the credit it read in raw_metadata: {artists:?}"
    );
    assert_eq!(artists.len(), 10, "the seed nine plus 9101: {artists:?}");
    assert_eq!(
        fix.texts(&format!(
            "select blueprint_id::text || ':' || facet || ':' || reason || ':' || detail \
               from \"{schema}\".marketplace_card_pipeline_notes order by 1"
        ))
        .await
        .unwrap(),
        vec![
            "9102:artist:unknown_name:Zbiorek Qwertyuiop G PARD".to_string(),
            "9103:artist:no_illus_line:Bulbasaur 40 weakness 2 retreat 1".to_string(),
            "9104:artist:no_ocr:empty text".to_string(),
            "9105:artist:no_picture:".to_string(),
            "9105:ocr:no_picture:Caterpie 11/10".to_string(),
        ],
        "one note per card the run could not answer"
    );

    // A second run changes nothing: no insert, no note, and noted_at stays.
    let before = fix
        .texts(&format!(
            "select max(noted_at)::text from \"{schema}\".marketplace_card_pipeline_notes"
        ))
        .await
        .unwrap();
    let (code, out) = newset(
        &url,
        &schema,
        nowriter,
        &[
            "artists",
            "--ocr-jsonl",
            &jsonl,
            "--set",
            WESTERN,
            "--apply",
        ],
    );
    assert_eq!(code, 0, "{out}");
    assert!(
        out.contains("candidates=4 accepted=0"),
        "9101 has an artist row now: {out}"
    );
    assert!(
        out.contains("notes_written=0"),
        "an unchanged note is not rewritten: {out}"
    );
    assert!(out.contains("refresh=0"), "{out}");
    assert!(
        !out.contains("artist counts:"),
        "nothing was written, so the counts function is not called: {out}"
    );
    let after = fix
        .texts(&format!(
            "select max(noted_at)::text from \"{schema}\".marketplace_card_pipeline_notes"
        ))
        .await
        .unwrap();
    assert_eq!(before, after, "noted_at only moves when the answer changed");
    assert_eq!(
        fix.texts(&format!(
            "select count(*)::text from \"{schema}\".marketplace_blueprint_artists"
        ))
        .await
        .unwrap(),
        vec!["10".to_string()],
        "the seed nine plus 9101: an existing row is never updated"
    );

    // A note dies when another pipeline answers the question it recorded.
    fix.run(&format!(
        "insert into \"{schema}\".marketplace_blueprint_artists \
            (blueprint_id, ct_id, artist, illustrator, normalized_artist, source) \
         values (9104, 9104, 'Manual Name', 'Manual Name', 'manual name', 'manual')"
    ))
    .await
    .unwrap();
    let (code, out) = newset(
        &url,
        &schema,
        nowriter,
        &[
            "artists",
            "--ocr-jsonl",
            &jsonl,
            "--set",
            WESTERN,
            "--apply",
        ],
    );
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("notes_cleared=1"), "{out}");
    assert!(
        !fix.texts(&format!(
            "select blueprint_id::text from \"{schema}\".marketplace_card_pipeline_notes \
              where facet = 'artist' order by 1"
        ))
        .await
        .unwrap()
        .contains(&"9104".to_string()),
        "a card that gained an artist row keeps no artist note"
    );

    // --from-table reads the stored OCR instead of a file.
    let (code, out) = newset(
        &url,
        &schema,
        nowriter,
        &["artists", "--from-table", "--set", OTHER, "--apply"],
    );
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("candidates=1"), "{out}");
    assert!(out.contains("note_no_ocr=1"), "{out}");

    // The note feeds the queue back: 9111 is no longer footer work.
    let (code, out) = newset(
        &url,
        &schema,
        nowriter,
        &[
            "worklist", "ocr", "--mode", "footer", "--out", &foot, "--apply",
        ],
    );
    assert_eq!(code, 0, "{out}");
    assert_eq!(
        std::fs::read_to_string(&foot).unwrap(),
        "",
        "a card whose artist facet is noted leaves the footer list"
    );

    // ---- report -------------------------------------------------------------
    let (code, out) = newset(
        &url,
        &schema,
        nowriter,
        &["report", "--set", WESTERN, "--json"],
    );
    assert_eq!(code, 0, "every card without an artist has a note: {out}");
    let value: serde_json::Value =
        serde_json::from_str(out.trim()).expect("--json prints one object");
    let set = &value["sets"][0];
    assert_eq!(set["set"].as_str(), Some(WESTERN), "{value}");
    assert_eq!(set["singles"].as_i64(), Some(6), "{value}");
    assert_eq!(set["without_artist"].as_i64(), Some(3), "{value}");
    assert_eq!(set["noted"].as_i64(), Some(3), "{value}");
    assert_eq!(set["unnoted"].as_i64(), Some(0), "{value}");
    assert_eq!(set["empty_artist_row"].as_i64(), Some(0), "{value}");
    assert_eq!(set["without_ocr"].as_i64(), Some(2), "{value}");
    assert_eq!(set["without_layout"].as_i64(), Some(5), "{value}");
    assert_eq!(set["without_version"].as_i64(), Some(4), "{value}");
    assert_eq!(set["without_cm"].as_i64(), Some(5), "{value}");
    assert_eq!(value["blocking"].as_i64(), Some(0), "{value}");
    assert_eq!(value["exit"].as_i64(), Some(0), "{value}");

    // A single that fell out of the pipeline without saying why is the failure.
    fix.run(&format!(
        "insert into \"{schema}\".marketplace_cards \
            (ct_id, card_id, name, set_name, card_number, item_kind, product_type, imported_at) \
         values (9107, 18214, 'Ekans', 'Test Set', '13/10', 'single', 'card', now())"
    ))
    .await
    .unwrap();
    let (code, out) = newset(&url, &schema, nowriter, &["report", "--set", WESTERN]);
    assert_eq!(code, 1, "9107 has neither an artist nor a note: {out}");
    assert!(out.contains(WESTERN), "{out}");
    assert!(out.contains("blocking=1"), "{out}");
    let (code, out) = newset(
        &url,
        &schema,
        nowriter,
        &["report", "--set", WESTERN, "--json"],
    );
    assert_eq!(code, 1, "{out}");
    let value: serde_json::Value = serde_json::from_str(out.trim()).expect("--json is json");
    assert_eq!(value["blocking"].as_i64(), Some(1), "{value}");
    assert_eq!(value["totals"]["unnoted"].as_i64(), Some(1), "{value}");
    assert_eq!(value["exit"].as_i64(), Some(1), "{value}");

    // Outside the window nothing is reported, so nothing blocks.
    let (code, out) = newset(
        &url,
        &schema,
        nowriter,
        &["report", "--since", "2035-01-01"],
    );
    assert_eq!(code, 0, "an empty window is not a failure: {out}");
    assert!(!out.contains(WESTERN), "{out}");

    // ---- a test URL may not write the default schema ------------------------
    // The database-name rule alone would pass here: this very database is where the
    // tool is allowed to write with a test URL. The schema is the point.
    let (code, out) = newset(
        &url,
        "public",
        nowriter,
        &["artists", "--from-table", "--set", WESTERN, "--apply"],
    );
    assert_eq!(
        code, 1,
        "NEWSET_SCHEMA=public with a test URL must refuse: {out}"
    );
    assert!(out.contains("NEWSET_SCHEMA is not set"), "{out}");
    assert!(out.contains("refusing to write"), "{out}");
    assert!(
        !out.contains(&url),
        "the refusal never echoes the URL: {out}"
    );
    assert_eq!(
        fix.texts(&format!(
            "select count(*)::text from \"{schema}\".marketplace_blueprint_artists"
        ))
        .await
        .unwrap(),
        vec!["10".to_string()],
        "the refusal wrote nothing anywhere"
    );

    // ---- a month-old missing-text note is a hint, not a verdict -------------
    // Footer work is the non-western book, so 9111 is the card that comes back
    // (its `no_ocr` artist note ages out). 9113 is the same case with
    // `no_illus_line`; 9114 is the control — the same age, a verdict instead of
    // a promise, and it stays out of the list forever.
    for (ct_id, card_id, name, num) in [
        (9113i64, 18226i64, "Rattata", "2/28"),
        (9114, 18228, "Katapod", "3/28"),
    ] {
        fix.run(&format!(
            "insert into \"{schema}\".pokoin_pokemon_blueprints (id, name, cdn_object_key) \
                 values ({ct_id}, '{name}', 'objects/{ct_id}.jpg')"
        ))
        .await
        .unwrap();
        fix.run(&format!(
            "insert into \"{schema}\".marketplace_cards \
                (ct_id, card_id, name, set_name, card_number, item_kind, product_type, imported_at) \
             values ({ct_id}, {card_id}, '{name}', '{other}', '{num}', 'single', 'card', now())"
        ))
        .await
        .unwrap();
    }
    fix.run(&format!(
        "insert into \"{schema}\".marketplace_card_pipeline_notes \
            (blueprint_id, facet, reason) values \
            (9113, 'artist', 'no_illus_line'), (9114, 'artist', 'unknown_name')"
    ))
    .await
    .unwrap();
    fix.run(&format!(
        "update \"{schema}\".marketplace_card_pipeline_notes \
            set noted_at = now() - interval '31 days' \
          where facet = 'artist' and reason in ('no_ocr', 'no_illus_line')"
    ))
    .await
    .unwrap();
    let (code, out) = newset(
        &url,
        &schema,
        nowriter,
        &["worklist", "ocr", "--mode", "footer", "--out", &foot],
    );
    assert_eq!(code, 0, "{out}");
    let body = std::fs::read_to_string(&foot).unwrap();
    assert!(
        body.contains(",9113,Rattata,"),
        "an expired no_illus_line lists the card again: {body}"
    );
    assert!(
        body.contains(",9111,Pichu,"),
        "an expired no_ocr lists the card again: {body}"
    );
    assert!(
        !body.contains("9114"),
        "unknown_name waits for a human forever: {body}"
    );
    // The ocr facet obeys the same rule, and a fresh note is still obeyed.
    fix.run(&format!(
        "insert into \"{schema}\".marketplace_card_pipeline_notes \
            (blueprint_id, facet, reason) values (9106, 'ocr', 'no_ocr')"
    ))
    .await
    .unwrap();
    let aged = fix.path("aged.csv");
    let (code, out) = newset(
        &url,
        &schema,
        nowriter,
        &[
            "worklist", "ocr", "--mode", "full", "--out", &aged, "--set", WESTERN,
        ],
    );
    assert_eq!(code, 0, "{out}");
    assert!(
        !std::fs::read_to_string(&aged).unwrap().contains("9106"),
        "a note written today keeps the card out of the OCR list"
    );
    fix.run(&format!(
        "update \"{schema}\".marketplace_card_pipeline_notes \
            set noted_at = now() - interval '31 days' \
          where blueprint_id = 9106 and facet = 'ocr'"
    ))
    .await
    .unwrap();
    let (code, out) = newset(
        &url,
        &schema,
        nowriter,
        &[
            "worklist", "ocr", "--mode", "full", "--out", &aged, "--set", WESTERN,
        ],
    );
    assert_eq!(code, 0, "{out}");
    assert!(
        std::fs::read_to_string(&aged)
            .unwrap()
            .contains("9106,Weedle"),
        "thirty days later the card is OCR work again: {out}"
    );

    // ---- a picture that arrives retires its no_picture note -----------------
    fix.run(&format!(
        "update \"{schema}\".pokoin_pokemon_blueprints \
            set cdn_object_key = 'objects/9105.jpg' where id = 9105"
    ))
    .await
    .unwrap();
    let (code, out) = newset(
        &url,
        &schema,
        nowriter,
        &[
            "worklist", "ocr", "--mode", "full", "--out", &aged, "--set", WESTERN, "--apply",
        ],
    );
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("picture_notes_cleared=1"), "{out}");
    let body = std::fs::read_to_string(&aged).unwrap();
    assert!(
        body.contains("18210,9105,Caterpie,11/10,9105.jpg"),
        "the card is real OCR work now: {body}"
    );
    assert_eq!(
        fix.texts(&format!(
            "select count(*)::text from \"{schema}\".marketplace_card_pipeline_notes \
              where facet = 'ocr' and blueprint_id = 9105"
        ))
        .await
        .unwrap(),
        vec!["0".to_string()],
        "the stale no_picture note is gone, not merely ignored"
    );

    // ---- the refresh is called only when the schema has the function --------
    fix.run(&format!(
        "drop function \"{schema}\".refresh_marketplace_artist_card_counts()"
    ))
    .await
    .unwrap();
    fix.run(&format!(
        "insert into \"{schema}\".pokoin_pokemon_blueprints (id, name, cdn_object_key) \
         values (9112, 'Eevee', 'objects/9112.jpg')"
    ))
    .await
    .unwrap();
    fix.run(&format!(
        "insert into \"{schema}\".marketplace_cards \
            (ct_id, card_id, name, set_name, card_number, item_kind, product_type, imported_at) \
         values (9112, 18224, 'Eevee', '{western}', '14/10', 'single', 'card', now())"
    ))
    .await
    .unwrap();
    fix.run(&format!(
        "insert into \"{schema}\".marketplace_card_ocr (card_id, leftover_id, text, ok) \
         values ('18224', 9112, 'Illus. Kouki Saitou G PARD', true)"
    ))
    .await
    .unwrap();
    let (code, out) = newset(
        &url,
        &schema,
        nowriter,
        &["artists", "--from-table", "--set", WESTERN, "--apply"],
    );
    assert_eq!(code, 0, "{out}");
    assert!(
        out.contains("artist counts: function absent, not refreshed"),
        "{out}"
    );
    assert!(out.contains("refresh=0"), "{out}");
    let wrote = fix
        .texts(&format!(
            "select artist || ':' || raw_metadata::text \
               from \"{schema}\".marketplace_blueprint_artists where blueprint_id = 9112"
        ))
        .await
        .unwrap();
    assert_eq!(
        wrote,
        vec![
            "Kouki Saitou:{\"ocr_credit\": \"Kouki Saitou G PARD\", \"tokens_used\": 2}"
                .to_string()
        ],
        "the set code on the credit line is cut, the book's spelling is written"
    );
    assert_eq!(
        fix.texts(&format!(
            "select count(*)::text from \"{schema}\".newset_flow_refresh_calls"
        ))
        .await
        .unwrap(),
        vec!["1".to_string()],
        "an absent function is a line on the console, not an error"
    );

    // ---- the write guard ----------------------------------------------------
    // The guard is a database-name check, so it needs a URL whose database is
    // not `pokoin_marketplace` while the *test* variable points elsewhere: only
    // then is the writer URL the one in use and the exemption not in play.
    let database = fix
        .texts("select current_database()")
        .await
        .unwrap()
        .into_iter()
        .next()
        .unwrap_or_default();
    if database == PRODUCTION_DATABASE {
        println!("newset fixture: the test URL is the production database, guard not asserted");
    } else {
        let Some(writer) = other_database(&url) else {
            println!("newset fixture: the test URL has no database path, guard not asserted");
            return;
        };
        let (code, out) = newset(
            &url,
            &schema,
            Some(&writer),
            &["artists", "--from-table", "--set", WESTERN, "--apply"],
        );
        assert_eq!(
            code, 1,
            "a writer URL on a database that is not {PRODUCTION_DATABASE} must refuse: {out}"
        );
        assert!(out.contains("refusing to write"), "{out}");
        assert!(
            !out.contains(&writer),
            "the URL is never echoed back: {out}"
        );
        assert!(!out.contains(&url), "the URL is never echoed back: {out}");
    }

    // The end of the happy path is where an await is still possible: the test's
    // session closes first, because a second session holds locks the drop waits
    // for, and the schema then goes over one the teardown opens and closes itself.
    fix.close_conn().await;
    fix.drop_schema().await;
}

/// The same server, a database that is certainly not the production one.
fn other_database(url: &str) -> Option<String> {
    let (scheme, rest) = url.split_once("://")?;
    let (authority, tail) = rest.split_once('/')?;
    let (name, options) = tail.split_once('?').map_or((tail, ""), |(a, b)| (a, b));
    if name == PRODUCTION_DATABASE {
        return None;
    }
    let mut out = format!("{scheme}://{authority}/postgres");
    if !options.is_empty() {
        out.push('?');
        out.push_str(options);
    }
    Some(out)
}
