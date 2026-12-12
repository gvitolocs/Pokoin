//! The corrections a review kept, applied end to end against a throwaway
//! `pokoin_<game>` database: the binary, its own schema, and the rows the shop reads.
//!
//! ```text
//! docker run -d --rm --name pokoin-catalogue-fix-test-pg -e POSTGRES_PASSWORD=test \
//!   -p 127.0.0.1:55492:5432 --tmpfs /var/lib/postgresql/data postgres:17-alpine
//! POKOIN_TEST_DATABASE_URL=postgres://postgres:test@127.0.0.1:55492/postgres \
//!   cargo test -p catalogue-fix --test catalogue_fix_flow
//! ```
//!
//! Without `POKOIN_TEST_DATABASE_URL` the test is skipped. It drops and recreates the
//! `pokoin_catalogue_fix_flow` database and removes its directory, panic or not. The
//! three helper functions the projection calls are not in this repository, so `HELPERS`
//! carries their live definitions, copied from the production game database; two of them
//! call `unaccent`, which the fixture creates first.

use std::path::{Path, PathBuf};
use std::process::Command as Exec;

use catalogue_fix::db::WRITER_URL_ENV;
use catalogue_fix::list::HEADER;
use sqlx::postgres::PgConnectOptions;
use sqlx::{Connection, PgConnection, Row};

const BIN: &str = env!("CARGO_BIN_EXE_pokoin-catalogue-fix");
const DATABASE: &str = "pokoin_catalogue_fix_flow";
const SOURCE: &str = "marketplace_one_piece.cardtrader_blueprints";
const CANDIDATES: &str = "public.marketplace_search_candidates";
const CARD_URLS: &str = "public.marketplace_card_urls";
/// The columns the undo file cannot put back, taken out of the rendered row.
const CANDIDATE_SKIP: &str = "'projected_at'";
const URL_SKIP: &str = "'source_projected_at' - 'updated_at'";

/// The reviewed list: the lines a person kept. Cards 15, 16 and 18 are the three the
/// run refuses, and card 14 is not on it at all.
const LIST_LINES: &[&str] = &[
    HEADER,
    "11\tname\tAlpha Old\tAlpha New\tAlpha\t7",
    "12\tset\t7 Base Set\t9 Base Set Two\tBravo\t7",
    "13\tname\tCharlie Old\tCharlie New\tCharlie\t7",
    "13\tset\t7 Base Set\t9 Base Set Two\tCharlie\t7",
    "15\tname\tEcho Old\tEcho New\tEcho\t7",
    "16\tname\tFoxtrot Old\tFoxtrot New\tFoxtrot\t7",
    "17\tname\tGolf Old\tGolf New\tGolf\t7",
    "18\tset\t7 Base Set\t99 Missing Set\tHotel\t7",
    "19\tname\tIndia Old\tTwin Shared\tIndia\t7",
    "20\tname\tJuliet Old\tTwin Shared\tJuliet\t7",
    "21\tname\tKilo Old\tKilo New\tKilo\t42",
    "21\tset\t42 Empty Set\t42 Empty Set\tKilo\t42",
];

/// The tables of one game database, with only the columns the tool and its queries name.
const TABLES: &str = r#"
create schema marketplace_one_piece;

create table marketplace_one_piece.cardtrader_blueprints (
  id bigint primary key, name text not null, version text, expansion_id integer,
  image_url text, cdn_image_url text, card_market_ids jsonb, tcg_player_ids jsonb,
  editable_properties jsonb not null default '[]'::jsonb, blueprint jsonb not null,
  expansion jsonb, imported_at timestamptz not null default now());

create table public.marketplace_search_candidates (
  card_id bigint primary key, ct_id bigint not null, name text not null,
  source_name text not null default '', display_name text not null default '',
  canonical_name text not null default '', set_name text not null default '',
  card_number text not null default '', rarity text not null default 'Card',
  item_kind text not null default 'single', product_type text not null default 'card',
  image_url text, cdn_image_url text, search_text text not null default '',
  name_prefix text not null default '', set_prefix text not null default '',
  expansion_name text not null default '', imported_at timestamptz,
  projected_at timestamptz not null default now(), set_order integer not null default 0);

