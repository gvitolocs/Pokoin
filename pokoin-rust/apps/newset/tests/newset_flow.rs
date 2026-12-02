//! The four subcommands, end to end, against a throwaway schema.
//!
//! This test only runs with `NEWSET_TEST_DATABASE_URL` set to a database the
//! runner owns; without it every subcommand would have nothing to read, so the
//! test prints the skip line and passes — a missing database is not a failing
//! change. The lead runs it against a copy of the nezopt writer.
//!
//! The schema is random and dropped by the `Drop` of [`Fixture`], which also
//! runs while a failing assertion unwinds. The tool reaches it through
//! `NEWSET_SCHEMA`, so the SQL that runs against `public` in production is what
//! is exercised here.

use std::path::Path;
use std::process::Command as Exec;
use std::time::{SystemTime, UNIX_EPOCH};

use newset::db::PRODUCTION_DATABASE;
use sqlx::postgres::PgConnectOptions;
use sqlx::{Connection, PgConnection, Row};

const BIN: &str = env!("CARGO_BIN_EXE_pokoin-newset");
const WESTERN: &str = "Test Set";
const OTHER: &str = "Test JP Set";
const PLACEHOLDER: &str = "newset_flow_placeholder";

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
    conn: Option<PgConnection>,
    dir: std::path::PathBuf,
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
            conn: Some(conn),
            dir,
        };
        fixture.create().await?;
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
            "/../../../scripts/sql/148_newset_pipeline_notes.sql"
        ))
        .expect("148 is in the repository")
        .replace("public.", &format!("\"{schema}\"."));
        self.run(&format!("create schema \"{schema}\"")).await?;
        self.run(&DDL.replace(PLACEHOLDER, &schema)).await?;
        // After the blueprints: 148 references them, and it is the migration the
        // tool will meet in production, not a copy of it.
        self.run(&notes).await?;
        self.run(&seed(&schema)).await
    }

    fn path(&self, name: &str) -> String {
        self.dir.join(name).to_string_lossy().to_string()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let Some(mut conn) = self.conn.take() else {
            return;
        };
        let schema = self.schema.clone();
        let dir = self.dir.clone();
        // Drop cannot await, so the teardown gets its own current-thread
        // runtime; a panic that unwinds into here still drops the schema.
        let joined = std::thread::spawn(move || {
            let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            else {
                return Err("no runtime for the teardown".to_string());
            };
            runtime.block_on(async move {
                let sql = format!("drop schema if exists \"{schema}\" cascade");
                sqlx::query(&sql)
                    .execute(&mut conn)
                    .await
                    .map(|_| ())
                    .map_err(|error| format!("{error}"))
            })
        })
        .join();
        match joined {
            Ok(Ok(())) => println!("newset fixture: schema dropped"),
            other => eprintln!("newset fixture: the schema was left behind: {other:?}"),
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
"#;

/// One card per decision the pipeline can reach:
///
/// | ct_id | set | picture | OCR | artist row |
/// |-------|-----|---------|-----|------------|
/// | 9101 | western | yes | accepted credit | no |
/// | 9102 | western | yes | credit nobody carries | no |
/// | 9103 | western | yes | no credit line | no |
/// | 9104 | western | yes | empty | no |
/// | 9105 | western | no | none | no |
/// | 9106 | western | yes | none | yes |
/// | 9111 | japanese | yes | none | no |
/// | 9201..9203 | seed | yes | credit | yes (the three votes) |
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
    (9203, 'Seed Three', 'objects/9203.jpg');

insert into "{schema}".marketplace_cards
    (ct_id, card_id, name, set_name, card_number, item_kind, product_type, imported_at)
values
{rows}
    (9201, 18402, 'Seed One', 'Seed Set', '1/1', 'single', 'card', now()),
    (9202, 18404, 'Seed Two', 'Seed Set', '2/1', 'single', 'card', now()),
    (9203, 18406, 'Seed Three', 'Seed Set', '3/1', 'single', 'card', now());

-- The three printings that make Kouki Saitou an accepted name, and 9106, which
-- already has an artist: neither is a candidate.
insert into "{schema}".marketplace_blueprint_artists
    (blueprint_id, ct_id, artist, illustrator, normalized_artist, source, confidence, match_reason)
values
    (9201, 9201, 'Kouki Saitou', 'Kouki Saitou', 'kouki saitou', 'ocr_illus', 0.9, 'seed'),
    (9202, 9202, 'Kouki Saitou', 'Kouki Saitou', 'kouki saitou', 'ocr_illus', 0.9, 'seed'),
    (9203, 9203, 'Kouki Saitou', 'Kouki Saitou', 'kouki saitou', 'ocr_illus', 0.9, 'seed'),
    (9106, 9106, 'Hitoshi Arita', 'Hitoshi Arita', 'hitoshi arita', 'ocr_illus', 0.9, 'seed');

insert into "{schema}".marketplace_card_ocr (card_id, leftover_id, text, ok) values
    ('18202', 9101, 'Pikachu 60
Illus. Kouki Saitou
weakness 2', true),
    ('18204', 9102, 'Illus. Zbiqwerty Qwertyuiop', true),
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
        (9101i64, true, "Pikachu 60\nIllus. Kouki Saitou\nweakness 2"),
        (9102, true, "Illus. Zbiqwerty Qwertyuiop"),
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
        out.contains("would insert 9101 artist=Kouki Saitou"),
        "{out}"
    );
    assert!(out.contains("would note 9102 artist/unknown_name"), "{out}");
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
        vec!["4".to_string()],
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
    let artists = fix
        .texts(&format!(
            "select blueprint_id::text || ':' || artist || ':' || illustrator || ':' || \
                    normalized_artist || ':' || source || ':' || source_card_id || ':' || \
                    coalesce(confidence::text,'') || ':' || match_reason \
               from \"{schema}\".marketplace_blueprint_artists order by blueprint_id"
        ))
        .await
        .unwrap();
    assert_eq!(
        artists
            .iter()
            .find(|line| line.starts_with("9101:"))
            .map(String::as_str),
        Some("9101:Kouki Saitou:Kouki Saitou:kouki saitou:ocr_illus:9101:0.9:ocr_illus_3plus"),
        "the row is shaped like the JS insert: {artists:?}"
    );
    assert_eq!(artists.len(), 5, "the seed four plus 9101: {artists:?}");
    assert_eq!(
        fix.texts(&format!(
            "select blueprint_id::text || ':' || facet || ':' || reason || ':' || detail \
               from \"{schema}\".marketplace_card_pipeline_notes order by 1"
        ))
        .await
        .unwrap(),
        vec![
            "9102:artist:unknown_name:Zbiqwerty Qwertyuiop".to_string(),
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
        vec!["5".to_string()],
        "the seed four plus 9101: an existing row is never updated"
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