create table public.marketplace_card_urls (
  card_id bigint primary key, ct_id bigint, language text not null default 'en',
  canonical_slug text, canonical_slug_normalized text, canonical_path text,
  canonical_path_normalized text, rarity text, name text, card_number text,
  set_name text, item_kind text, product_type text, is_unique boolean default true,
  duplicate_group_size integer default 1, source_projected_at timestamptz default now(),
  updated_at timestamptz default now());

create table public.marketplace_set_card_counts (
  set_name text primary key, slug text not null default '',
  catalog_card_count integer not null default 0,
  updated_at timestamptz not null default now());
"#;

/// The three helper functions the projection calls, as they are in the production game
/// database: the collector number is empty when the printed number is empty or is the
/// card id, the compact form keeps the letters and the digits, and the slug part
/// lowercases and dashes. The last two call `unaccent`, so the extension comes first.
const HELPERS: &str = r#"
create extension if not exists unaccent;

create or replace function public.marketplace_card_url_collector_number(card_number text, card_id bigint)
returns text language sql immutable as $function$
  select case
    when cleaned = '' or cleaned = card_id::text then ''
    else cleaned
  end
  from (
    select regexp_replace(trim(both from coalesce(card_number, '')), '^#+\s*', '') as cleaned
  ) source;
$function$;

create or replace function public.marketplace_search_compact(value text)
returns text language sql stable as $function$
  select regexp_replace(
    lower(public.unaccent(coalesce(value, ''))),
    '[^a-z0-9]+',
    '',
    'g'
  );
$function$;

create or replace function public.marketplace_url_slug_part(value text)
returns text language sql stable as $function$
  select trim(both '-' from regexp_replace(
    lower(public.unaccent(coalesce(value, ''))),
    '[^a-z0-9]+',
    '-',
    'g'
  ));
$function$;
"#;

/// The two functions the run calls after the last card, as they are in the repository:
/// `refresh_marketplace_set_catalog_counts` (`scripts/sql/098_cardmarket_game_catalog_
/// support.sql:74`) without the `to_regclass`-guarded block at `:123`, which that guard
/// skips where there is no `pokoin_pokemon_expansions` table, and
/// `marketplace_collector_natural_key` with `marketplace_refresh_set_order`
/// (`scripts/sql/113_set_order.sql:20`). The `create index concurrently` at `:17` is
/// left out: it cannot run inside a transaction.
const REFRESH: &str = r#"
create or replace function public.refresh_marketplace_set_catalog_counts()
returns integer language plpgsql security definer set search_path to 'public' as $function$
declare upserted integer := 0;
begin
  insert into public.marketplace_set_card_counts (set_name, slug, catalog_card_count, updated_at)
  select c.set_name, trim(both '-' from regexp_replace(
    lower(replace(c.set_name, '&', ' and ')), '[^a-z0-9]+', '-', 'g')), count(*)::integer, now()
  from public.marketplace_search_candidates c
  where c.item_kind = 'single' and c.product_type = 'card'
    and coalesce(c.cdn_image_url, c.image_url) is not null and coalesce(c.set_name, '') <> ''
  group by c.set_name
  on conflict (set_name) do update
    set slug = excluded.slug, catalog_card_count = excluded.catalog_card_count,
      updated_at = now();
  get diagnostics upserted = row_count;
  delete from public.marketplace_set_card_counts counts
  where not exists (select 1 from public.marketplace_search_candidates c
    where c.set_name = counts.set_name and c.item_kind = 'single' and c.product_type = 'card'
      and coalesce(c.cdn_image_url, c.image_url) is not null);
  return upserted;
end;
$function$;

create or replace function public.marketplace_collector_natural_key(card_number text)
returns text language sql immutable parallel safe as $$
  select case when s.num = '' then '2' else coalesce((
    select string_agg(
      case when m[1] ~ '^[0-9]' then '0' || lpad(m[1], 12, '0') else '1' || lower(m[1]) end,
      '' order by t.ord)
    from regexp_matches(s.num, '([0-9]+|[^0-9]+)', 'g') with ordinality as t(m, ord)
  ), '2') end
  from (select btrim(regexp_replace(coalesce(card_number, ''), '^.*\|\s*', '')) as num) s
$$;

create or replace function public.marketplace_refresh_set_order(p_set text default null)
returns integer language plpgsql set search_path = public as $$
declare changed integer := 0;
begin
  with ranked as (
    select card_id, row_number() over (partition by set_name order by
      public.marketplace_collector_natural_key(card_number::text) collate "C",
      coalesce(card_number::text, ''), coalesce(name, ''), card_id)::integer as pos
    from public.marketplace_search_candidates
    where coalesce(set_name, '') <> '' and (p_set is null or set_name = p_set)
  )
  update public.marketplace_search_candidates c
  set set_order = r.pos
  from ranked r
  where c.card_id = r.card_id and c.set_order is distinct from r.pos;
  get diagnostics changed = row_count;
  return changed;
end;
$$;
"#;

/// The cards of one game: the source rows, the derived rows the projection would have
/// written for them, and the address rows. `search_text` uses the game's own rarity keys.
const SEED: &str = r#"
insert into marketplace_one_piece.cardtrader_blueprints
  (id, name, version, expansion_id, image_url, cdn_image_url, blueprint, expansion, imported_at)
select v.id, v.name, 'Normal', 7, 'http://img/' || v.id, 'http://cdn/' || v.id,
  jsonb_build_object('name', v.name, 'expansion_id', 7,
    'fixed_properties', jsonb_build_object('collector_number', v.num)),
  '{"name": "Base Set"}'::jsonb, '2026-01-01T00:00:00Z'
from (values
  (11, 'Alpha Old', '11/95'), (12, 'Bravo Old', '12/95'), (13, 'Charlie Old', '13/95'),
  (14, 'Delta Neighbour', '14/95'), (15, 'Echo Changed', '15/95'),
  (16, 'Foxtrot Old', '16/95'), (17, 'Golf Old', '17/95'), (18, 'Hotel Old', '18/95'),
  (19, 'India Old', '7/95'), (20, 'Juliet Old', '7/95')) as v(id, name, num);

-- Card 17 also carries the two rarity keys the other list reads.
update marketplace_one_piece.cardtrader_blueprints
   set blueprint = jsonb_set(
     jsonb_set(blueprint, '{fixed_properties,onepiece_rarity}', '"RR"'),
     '{fixed_properties,riftbound_rarity}', '"SR"')
 where id = 17;

-- The donor: a source row of this database that is in the set cards 12 and 13 take.
insert into marketplace_one_piece.cardtrader_blueprints
  (id, name, version, expansion_id, image_url, cdn_image_url, blueprint, expansion, imported_at)
values
  (901, 'Donor Nine', 'Normal', 9, 'http://img/901', 'http://cdn/901',
   '{"name": "Donor Nine", "fixed_properties": {"collector_number": "1/1"}}'::jsonb,
   '{"name": "Base Set Two"}'::jsonb, '2026-02-01T00:00:00Z');

-- Card 21 is the only row of set 42: a name-only correction of it must not ask for a donor.
insert into marketplace_one_piece.cardtrader_blueprints
  (id, name, version, expansion_id, image_url, cdn_image_url, blueprint, expansion, imported_at)
values (21, 'Kilo Old', 'Normal', 42, 'http://img/21', 'http://cdn/21',
  '{"name": "Kilo Old", "expansion_id": 42,
    "fixed_properties": {"collector_number": "21/95"}}'::jsonb,
  '{"name": "Empty Set"}'::jsonb, '2026-02-02T00:00:00Z');

insert into public.marketplace_search_candidates
  (card_id, ct_id, name, source_name, display_name, canonical_name, set_name,
   card_number, rarity, item_kind, product_type, image_url, cdn_image_url,
   search_text, name_prefix, set_prefix, expansion_name, imported_at, set_order)
select b.id, b.id, b.name, b.name, b.name, b.name,
  coalesce(nullif(trim(b.expansion ->> 'name'), ''), 'Unknown'),
  coalesce(b.blueprint -> 'fixed_properties' ->> 'collector_number', ''),
  'Card', 'single', 'card', b.image_url, b.cdn_image_url,
  lower(concat_ws(' ', b.name, b.version, b.expansion ->> 'name',
    b.blueprint -> 'fixed_properties' ->> 'collector_number',
    (select string_agg(b.blueprint -> 'fixed_properties' ->> key, ' ')
     from unnest(array['one_piece_rarity', 'rarity', 'pokemon_rarity']::text[]) as key))),
  left(public.marketplace_search_compact(b.name), 3),
  left(public.marketplace_search_compact(coalesce(b.expansion ->> 'name', '')), 3),
  public.marketplace_search_compact(coalesce(b.expansion ->> 'name', '')),
  b.imported_at, 0
from marketplace_one_piece.cardtrader_blueprints b;

-- Card 17 was projected with the other rarity list, so the run has to accept it too.
update public.marketplace_search_candidates c
   set search_text = (
     select lower(concat_ws(' ', b.name, b.version, b.expansion ->> 'name',
       b.blueprint -> 'fixed_properties' ->> 'collector_number',
       (select string_agg(b.blueprint -> 'fixed_properties' ->> key, ' ')
        from unnest(array['onepiece_rarity', 'riftbound_rarity']::text[]) as key)))
     from marketplace_one_piece.cardtrader_blueprints b
     where b.id = c.ct_id)
 where c.ct_id = 17;

-- Card 16 was edited by hand after the projection wrote it.
update public.marketplace_search_candidates
   set search_text = 'edited by hand'
 where ct_id = 16;

insert into public.marketplace_card_urls
  (card_id, ct_id, name, set_name, card_number, canonical_slug,
   canonical_slug_normalized, canonical_path, canonical_path_normalized, rarity,
   item_kind, product_type, is_unique, duplicate_group_size)
select c.card_id, c.ct_id, c.name, c.set_name, c.card_number,
  'card-' || public.marketplace_url_slug_part(c.name) || '-'
    || public.marketplace_url_slug_part(
         public.marketplace_card_url_collector_number(c.card_number, c.card_id))
    || '-' || public.marketplace_url_slug_part(c.set_name),
  '', '', '', 'Card', 'single', 'card', true, 1
from public.marketplace_search_candidates c;

update public.marketplace_card_urls u
   set canonical_slug_normalized = public.marketplace_search_compact(u.canonical_slug),
       canonical_path = '/marketplace/en/cards/' || u.card_id::text || '/' || u.canonical_slug,
       canonical_path_normalized = lower(
         '/marketplace/en/cards/' || u.card_id::text || '/' || u.canonical_slug);

select public.marketplace_refresh_set_order();
"#;

/// The throwaway database, its connection and the directory its files go in.
struct Fixture {
    /// What the teardown reconnects with: a connection belongs to the runtime that
    /// opened it, and a test that has stopped polling its own cannot drive it.
    base: String,
    url: String,
    conn: Option<PgConnection>,
    dir: PathBuf,
    dropped: bool,
}

impl Fixture {
    /// The database, its schema, its tables, its functions and its rows.
    async fn open(base: &str) -> Result<Fixture, String> {
        let url = fresh(base, DATABASE).await?;
        let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(DATABASE);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).map_err(|error| format!("cannot make {dir:?}: {error}"))?;
        let mut fixture = Fixture {
            base: base.to_string(),
            url,
            conn: None,
            dir,
            dropped: false,
        };
        let conn = connect_to(&fixture.url).await?;
        fixture.conn = Some(conn);
        // The database exists already, so a failure here is taken back at once.
        if let Err(error) = fixture.create().await {
            fixture.teardown().await;
            return Err(error);
        }
        Ok(fixture)
    }

    async fn create(&mut self) -> Result<(), String> {
        for sql in [TABLES, HELPERS, REFRESH, SEED] {
            self.run(sql).await?;
        }
        Ok(())
    }

    fn conn(&mut self) -> Result<&mut PgConnection, String> {
        self.conn
            .as_mut()
            .ok_or_else(|| "the fixture connection is already closed".to_string())
    }

    /// `raw_sql` speaks the simple protocol, so a script of many statements travels whole.
    async fn run(&mut self, sql: &str) -> Result<(), String> {
        let conn = self.conn()?;
        sqlx::raw_sql(sql)
            .execute(conn)
            .await
            .map_err(|error| format!("fixture sql failed: {error}\n---\n{sql}"))?;
        Ok(())
    }

    /// The first column of the first row, as text; a whole number comes back as digits.
    async fn one(&mut self, sql: &str) -> Result<String, String> {
        let rows = sqlx::query(sql)
            .fetch_all(self.conn()?)
            .await
            .map_err(|error| format!("fixture read failed: {error}\n---\n{sql}"))?;
        let row = match rows.first() {
            Some(row) => row,
            None => return Err(format!("no row for: {sql}")),
        };
        let value = row
            .try_get::<String, _>(0)
            .or_else(|_| row.try_get::<i64, _>(0).map(|number| number.to_string()));
        match value {
            Ok(text) => Ok(text),
            Err(_) => Err(format!(
                "the first column of {sql} is neither text nor a number"
            )),
        }
    }

    /// Every row of the three tables as one rendered line, with the columns the undo file
    /// cannot put back taken out. `card` narrows the read to one card's three rows.
    async fn snapshot(&mut self, card: Option<i64>) -> Result<Vec<String>, String> {
        let only = |key: &str| match card {
            Some(id) => format!(" where {key} = {id}"),
            None => String::new(),
        };
        let source = format!("select to_jsonb(t)::text from {SOURCE} t{}", only("id"));
        let candidates = format!(
            "select (to_jsonb(t) - {CANDIDATE_SKIP})::text from {CANDIDATES} t{}",
            only("ct_id")
        );
        let urls = format!(
            "select (to_jsonb(t) - {URL_SKIP})::text from {CARD_URLS} t{}",
            only("ct_id")
        );
        let mut lines = self.rendered(&source).await?;
        lines.extend(self.rendered(&candidates).await?);
        lines.extend(self.rendered(&urls).await?);
        lines.sort();
        Ok(lines)
    }

    /// One line per row of a query that gives back one text column.
    async fn rendered(&mut self, sql: &str) -> Result<Vec<String>, String> {
        let found = sqlx::query(sql)
            .fetch_all(self.conn()?)
            .await
            .map_err(|error| format!("fixture read failed: {error}\n---\n{sql}"))?;
        let mut lines: Vec<String> = Vec::new();
        for row in &found {
            let text = row
                .try_get::<String, _>(0)
                .expect("the rendered row is text");
            lines.push(text);
        }
        Ok(lines)
    }

    /// Where a list or an undo file of this run goes.
    fn path(&self, name: &str) -> String {
        self.dir.join(name).to_string_lossy().to_string()
    }

    /// End the test's own session, then drop the database. The `Drop` below is the same
    /// teardown for a test that never gets here.
    async fn finish(&mut self) {
        if let Some(conn) = self.conn.take() {
            let _ = conn.close().await;
        }
        self.teardown().await;
    }

    /// Drop the database from the runtime that can await it, then say what happened.
    async fn teardown(&mut self) {
        let outcome = drop_database(&self.base).await;
        self.dropped = outcome.is_ok();
        report_teardown(outcome);
    }
}

/// One connection to `url`.
async fn connect_to(url: &str) -> Result<PgConnection, String> {
    let options: PgConnectOptions = url
        .parse()
        .map_err(|error| format!("the test URL does not parse: {error}"))?;
    let conn = PgConnection::connect_with(&options)
        .await
        .map_err(|error| format!("cannot connect to the test database: {error}"))?;
    Ok(conn)
}

/// Drop the database if a previous run left it, create it again, and give back the URL
/// that reaches it.
async fn fresh(base: &str, name: &str) -> Result<String, String> {
    let mut conn = connect_to(base).await?;
    for sql in [
        format!("drop database if exists {name} with (force)"),
        format!("create database {name}"),
    ] {
        sqlx::query(&sql)
            .execute(&mut conn)
            .await
            .map_err(|error| format!("cannot reset {name}: {error}"))?;
    }
    let head = base.rsplit_once('/').map(|pair| pair.0).unwrap_or(base);
    Ok(format!("{head}/{name}"))
}

/// Drop the throwaway database over a session of the caller's own.
async fn drop_database(base: &str) -> Result<(), String> {
    let mut conn = connect_to(base).await?;
    let sql = format!("drop database if exists {DATABASE} with (force)");
    let dropped = sqlx::query(&sql)
        .execute(&mut conn)
        .await
        .map(|_| ())
        .map_err(|error| format!("the database was not dropped: {error}"));
    let _ = conn.close().await;
    dropped
}

/// The one place the fixture's outcome is said out loud.
fn report_teardown(outcome: Result<(), String>) {
    match outcome {
        Ok(()) => println!("catalogue-fix fixture: database {DATABASE} dropped"),
        Err(why) => eprintln!("catalogue-fix fixture: {DATABASE} was left behind: {why}"),
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let base = self.base.clone();
        let dir = self.dir.clone();
        // The test's session is not driven from here: its socket belongs to the test
        // reactor, which by now has stopped polling it. Releasing it closes it.
        self.conn = None;
        if !self.dropped {
            let cleaned = std::thread::spawn(move || teardown_thread(&base));
            match cleaned.join() {
                Ok(outcome) => report_teardown(outcome),
                Err(_) => eprintln!("catalogue-fix fixture: the teardown panicked"),
            }
        }
        std::fs::remove_dir_all(&dir).ok();
    }
}

/// The teardown on a thread of its own: `Drop` cannot await, and the runtime that built
/// the fixture has stopped polling it.
fn teardown_thread(base: &str) -> Result<(), String> {
    let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        return Err("the teardown could not build a runtime".to_string());
    };
    runtime.block_on(drop_database(base))
}

/// Run the built binary: the URL only ever in the environment, never in argv.
fn tool(url: &str, list: &str, undo: Option<&str>) -> (i32, String) {
    let mut command = Exec::new(BIN);
    command.env(WRITER_URL_ENV, url);
    command.arg("--database").arg(DATABASE);
    command.arg("--list").arg(list);
    if let Some(path) = undo {
        command.arg("--undo").arg(path);
        command.arg("--apply");
    }
    let output = command.output().expect("pokoin-catalogue-fix runs");
    let mut text = String::from_utf8_lossy(&output.stdout).to_string();
    text.push_str(&String::from_utf8_lossy(&output.stderr));
    (output.status.code().unwrap_or(-1), text)
}

/// One column of one card's source row, as text.
async fn source_text(fixture: &mut Fixture, card: i64, column: &str) -> String {
    let sql = format!("select {column} from {SOURCE} where id = {card}");
    fixture
        .one(&sql)
        .await
        .expect("the source row holds that column")
}

/// One column of one card's derived row, as text.
async fn candidate_text(fixture: &mut Fixture, card: i64, column: &str) -> String {
    let sql = format!("select {column} from {CANDIDATES} where ct_id = {card}");
    fixture
        .one(&sql)
        .await
        .expect("the derived row holds that column")
}

/// One column of one card's address row, as text.
async fn url_text(fixture: &mut Fixture, card: i64, column: &str) -> String {
    let sql = format!("select {column} from {CARD_URLS} where ct_id = {card}");
    fixture
        .one(&sql)
        .await
        .expect("the address row holds that column")
}

#[tokio::test]
async fn the_reviewed_corrections_are_applied_and_can_be_taken_back() {
    let Ok(base) = std::env::var("POKOIN_TEST_DATABASE_URL") else {
        eprintln!("SKIPPED: catalogue_fix_flow: POKOIN_TEST_DATABASE_URL is unset");
        return;
    };
    let mut fixture = Fixture::open(&base).await.expect("the throwaway database");
    let list = fixture.path("differences.tsv");
    let body = format!("{}\n", LIST_LINES.join("\n"));
    std::fs::write(&list, body).expect("the reviewed list is written");
    let undo = fixture.path("undo.tsv");
    let before = fixture
        .snapshot(None)
        .await
        .expect("the state before the run");
    let neighbour = fixture
        .snapshot(Some(14))
        .await
        .expect("the neighbour rows");

    // A dry run writes nothing: the whole run is one read-only transaction.
    let (dry, said) = tool(&fixture.url, &list, None);
    assert_eq!(dry, 2, "three cards are refused: {said}");
    assert!(said.contains("would change"), "{said}");
    assert!(
        said.contains("refused: changed since the list was made"),
        "{said}"
    );
    assert!(said.contains("refused: edited by hand"), "{said}");
    assert!(
        said.contains("refused: we hold no card of that set yet"),
        "{said}"
    );
    // A card whose set line already matches is a name-only correction.
    assert!(said.contains("21 name Kilo Old -> Kilo New"), "{said}");
    assert!(
        said.contains("42 Empty Set -> 42 Empty Set would change"),
        "{said}"
    );
    let after_dry = fixture
        .snapshot(None)
        .await
        .expect("the state after the dry run");
    assert_eq!(after_dry, before, "a dry run writes nothing");

    // The same list with `--apply`. The undo file is on disk before the first write.
    let (code, said) = tool(&fixture.url, &list, Some(&undo));
    assert_eq!(code, 2, "three cards are refused: {said}");
    assert!(std::fs::metadata(&undo).is_ok(), "the undo file exists");
    let undone = std::fs::read_to_string(&undo).expect("the undo file reads");
    assert!(
        undone.starts_with(HEADER),
        "the undo file carries the header: {undone}"
    );

    // A name: the source row, `blueprint.name` and the nine columns, and nothing else.
    assert_eq!(source_text(&mut fixture, 11, "name").await, "Alpha New");
    assert_eq!(
        source_text(&mut fixture, 11, "blueprint ->> 'name'").await,
        "Alpha New"
    );
    assert_eq!(
        source_text(&mut fixture, 11, "expansion_id::text").await,
        "7"
    );
    let stored = source_text(&mut fixture, 11, "imported_at::text").await;
    assert!(
        stored.starts_with("2026-01-01"),
        "imported_at did not move: {stored}"
    );
    assert_eq!(candidate_text(&mut fixture, 11, "name").await, "Alpha New");
    assert_eq!(
        candidate_text(&mut fixture, 11, "set_name").await,
        "Base Set"
    );
    let search = candidate_text(&mut fixture, 11, "search_text").await;
    assert!(search.starts_with("alpha new"), "{search}");

    // A set: the new `expansion` is copied whole from another source row of this database.
    assert_eq!(
        source_text(&mut fixture, 12, "expansion_id::text").await,
        "9"
    );
    assert_eq!(
        source_text(&mut fixture, 12, "expansion ->> 'name'").await,
        "Base Set Two"
    );
    assert_eq!(
        source_text(&mut fixture, 12, "blueprint ->> 'expansion_id'").await,
        "9"
    );
    assert_eq!(source_text(&mut fixture, 12, "name").await, "Bravo Old");
    assert_eq!(
        candidate_text(&mut fixture, 12, "set_name").await,
        "Base Set Two"
    );
    assert_eq!(
        candidate_text(&mut fixture, 12, "expansion_name").await,
        "basesettwo"
    );

    // Both on one card: one statement touched the source row once.
    assert_eq!(source_text(&mut fixture, 13, "name").await, "Charlie New");
    assert_eq!(
        source_text(&mut fixture, 13, "expansion_id::text").await,
        "9"
    );
    assert_eq!(
        candidate_text(&mut fixture, 13, "set_name").await,
        "Base Set Two"
    );
    assert_eq!(url_text(&mut fixture, 13, "set_name").await, "Base Set Two");

    // A card the list no longer describes, and a text edited by hand: neither is written.
    assert_eq!(source_text(&mut fixture, 15, "name").await, "Echo Changed");
    assert_eq!(
        candidate_text(&mut fixture, 16, "search_text").await,
        "edited by hand"
    );
    assert_eq!(
        source_text(&mut fixture, 18, "expansion_id::text").await,
        "7"
    );

    // The older rarity list: the run accepted it and wrote the new text with it.
    let older = candidate_text(&mut fixture, 17, "search_text").await;
    assert!(older.contains("golf new"), "{older}");
    assert!(
        older.contains("rr sr"),
        "the older list was not used: {older}"
    );

    // Two cards that end up with the same address text, and the counts of both groups.
    // `is_unique` is read as `::text`, where Postgres writes `t` and `f`.
    let slug = url_text(&mut fixture, 19, "canonical_slug").await;
    assert_eq!(slug, url_text(&mut fixture, 20, "canonical_slug").await);
    assert_eq!(slug, "card-twin-shared-7-95-base-set");
    for card in [19_i64, 20_i64] {
        assert_eq!(url_text(&mut fixture, card, "is_unique::text").await, "f");
        assert_eq!(
            url_text(&mut fixture, card, "duplicate_group_size::text").await,
            "2"
        );
    }

    // A card whose set line already matches: only its name changes.
    assert_eq!(source_text(&mut fixture, 21, "name").await, "Kilo New");
    assert_eq!(
        source_text(&mut fixture, 21, "blueprint ->> 'name'").await,
        "Kilo New"
    );
    assert_eq!(
        source_text(&mut fixture, 21, "expansion_id::text").await,
        "42"
    );
    assert_eq!(
        candidate_text(&mut fixture, 21, "set_name").await,
        "Empty Set"
    );

    // A card the list does not name stays byte for byte the same, in all three rows.
    assert_eq!(
        fixture
            .snapshot(Some(14))
            .await
            .expect("the neighbour rows"),
        neighbour
    );
    assert_eq!(url_text(&mut fixture, 14, "is_unique::text").await, "t");
    assert_eq!(
        url_text(&mut fixture, 14, "duplicate_group_size::text").await,
        "1"
    );

    // The refresh after the last card counted the cards that joined the new set.
    let sql = "select catalog_card_count from public.marketplace_set_card_counts";
    let counted = fixture
        .one(&format!("{sql} where set_name = 'Base Set Two'"))
        .await
        .expect("the set was counted");
    assert_eq!(counted, "3", "the cards that joined the set were counted");

    // The undo file taken back as a list: everything returns, row by row.
    let second = fixture.path("undo-back.tsv");
    let (back, said) = tool(&fixture.url, &undo, Some(&second));
    assert_eq!(back, 0, "the undo run corrects every card: {said}");
    let after_undo = fixture
        .snapshot(None)
        .await
        .expect("the state after the undo run");
    assert_eq!(after_undo, before, "the undo run took everything back");
    assert_eq!(
        fixture
            .snapshot(Some(14))
            .await
            .expect("the neighbour rows"),
        neighbour
    );

    fixture.finish().await;
}
