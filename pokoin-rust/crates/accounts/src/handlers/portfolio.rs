//! Portfolio routes.
//!
//! * `marketplace-portfolio-history` — the stored daily collection-value series.
//!   Card values come from CardTrader sold medians only, so the pricing rules
//!   live in [`crate::domain::portfolio_history`]. A stored series that is on
//!   the current basis answers the request at once and is recomputed behind it;
//!   the other games of its past days are added by the first such recompute that
//!   every game answered for.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use serde_json::{json, Map, Value as Json};
use tracing::Instrument;

use crate::domain::portfolio_catalog::{
    catalog_select_sql, is_undefined_table, listing_join_sql, react_image_urls, urls_join_sql,
};
use crate::domain::portfolio_history::{
    add_utc_days, backfill_plan, build_daily_series_with_segments, clean_days, coerce_date_millis,
    field_i64, firestore_document_bytes, frozen_card_days, frozen_segment_days,
    games_backfill_field, games_coverage_missing, holding_slices, keep_stored_days,
    sold_price_book, stored_is_current, stored_is_fresh, stored_segments_revision, top_movers,
    utc_day_key_ms, wallet_series, Backfill, Holding, Mover, PricePoint, CARDS_BY_BLUEPRINT_SQL,
    GAMES_BACKFILL_FIELD, GAMES_COVERAGE, HISTORY_DAYS, HOLDINGS_SQL, PRICE_BASIS, SERIES_REVISION,
    SOLD_BY_BLUEPRINT_SQL,
};
use crate::domain::portfolio_segments::{
    apply_catalog_rows, fit_segments_budget, game_of, merge_segment_labels, other_game_holdings,
    segment_defs, segment_holdings, set_labels, POKEMON, SEGMENTS_REVISION, UNKNOWN_GAME,
};
use crate::error::{ApiError, Result};
use crate::firestore::{Direction, DocData, Firestore, Query as FirestoreQuery};
use crate::sql::{row_text, MarketplaceDb, SqlParam};
use crate::state::DomainState;

use super::{apply_cors, json_with_cors, method_not_allowed, require_claims};

const HISTORY: &str = "portfolio_history";
const LEDGER: &str = "ledger_entries";
const BALANCES: &str = "balances";
const LEDGER_PAGE: i64 = 200;

/// What the market read model answers with: the held slices, their sold price
/// book, the same rows grouped per dashboard segment, the set names those
/// segments are labelled by, and how each game it was asked about answered.
type CardBook = (
    Vec<Holding>,
    HashMap<String, Vec<PricePoint>>,
    BTreeMap<String, Vec<Holding>>,
    BTreeMap<String, String>,
    GamesReport,
);

/// The most games one seller's collection prices out of their own databases.
/// Past this, the games with the fewest cards are held and left unpriced; no
/// collection opens an unbounded number of pools for one request.
const OTHER_GAME_MAX: usize = 8;

/// What the stored `segments` may cost the history document. Firestore refuses a
/// document past 1 MiB, and a document that cannot be written makes every later
/// request recompute and fail again, so the series is trimmed well inside it.
const SEGMENT_BUDGET_BYTES: usize = 600_000;

/// What the whole document may cost when a recompute is about to raise its days. The raise
/// only ever adds — it lengthens two numbers on every past day and writes a
/// `gamesBackfill` beside them — and it is the one part of the write the segment budget
/// cannot trim, so it is measured on its own: past this nothing is raised for that seller
/// at all, and their series simply stays as it was stored. Well inside the MiB Firestore
/// refuses, with room for the day rows the budget leaves in place.
const GAMES_BACKFILL_MAX_BYTES: usize = 900_000;

/// What one game's own catalog knows about its held cards, looked up by public
/// card id. `ct_id` is the CardTrader blueprint its sold prices are filed under,
/// and those ids are unique across games, so one price book holds them all.
/// `set_name` is the display name and `expansion_name` the normalised one
/// (`Vendetta` and `vendetta`), so the label reads the way the game's own pages
/// title it and the normalised name is only the fallback.
const GAME_CATALOG_SQL: &str = "\
  select card_id::text as card_id, ct_id::text as blueprint_id, \
         coalesce(nullif(set_name, ''), expansion_name, '') as set_name, \
         coalesce(product_type, 'card') as product_type \
  from public.marketplace_search_candidates \
  where card_id = any($1::bigint[])";

/// A `bigint` column that arrived as text, or nothing when it is not an id.
pub(crate) fn numeric_id(text: &str) -> Option<i64> {
    if text.is_empty() || !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    text.parse::<i64>().ok()
}

/// Every game but Pokémon that the collection holds cards of, each with the card
/// ids to look up in its own database. The games with the most cards held come
/// first, ties in id order.
fn other_game_cards(rows: &[Json]) -> Vec<(String, Vec<i64>)> {
    let mut per_game: BTreeMap<String, (i64, BTreeSet<i64>)> = BTreeMap::new();
    for row in rows {
        let game = game_of(row);
        if game == POKEMON {
            continue;
        }
        let entry = per_game.entry(game).or_default();
        entry.0 += field_i64(row, "quantity").max(0);
        if let Some(id) = numeric_id(&row_text(row, "card_id")) {
            entry.1.insert(id);
        }
    }
    let mut games: Vec<(String, (i64, BTreeSet<i64>))> = per_game.into_iter().collect();
    games.sort_by_key(|entry| std::cmp::Reverse(entry.1 .0));
    games
        .into_iter()
        .map(|(game, (_, ids))| (game, ids.into_iter().collect()))
        .collect()
}

/// Which games this request asks a database for, and which it leaves alone:
/// `([game → its card ids], [games with no lookup at all])`.
///
/// A nameless game is always in the second list, because there is no database to
/// ask: [`crate::domain::marketplace_game::normalize_game`] reports any id the game table does not know as Pokémon,
/// so asking for `unknown` would read the Pokémon catalog. So is every game past
/// [`OTHER_GAME_MAX`]: its rows keep whatever the Pokémon catalog join matched on
/// their public card id, which is a foreign card's blueprint, until they are
/// cleared.
fn games_to_price(rows: &[Json]) -> (Vec<(String, Vec<i64>)>, Vec<String>) {
    let mut priced = Vec::new();
    let mut cleared = Vec::new();
    for (game, ids) in other_game_cards(rows) {
        if game == UNKNOWN_GAME || priced.len() >= OTHER_GAME_MAX {
            cleared.push(game);
        } else {
            priced.push((game, ids));
        }
    }
    (priced, cleared)
}

/// One game's catalog rows and the sold prices of the blueprints they named.
pub(crate) struct GamePrices {
    pub(crate) catalog: Vec<Json>,
    pub(crate) sold: Vec<Json>,
}

/// The table every sold median lives in, per game database. Its absence is what
/// says a game's sales are not on this platform at all.
const SOLD_TABLE: &str = "public.cardtrader_sold_daily";

/// The table that names a held card of a game — the CardTrader blueprint it is, its set
/// and its product type. Its absence says none of that game is on the platform, which is
/// as final a fact as having no sold prices and nothing like a read that failed.
const CATALOG_TABLE: &str = "public.marketplace_search_candidates";

/// One of the two tables a game's own database is read out of, which is what a failed
/// query of it probes before deciding why the game did not answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GameTable {
    Catalog,
    Sold,
}

impl GameTable {
    /// The qualified table name the probe asks the database for.
    fn name(self) -> &'static str {
        match self {
            Self::Catalog => CATALOG_TABLE,
            Self::Sold => SOLD_TABLE,
        }
    }

    /// What it means for this table to be gone: nothing about this game is on the
    /// platform, and no later read changes that.
    fn absent_miss(self) -> GameMiss {
        match self {
            Self::Catalog => GameMiss::NoCatalog,
            Self::Sold => GameMiss::NoSoldTable,
        }
    }
}

/// Why a query of one game's own database failed, from what the probe of that table
/// answered (`None` when the probe itself could not be asked). Only a probe that found the
/// table actually gone is a verdict that the game is unpriceable; a probe that failed to
/// answer leaves the table in place, because a question nobody could ask says nothing
/// about what this game is worth.
fn miss_of_query(table: GameTable, probe: Option<bool>, error: String) -> GameMiss {
    if probe.unwrap_or(true) {
        return GameMiss::Transient(error);
    }
    table.absent_miss()
}

/// Whether this database has `table`, or why the probe could not say.
async fn probe_table(db: &MarketplaceDb, table: GameTable) -> Option<bool> {
    relation_exists(db, table.name())
        .await
        .map_err(
            |error| tracing::debug!(table = table.name(), %error, "portfolio table probe failed"),
        )
        .ok()
}

/// Why a game's own database did not answer, or that it did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum GameMiss {
    /// Nothing resolves a database for this game: its cards are held and unpriced,
    /// and no read could have changed that.
    NoDatabase,
    /// The game's own database has no catalog to name its held cards from: none of this
    /// game is on the platform, so its cards are held and unpriced for good.
    NoCatalog,
    /// The database answered for its catalog but has no sold table: what this game
    /// sold for is not on the platform either.
    NoSoldTable,
    /// A read that could have answered and did not — it timed out, or its
    /// connection or its query failed. Nothing about the collection follows from it.
    Transient(String),
}

impl GameMiss {
    /// Whether this miss leaves the answer *incomplete* rather than merely
    /// unanswered: only a read that could have answered and did not is a fact about
    /// this request. It is what stops a valuation from drawing a total over a game
    /// that did not answer. A game this platform never prices is not half a market;
    /// it is a game with no prices. The marker a stored history document carries asks
    /// [`GameMiss::blocks_marker`] instead, which holds back on more.
    fn blocks_backfill(&self) -> bool {
        !matches!(self, Self::NoDatabase | Self::NoCatalog | Self::NoSoldTable)
    }

    /// Whether a *stored document* may be marked as covering its games over this miss.
    /// The verdict above is about the answer of one request; this is about a document
    /// that promises games on days it no longer re-reads. A read that could have
    /// answered and did not leaves those days possibly still missing a game, and so does
    /// a database whose catalog is not there to be read: nothing forces a refresh any
    /// more, so holding the marker back costs that game nothing but the days it is not in
    /// yet. Only a platform that never prices a game — no database, no sold table — is a
    /// fact the marker may be written over.
    fn blocks_marker(&self) -> bool {
        !matches!(self, Self::NoDatabase | Self::NoSoldTable)
    }

    /// The miss as one line of log text.
    fn reason(&self) -> &str {
        match self {
            Self::NoDatabase => "no database is configured for this game",
            Self::NoCatalog => "its database has no card catalog",
            Self::NoSoldTable => "its database has no sold prices",
            Self::Transient(error) => error,
        }
    }
}

/// How the price read of one game ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum GamePricing {
    /// Its catalog and its sold medians answered — including when nothing sold.
    Priced,
    /// This platform never prices it, and never will.
    NotPriceable,
    /// It should have answered, and did not.
    Failed,
}

/// One game's read as [`price_other_games`] saw it: the read itself, or the fact
/// that it never came back. The timeout is the caller's, so the verdict is a
/// function of something a test can hand it directly.
#[derive(Debug)]
enum GameLookup {
    Answered(std::result::Result<(), GameMiss>),
    TimedOut,
}

/// The verdict of one lookup.
fn pricing_of(lookup: GameLookup) -> GamePricing {
    match lookup {
        GameLookup::Answered(Ok(())) => GamePricing::Priced,
        GameLookup::Answered(Err(miss)) => {
            if miss.blocks_backfill() {
                GamePricing::Failed
            } else {
                GamePricing::NotPriceable
            }
        }
        GameLookup::TimedOut => GamePricing::Failed,
    }
}

/// What the death of one game's pricing task says about that read.
///
/// A task that died of a panic is a bug in this crate rather than a condition of the
/// market, and the panic is raised again in the caller: the read used to be awaited
/// where it is now spawned, and an unwinding request is what kept a recompute from
/// storing a day that is missing a game. A task that was cancelled is the other case —
/// it answered nothing of what it was asked, which is precisely what [`GamePricing`]
/// records, and it is logged once with the name this side kept, because there is no
/// second pass over the games that never answered and a death must not also be reported
/// as a timeout.
///
/// Only a task that died while its owner was still waiting is ever seen here: an owner
/// that went away takes its [`GameReads`] — and with it every read of that call — with
/// it, and there is nobody left to report a failure to.
fn verdict_of_task_death(game: &str, error: tokio::task::JoinError) -> GamePricing {
    match error.try_into_panic() {
        Ok(payload) => std::panic::resume_unwind(payload),
        Err(error) => {
            tracing::error!(
                %error,
                game = %game,
                "a portfolio game pricing task did not answer; its cards stay unpriced"
            );
            GamePricing::Failed
        }
    }
}

/// The game reads of one [`price_other_games_from`] call, so that they end with it.
///
/// Dropping a `JoinHandle` does not stop the task: it detaches it, and the read goes on
/// asking that game's database for the whole of its own [`OTHER_GAME_TIMEOUT`] while
/// nobody waits for the answer. That is not a small thing to leave behind — a valuation
/// pays for its reads with the process's slot and its seller's claim, and a request that
/// stopped waiting (the twelve-second deadline, a browser that gave up, a panic in a
/// sibling read) would otherwise hand both back and let the abandoned reads keep running
/// beside whoever was admitted next. So this holds each task's abort handle rather than
/// its result: dropping the call's future aborts every read of that call, the one being
/// awaited included, which is what the history route did for itself while it awaited
/// each game in place of spawning it.
///
/// An abort is a request and not yet the fact: the runtime destroys each child future the
/// next time it polls it, so for a moment the call has stopped waiting and its readers
/// still exist. What a caller usually needs to bound is not the task but what the task was
/// paid for, which is [`KeepAlive`]'s job and not this one.
#[derive(Default)]
struct GameReads(Vec<tokio::task::AbortHandle>);

impl GameReads {
    fn keep(&mut self, task: &tokio::task::JoinHandle<GameAnswer>) {
        self.0.push(task.abort_handle());
    }
}

impl Drop for GameReads {
    fn drop(&mut self) {
        for task in &self.0 {
            task.abort();
        }
    }
}

/// What a caller hands to [`price_other_games_from`] so that its guard outlives the reads
/// rather than only the call.
///
/// Asking for an abort is not the abort having happened: [`GameReads`] marks every child
/// as cancelled and the runtime destroys each future whenever it next gets the chance, so
/// a call that was dropped has, for that moment, left its readers alive. A caller whose
/// reads are paid for by something another request wants — the collections valuation's
/// process slot and its seller's claim — cannot hand those back at that moment without
/// letting the next valuation of the same seller read the same card servers beside readers
/// that were never cancelled yet. So each spawned read owns a clone of this token and
/// drops it only when its own future is destroyed, and the guard ends when the last clone
/// does: the owner **and** every read of that call.
///
/// The child checks nothing and waits for nothing here. It holds a value, which is the
/// only way to tie a lifetime to a future the caller does not own.
#[derive(Clone, Default)]
pub(crate) struct KeepAlive {
    /// The guard, if the caller has one. Like every other field that exists to be
    /// dropped, this is never read.
    _guard: Option<Arc<dyn Send + Sync>>,
}

impl KeepAlive {
    /// A token whose clones are the caller's guard: every read of this call keeps one, so
    /// the guard is dropped when the owner and every read of the call have been destroyed.
    pub(crate) fn of<T: Send + Sync + 'static>(guard: &Arc<T>) -> Self {
        Self {
            _guard: Some(guard.clone() as Arc<dyn Send + Sync>),
        }
    }

    /// A caller with no guard to protect: the history route holds nothing another request
    /// is waiting for, so its reads are tied to nothing.
    pub(crate) fn none() -> Self {
        Self::default()
    }
}

/// How every game of one collection answered, and so whether a recompute may
/// record that its stored days now cover them all, or whether a valuation may
/// draw a total at all.
#[derive(Debug, Default)]
pub(crate) struct GamesReport {
    pricing: BTreeMap<String, GamePricing>,
    /// Whether one of the reads was out of a database that leaves the coverage marker
    /// held back although its verdict says the game is priceable (see
    /// [`GameMiss::blocks_marker`]).
    marker_blocked: bool,
}

impl GamesReport {
    pub(crate) fn record(&mut self, game: &str, pricing: GamePricing) {
        self.pricing.insert(game.to_string(), pricing);
    }

    /// One game whose read holds the coverage marker of a stored document back.
    pub(crate) fn block_marker(&mut self) {
        self.marker_blocked = true;
    }

    /// Whether nothing was left unanswered: every game either priced or was one this
    /// platform never prices. A seller who holds no other game at all is in here,
    /// because there was no game to ask.
    pub(crate) fn complete(&self) -> bool {
        !self
            .pricing
            .values()
            .any(|pricing| *pricing == GamePricing::Failed)
    }

    /// Whether a recompute may mark its document as covering its games: every game
    /// answered for, and no day promised a game whose own database had nothing to read.
    pub(crate) fn marks_games_covered(&self) -> bool {
        self.complete() && !self.marker_blocked
    }
}

/// How long one game's own database may take. A seller with a Riftbound collection
/// must not watch their history wait on a Riftbound server: past this the game's
/// cards are held and unpriced, the way they are when its database errors.
const OTHER_GAME_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(4);

/// Which games a read of the card book asks about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GameScope {
    /// Every game the collection holds, each priced out of its own database.
    AllGames,
    /// Pokémon rows only: no other game's database is contacted, and a card of
    /// another game is not in the answer at all.
    PokemonOnly,
}

/// A read that runs on a task another thread polls: the boxed future every market
/// seam in this file hands back, so the same call works for a database and for a
/// test's paused clock.
pub(crate) type BoxFuture<'a, T> =
    std::pin::Pin<Box<dyn std::future::Future<Output = T> + Send + 'a>>;

/// What one game's database answered, or the reason it did not.
///
/// The failure is the reason alone, not an [`ApiError`]: the callers hold that game's
/// cards unpriced and one of them decides whether that leaves the answer incomplete
/// (see [`GamesReport`]), so which of the reasons it was matters more than any
/// message.
pub(crate) type GameOutcome = std::result::Result<GamePrices, GameMiss>;

/// What the task that asked one game answers with: the game, whether it answered
/// inside [`OTHER_GAME_TIMEOUT`], and what its database said.
type GameAnswer = (
    String,
    std::result::Result<GameOutcome, tokio::time::error::Elapsed>,
);

/// One game's own database, which is where its catalog and its sold medians live
/// (see [docs/GAMES.md](docs/GAMES.md)). A card id is only unique inside it.
///
/// This is the only part of [`price_other_games_from`] that reaches the network, so
/// it is the part a test replaces: the window of a market read is then proven on a
/// paused tokio clock rather than on a socket and a wall clock. A unit-test binary
/// runs its tests on parallel threads over one shared process environment and one
/// shared host, so neither the configuration of a game's database nor the time a
/// request spent waiting is something it may assert on.
///
/// What an implementation decides for itself is *which* games it can answer for.
/// [`read_game_prices`] asks the deployment's own configuration, and a test's source
/// answers for every game it is handed: the verdict of a report is about the reads
/// that were asked for, so replacing the configuration with a stub would turn "this
/// platform never prices that game" into a fact a test could claim to have proven.
pub(crate) trait GamePriceSource: Send + Sync + 'static {
    fn read<'a>(&'a self, game: String, card_ids: Vec<i64>) -> BoxFuture<'a, GameOutcome>;
}

/// The real source: the per-game pool [`game_db`] resolves for the game's own URL.
///
/// It owns its `DomainState` handle because a read is spawned onto the shared runtime
/// and so must outlive the request that asked for it; `DomainState` is a handful of
/// `Arc`s, which is what the old per-task `state.clone()` cost as well.
struct DatabaseGames {
    state: DomainState,
}

impl GamePriceSource for DatabaseGames {
    fn read<'a>(&'a self, game: String, card_ids: Vec<i64>) -> BoxFuture<'a, GameOutcome> {
        let state = &self.state;
        Box::pin(async move { read_game_prices(state, &game, &card_ids).await })
    }
}

async fn read_game_prices(
    state: &DomainState,
    game: &str,
    card_ids: &[i64],
) -> std::result::Result<GamePrices, GameMiss> {
    if card_ids.is_empty() {
        return Ok(GamePrices {
            catalog: Vec::new(),
            sold: Vec::new(),
        });
    }
    // Asked with nothing to ask is the platform's answer, not this request's, and it
    // is decided before the pool: `game_db` would report the same fact as an
    // [`ApiError`] whose message a caller is not allowed to read as a verdict.
    if !state.game_has_database(game) {
        return Err(GameMiss::NoDatabase);
    }
    let db =
        game_db(state, game).map_err(|error| GameMiss::Transient(error.message().to_string()))?;
    let catalog = match db
        .query_json(GAME_CATALOG_SQL, &[SqlParam::IntArray(card_ids.to_vec())])
        .await
    {
        Ok(rows) => rows,
        Err(error) => {
            // Ask the database whether it has the catalog table at all, the same way its
            // sold table is asked: a game whose cards are not on the platform is never
            // priceable, and that must not be mistaken for a read that could have
            // answered and did not.
            return Err(miss_of_query(
                GameTable::Catalog,
                probe_table(&db, GameTable::Catalog).await,
                error.to_string(),
            ));
        }
    };
    let blueprints: BTreeSet<i64> = catalog
        .iter()
        .filter_map(|row| numeric_id(&row_text(row, "blueprint_id")))
        .collect();
    let sold = if blueprints.is_empty() {
        Vec::new()
    } else {
        match db
            .query_json(
                SOLD_BY_BLUEPRINT_SQL,
                &[SqlParam::IntArray(blueprints.into_iter().collect())],
            )
            .await
        {
            Ok(rows) => rows,
            Err(error) => {
                return Err(miss_of_query(
                    GameTable::Sold,
                    probe_table(&db, GameTable::Sold).await,
                    error.to_string(),
                ));
            }
        }
    };
    Ok(GamePrices { catalog, sold })
}

/// Every game but Pokémon, priced out of its own database: its catalog says which
/// CardTrader blueprint, set and product type a held card is, and its
/// `cardtrader_sold_daily` says what that blueprint sold for.
///
/// A game whose database is not configured, has no catalog or no sold table, answers
/// with an error, or answers later than [`OTHER_GAME_TIMEOUT`] keeps its cards **held
/// and unpriced**: it is logged once with its id, its rows lose the blueprint id the
/// Pokémon join matched on their card id, and neither the series nor any other game
/// is affected. [`games_to_price`] lists the games that never get asked at all, and
/// they are cleared the same way.
///
/// The games that are asked are asked **at the same time**: one slow card server
/// costs this request its own timeout, never the sum of every game the seller
/// collects, which is what one read after another would have cost. The window that
/// bounds it is proven by `three_slow_games_are_asked_at_the_same_time` below with a
/// source that spends virtual time, so the assertion is about this scheduling and
/// not about a machine's speed. Each read runs in the **request's own span**, so what
/// a game's database logs lands in the trace the edge prints for that request rather
/// than in a detached one; and the games are awaited by name, so a task that dies is
/// the one line above and not also the timeout line. A task that died of a panic is not
/// answered at all — the panic is raised again in the caller, exactly as it unwound the
/// request when the read was awaited in place of being spawned (see
/// [`verdict_of_task_death`]).
///
/// Spawning costs the other half of that, and two guards pay for it: **the reads of one
/// call end with the call**. A request that stops waiting — the collections valuation's
/// deadline, a browser that gave up, a sibling read that panicked — unwinds this future
/// after having spawned reads it will never await, and a dropped `JoinHandle` leaves its
/// task running: abandoned reads would go on asking three, five, thirteen card servers for
/// up to [`OTHER_GAME_TIMEOUT`] each. [`GameReads`] asks the runtime to stop them, and
/// [`KeepAlive`] makes the stop *count*: the caller hands its guard down and every read
/// that was started holds it, so whatever the guard pays for — a valuation's slot and its
/// seller's claim — is given back only once the owner and every one of those read futures
/// are gone. A history request that awaited each read inline never had the hole and holds
/// nothing here.
///
/// What the caller gets back is the same story per game as a verdict, because "held
/// and unpriced" covers two very different facts: a game this platform never prices,
/// and a read that failed *this time*. Only the second leaves the answer incomplete
/// (see [`GamesReport`]).
///
/// The stored history series asks one thing more of that report: a day it is adding
/// games to is a promise about games its own database was read for, so a database that
/// has no catalog to read holds the coverage marker back even when the verdict below
/// calls that game priceable (see [`GameMiss::blocks_marker`]).
///
/// [`price_other_games`] is this with the real, database-backed source.
pub(crate) async fn price_other_games(
    state: &DomainState,
    rows: &mut [Json],
    sold: &mut Vec<Json>,
    keep_alive: KeepAlive,
) -> GamesReport {
    price_other_games_from(
        &Arc::new(DatabaseGames {
            state: state.clone(),
        }),
        rows,
        sold,
        keep_alive,
    )
    .await
}

pub(crate) async fn price_other_games_from<S: GamePriceSource>(
    source: &Arc<S>,
    rows: &mut [Json],
    sold: &mut Vec<Json>,
    keep_alive: KeepAlive,
) -> GamesReport {
    let (priced, cleared) = games_to_price(rows);
    let mut report = GamesReport::default();
    for game in cleared {
        // This game's database was never asked, so the blueprint, set and product
        // type the Pokémon catalog join matched on its card ids describe another
        // game's card. Without them the cards are held and unpriced.
        apply_catalog_rows(&game, rows, &[]);
        // Not asked is not a failed read: this platform is choosing not to price it.
        report.record(&game, GamePricing::NotPriceable);
    }
    // What one spawned game read, kept beside the game's own name: a task that dies
    // cannot hand its name back, and the name is what its rows are cleared by.
    let mut joins: Vec<(String, tokio::task::JoinHandle<GameAnswer>)> = Vec::new();
    // Every task started below is registered here as it is started, so that this
    // future ending — by an answer, a deadline, an abandoned request or a panic in one
    // of these tasks — ends the reads with it rather than leaving them detached.
    let mut in_flight = GameReads::default();
    for (game, ids) in priced {
        let source = source.clone();
        let name = game.clone();
        // The caller's guard, owned here as well as by the call: it goes back only when
        // this future is destroyed, which the runtime does on its own schedule after
        // [`GameReads`] asked for the abort.
        let keep_alive = keep_alive.clone();
        let answer = async move {
            let _keep_alive = keep_alive;
            let outcome =
                tokio::time::timeout(OTHER_GAME_TIMEOUT, source.read(game.clone(), ids)).await;
            (game, outcome)
        }
        // The request's own span, not a detached one: the line a game's read writes
        // belongs to the trace the edge prints for the request that asked for it.
        .instrument(tracing::Span::current());
        let task = tokio::spawn(answer);
        in_flight.keep(&task);
        joins.push((name, task));
    }
    for (game, answer) in joins {
        // The task names its own game too; the name kept here is the one that is
        // still known when the task has nothing to say.
        let (_, outcome) = match answer.await {
            Ok(done) => done,
            // A game read that died of a panic is a bug in this crate, not a condition
            // of the market, and it is raised again rather than answered: a read that
            // is awaited directly unwinds the whole request, and only that stops a
            // history recompute from storing — and the collections route from
            // answering — a book that is silently missing a game.
            Err(error) => {
                let pricing = verdict_of_task_death(&game, error);
                apply_catalog_rows(&game, rows, &[]);
                report.record(&game, pricing);
                continue;
            }
        };
        let lookup = match outcome {
            Ok(Ok(prices)) => {
                apply_catalog_rows(&game, rows, &prices.catalog);
                sold.extend(prices.sold);
                GameLookup::Answered(Ok(()))
            }
            Ok(Err(miss)) => {
                tracing::warn!(
                    game = %game,
                    reason = %miss.reason(),
                    "portfolio game prices are unavailable; its cards stay unpriced"
                );
                apply_catalog_rows(&game, rows, &[]);
                GameLookup::Answered(Err(miss))
            }
            Err(_elapsed) => {
                tracing::warn!(
                    game = %game,
                    "portfolio game prices timed out; its cards stay unpriced"
                );
                apply_catalog_rows(&game, rows, &[]);
                GameLookup::TimedOut
            }
        };
        if let GameLookup::Answered(Err(miss)) = &lookup {
            if miss.blocks_marker() {
                report.block_marker();
            }
        }
        report.record(&game, pricing_of(lookup));
    }
    report
}

/// A card of another game has no Pokémon blueprint to move and no Pokémon picture
/// to show, so a [`GameScope::PokemonOnly`] read answers without it — and never
/// asks that game's database.
fn keep_pokemon_rows(rows: &mut Vec<Json>) {
    rows.retain(|row| game_of(row) == POKEMON);
}

/// The held slices and their sold price book plus the same holdings grouped per
/// segment, or `None` when the market read model is unavailable (the caller then
/// serves the last good series).
///
/// [`GameScope::PokemonOnly`] leaves the other games out of the answer entirely and
/// never asks one of their databases; it is for the callers that rank Pokémon
/// printings alone. Its report is empty, which reads as complete: no game was left
/// unanswered because none was asked about.
async fn read_card_book(
    state: &DomainState,
    db: &MarketplaceDb,
    uid: &str,
    scope: GameScope,
) -> Option<CardBook> {
    let mut held = match db
        .query_json(HOLDINGS_SQL, &[SqlParam::Text(uid.to_string())])
        .await
    {
        Ok(rows) => rows,
        Err(error) => {
            tracing::error!(%error, "portfolio card book failed");
            return None;
        }
    };
    // The other games first: their rows only carry a priceable blueprint id once
    // their own catalog has confirmed one, and the sold query below reads them.
    let mut other_sold: Vec<Json> = Vec::new();
    let games = if scope == GameScope::AllGames {
        // How the games answered is reported here and not acted on: the stored series
        // is a daily graph whose line for today is drawn from what answered, and it
        // has priced partial books since before this report existed. The collections
        // valuation is the read that refuses to draw over a game that failed
        // (see [`GamesReport`] and `read_collection_book`). The history recompute carries
        // the report no further than its coverage marker, which asks the report whether
        // it may be written at all (see [`GamesReport::marks_games_covered`]).
        // No guard to keep alive: this route holds no valuation slot and no refresh
        // claim while it reads, so its reads are tied to nothing but this request.
        price_other_games(state, &mut held, &mut other_sold, KeepAlive::none()).await
    } else {
        keep_pokemon_rows(&mut held);
        GamesReport::default()
    };
    let ids: BTreeSet<i64> = held
        .iter()
        .filter(|row| game_of(row) == POKEMON)
        .filter_map(|row| numeric_id(&row_text(row, "blueprint_id")))
        .collect();
    let mut sold = if ids.is_empty() {
        Vec::new()
    } else {
        match db
            .query_json(
                SOLD_BY_BLUEPRINT_SQL,
                &[SqlParam::IntArray(ids.into_iter().collect())],
            )
            .await
        {
            Ok(rows) => rows,
            Err(error) => {
                tracing::error!(%error, "portfolio sold book failed");
                return None;
            }
        }
    };
    sold.append(&mut other_sold);
    let segments = segment_holdings(&held);
    let labels = set_labels(&held);
    Some((
        holding_slices(&held),
        sold_price_book(&sold),
        segments,
        labels,
        games,
    ))
}

/// The card book of one history recompute, held behind an opaque handle: the market
/// read model's answer and how each game answered, and nothing a caller may take apart.
/// The job that counts a backfill hands one straight to [`compute_history_series`].
#[derive(Debug)]
pub struct HistoryCardBook(CardBook);

impl HistoryCardBook {
    /// How many of a game's own databases were read to price this book: one for each game
    /// whose catalog and whose sold medians answered. A game this platform never prices,
    /// and one that did not answer, are no reads that happened.
    pub fn game_reads(&self) -> usize {
        let (_, _, _, _, games) = &self.0;
        games
            .pricing
            .values()
            .filter(|pricing| **pricing == GamePricing::Priced)
            .count()
    }
}

/// (a) The card book a history recompute reads: the held slices, their sold price book,
/// the segments they are cut into, the names those segments are labelled by, and how each
/// game answered. `None` when the market read model is unavailable or fails, which is the
/// answer that recomputes nothing and writes nothing.
pub async fn read_history_card_book(
    state: &DomainState,
    db: &MarketplaceDb,
    uid: &str,
) -> Option<HistoryCardBook> {
    read_card_book(state, db, uid, GameScope::AllGames)
        .await
        .map(HistoryCardBook)
}

/// A stored history document: its fields, and the instant Firestore last wrote it.
///
/// The update time is kept *beside* the JSON and never written into it, because it is
/// what a recompute compares before it replaces a document another process may have
/// finished (see [`WriteGuard`]) and it is Firestore's own fact, not ours to store.
#[derive(Debug, Clone)]
struct StoredHistory {
    doc: Json,
    updated_at_ms: Option<i64>,
}

impl StoredHistory {
    /// The guard a recompute of this document writes under.
    fn write_guard(&self) -> WriteGuard {
        if games_coverage_missing(Some(&self.doc)) {
            return WriteGuard::WhileUnmoved {
                updated_at_ms: self.updated_at_ms,
            };
        }
        WriteGuard::Plain
    }
}

/// Whether a history write may replace the stored document outright.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WriteGuard {
    /// Nothing was stored, or what was stored already carries the marker: either way
    /// there is no backfilled document here to lose, so the series just computed
    /// replaces it exactly as it always did.
    Plain,
    /// A stored document that still misses its marker, read as it stood at
    /// `updated_at_ms`. The days written here were judged against that snapshot: if
    /// the document has been written since, another recompute replaced it already, and
    /// its answer — complete where this one may not have been — is the better record.
    /// Then nothing is written.
    WhileUnmoved { updated_at_ms: Option<i64> },
}

/// The stored fields of a read document.
fn stored_doc(stored: Option<&StoredHistory>) -> Option<&Json> {
    stored.map(|stored| &stored.doc)
}

/// The stored series read, or `None` when there is nothing saved yet. The error is
/// boxed: this signature is new, and `clippy::result_large_err` gates a returned
/// `ApiError` by value.
async fn read_stored(
    firestore: &Firestore,
    uid: &str,
) -> std::result::Result<Option<StoredHistory>, Box<ApiError>> {
    Ok(firestore
        .doc(format!("{HISTORY}/{uid}"))
        .get()
        .await
        .map_err(Box::new)?
        .map(|document| {
            let doc = document.to_plain_json();
            let update_time = document.update_time.map(Json::String);
            StoredHistory {
                doc,
                updated_at_ms: coerce_date_millis(update_time.as_ref()),
            }
        }))
}

/// `readLedger(firestore, uid)` — newest first, best effort on the ordering.
async fn read_ledger(firestore: &Firestore, uid: &str) -> Vec<Json> {
    let ordered = FirestoreQuery::collection(LEDGER)
        .where_eq("uid", uid.to_string())
        .order_by("createdAt", Direction::Descending)
        .limit(LEDGER_PAGE);
    let documents = match firestore.run_query(&ordered).await {
        Ok(documents) => documents,
        // Node retried without the ordering when the index was missing.
        Err(_) => firestore
            .run_query(
                &FirestoreQuery::collection(LEDGER)
                    .where_eq("uid", uid.to_string())
                    .limit(LEDGER_PAGE),
            )
            .await
            .unwrap_or_default(),
    };
    documents
        .iter()
        .map(|document| document.to_plain_json())
        .collect()
}

/// `readBalance(firestore, uid)`.
async fn read_balance(firestore: &Firestore, uid: &str) -> f64 {
    firestore
        .doc(format!("{BALANCES}/{uid}"))
        .get()
        .await
        .ok()
        .flatten()
        .and_then(|document| document.get_i64("availablePkn"))
        .unwrap_or(0)
        .max(0) as f64
}

/// `GET /api/marketplace-portfolio-history`.
pub async fn marketplace_portfolio_history(
    State(state): State<DomainState>,
    method: axum::http::Method,
    headers: HeaderMap,
) -> Response {
    if method != axum::http::Method::GET {
        let mut response = method_not_allowed("GET");
        response.headers_mut().insert(
            axum::http::header::CACHE_CONTROL,
            axum::http::HeaderValue::from_static("no-store"),
        );
        return response;
    }
    match portfolio_history_inner(&state, &headers).await {
        Ok(response) => response,
        Err(error) => history_error(error),
    }
}

async fn portfolio_history_inner(state: &DomainState, headers: &HeaderMap) -> Result<Response> {
    let claims = require_claims(state, headers).await?;
    let uid = claims.uid.clone();
    let firestore = state.firestore()?;
    let now_ms = state.clock().now().timestamp_millis();

    let stored = read_stored(&firestore, &uid)
        .await
        .map_err(|error| *error)?;
    match history_plan(stored_doc(stored.as_ref()), now_ms) {
        Plan::ServeFresh => Ok(history_body(
            stored_days(stored_doc(stored.as_ref())),
            stored_labels(stored_doc(stored.as_ref())).as_ref(),
        )),
        Plan::ServeStaleAndRefresh => {
            let days = stored_days(stored_doc(stored.as_ref()));
            let labels = stored_labels(stored_doc(stored.as_ref()));
            spawn_history_refresh(state, &uid, stored);
            Ok(history_body(days, labels.as_ref()))
        }
        Plan::ComputeNow => {
            // There was no stored series to answer with, so a read model that
            // cannot report one leaves the empty series the Node `readCardBook`
            // catch produced.
            let (days, labels) = recompute_series(state, &uid, stored.as_ref())
                .await?
                .unwrap_or_default();
            Ok(history_body(days, Some(&labels)))
        }
    }
}

/// What a history request does with the series it just read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Plan {
    /// Answer with the stored days: recomputed less than `FRESH_MS` ago.
    ServeFresh,
    /// Answer with the stored days at once and recompute behind the response.
    ServeStaleAndRefresh,
    /// Nothing to answer with: recompute and wait for it.
    ComputeNow,
}

/// Past days are frozen and sold prices arrive once a day, so a stored series
/// on the current basis is good enough to show immediately even when the last
/// recompute is hours old. Waiting for one made every visit pay for it.
///
/// The other games of a stored document need no exception here: the backfill runs at the
/// first recompute this plan asks for, whatever made one due, and a seller holding no
/// other game is marked by the very first of them. A forced refresh would instead run one
/// on every visit of a collection whose game database keeps failing, which is the one
/// case in which it can never finish.
fn history_plan(stored: Option<&Json>, now_ms: i64) -> Plan {
    if stored_is_fresh(stored, now_ms) {
        return Plan::ServeFresh;
    }
    if stored_is_current(stored) && !stored_days(stored).is_empty() {
        return Plan::ServeStaleAndRefresh;
    }
    Plan::ComputeNow
}

/// The days of a stored series, in the shape the client reads.
fn stored_days(stored: Option<&Json>) -> Vec<Json> {
    clean_days(stored.and_then(|doc| doc.get("days")))
}

/// The set names a stored series was cut under, or nothing when the document
/// carries no map of them.
fn stored_labels(stored: Option<&Json>) -> Option<Json> {
    stored
        .and_then(|doc| doc.get("segmentLabels"))
        .filter(|labels| labels.is_object())
        .cloned()
}

/// The response body: the series, and the ordered list of the segments its days
/// actually carry. A series without segments keeps the old body exactly.
fn history_body(days: Vec<Json>, labels: Option<&Json>) -> Response {
    let defs = segment_defs(&days, labels);
    let body = if defs.is_empty() {
        json!({ "ok": true, "days": days })
    } else {
        json!({ "ok": true, "days": days, "segmentDefs": defs })
    };
    ok_no_store(body)
}

/// How one recompute ended, as far as a caller that never writes is concerned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HistoryOutcome {
    /// Every game answered for, and the days this document was owed them were raised.
    Raised,
    /// Every game answered for, and no day was owed them, so no day was raised.
    Nothing,
    /// A game did not answer: no day was raised and the stored days are kept as stored.
    HeldBack,
    /// The document with the raise would be one Firestore refuses, so the raise was given
    /// up on size and the stored days are kept as stored.
    TooLarge,
}

/// What a recompute computes, and the plan its write follows.
#[derive(Debug)]
pub struct HistoryCompute {
    /// The days and the labels the history route answers with.
    pub days: Vec<Json>,
    pub labels: Json,
    /// The document a write of this recompute would store: marker, revision, record and all.
    pub document: Json,
    /// How the recompute ended, which is what decides whether it raised anything at all.
    pub outcome: HistoryOutcome,
    /// The bytes measured for the raise, and `None` where nothing was raised: the size of the
    /// document the raise would have been written into. Where the raise was given up on that
    /// size, `document` is the smaller stored one, so this is the size that mattered.
    pub raised_bytes: Option<usize>,
    /// The plan this compute followed, so that the route can take its write guard off it
    /// (see [`Backfill::guarded`]). The guard itself and the write stay inside this module.
    pub backfill: Backfill,
}

/// (b) What a recompute computes from a card book it was handed: the frozen days, the
/// raise, the days, the labels, the marker, the revision, the stored values kept back and
/// the size of the document the write would store.
///
/// The wallet line is an argument and not a read: the ledger and the balance decide nothing
/// but it, so a caller that has no wallet — the job that counts a backfill — hands it an
/// empty one and reads neither. `stored` is the document as it stands, or `None` where
/// there is nothing stored yet.
///
/// Nothing this logs names a seller: the one line it may log is the size gate below, which
/// reports the size of the limit and no document.
///
/// `now_ms` is an argument and not a clock read, because one recompute is one instant: a
/// caller that walks a collection reads the clock once at the top of the walk and hands the
/// same reading to every document, so no two documents of one walk are cut on two dates.
pub fn compute_history_series(
    state: &DomainState,
    uid: &str,
    stored: Option<&Json>,
    card: HistoryCardBook,
    wallet: &[Json],
    now_ms: i64,
) -> HistoryCompute {
    let today_key = utc_day_key_ms(now_ms);
    let HistoryCardBook((holdings, book, held_segments, own_labels, games)) = card;
    // Complete-or-nothing: the stored days are judged only from a read that every game
    // answered for. A game whose database merely failed to answer leaves each of those
    // days possibly still missing it, and a day cannot be raised "partly", so this
    // computes and writes exactly what a read without the backfill would have: no day
    // raised, and no marker (see [`games_coverage_marker`]). A game database with no
    // catalog to read is held back the same way, whatever its pricing verdict says.
    let every_game_priced = games.marks_games_covered();
    // Two recomputes of one unmarked document must not disagree about what its days
    // were priced from: the one that cannot finish the backfill writes the days and the
    // revision it read, rather than a degraded verdict dressed as a complete one.
    //
    // The switch belongs to none of the individual rules, so it is read once here and
    // every consequence of it — raise, keep, mark, guard — comes off one plan. Off is the
    // write that existed before the backfill did, down to replacing the document outright.
    let mut backfill = backfill_plan(state.games_backfill_enabled(uid), stored, every_game_priced);
    let mut frozen = frozen_card_days(stored, &today_key);
    let mut raised = None;
    if backfill.raise() {
        // The days this document points at itself are the ones that price nothing for
        // some game; they are raised game by game here, and the write below marks the
        // document only when this read justified it. What it changed is recorded in the
        // same breath, so that the days can be put back (see [`games_backfill_field`]).
        raised = games_backfill_field(
            &mut frozen,
            stored,
            &other_game_holdings(&held_segments, POKEMON),
            &book,
            &utc_iso(now_ms),
        );
    }
    let frozen_segments = frozen_segment_days(stored, &today_key);
    let built = build_daily_series_with_segments(
        wallet,
        &holdings,
        &book,
        &frozen,
        &held_segments,
        &frozen_segments,
        &today_key,
    );
    // A recompute that owes the backfill and cannot complete it leaves the stored
    // document's evidence alone, so it trims nothing either: what it must not lose is
    // exactly what the size budget throws away. A document that then cannot be stored
    // answers this request from the days it computed and stays as due as it was.
    let mut days = if backfill.keep() {
        keep_stored_days(&built, stored, &today_key)
    } else {
        fit_segments_budget(&built, SEGMENT_BUDGET_BYTES)
    };

    // The set names a key was drawn with stay stored: a day frozen two weeks
    // ago still describes its line with the set it held then.
    let labels = merge_segment_labels(stored.and_then(|doc| doc.get("segmentLabels")), &own_labels);

    // A raise is the one part of this write that only ever adds to the document, so it is
    // the part measured against what Firestore takes: past that, nothing at all is raised
    // for this seller — no day, no marker, no `gamesBackfill` — and the days go back as
    // they were stored, which is the write a recompute that could not finish already makes.
    let measured = raised.as_ref().map(|field| {
        let document = history_document(
            &days,
            &labels,
            now_ms,
            backfill.mark(stored),
            stored_segments_revision(stored, backfill.keep()),
            Some(field),
        );
        firestore_document_bytes(&document)
    });
    let mut outcome = if backfill.repair && !backfill.priced {
        HistoryOutcome::HeldBack
    } else if backfill.raise() {
        HistoryOutcome::Raised
    } else {
        HistoryOutcome::Nothing
    };
    if measured.is_some_and(|bytes| backfill.raises_too_much(bytes, GAMES_BACKFILL_MAX_BYTES)) {
        // Its own outcome, and a line of its own: the write is the one a recompute that
        // cannot finish makes, but this one gave its raise up on size rather than on a game
        // that did not answer. The seller is never named, because the size of their collection
        // is the only fact worth having here.
        tracing::warn!(
            max_bytes = GAMES_BACKFILL_MAX_BYTES,
            "portfolio history is too large for its other games to be backfilled; its \
             stored days stay as they were"
        );
        backfill = backfill.given_up();
        raised = None;
        days = keep_stored_days(&built, stored, &today_key);
        outcome = HistoryOutcome::TooLarge;
    }

    let document = history_document(
        &days,
        &labels,
        now_ms,
        backfill.mark(stored),
        stored_segments_revision(stored, backfill.keep()),
        backfill.games_backfill(raised.as_ref(), stored).as_ref(),
    );
    HistoryCompute {
        days,
        labels,
        document,
        outcome,
        raised_bytes: measured,
        backfill,
    }
}

/// The recompute and its stored write: card book, ledger, balance, series.
/// `None` when the market read model is unavailable, which writes nothing so
/// the stored series survives.
///
/// (a) and (b) are called from here and not repeated: [`read_history_card_book`] reads the
/// card book, [`compute_history_series`] computes the series from it and from the wallet
/// line read below, and (c) writes what was computed under the guard its plan asked for.
/// The job that counts a backfill calls only (a) and (b), with a wallet line of its own.
/// The clock is read once here, at the top, and handed to (b): one recompute is one instant,
/// so the wallet line and the days are never cut on two dates.
#[allow(clippy::result_large_err)]
async fn recompute_series(
    state: &DomainState,
    uid: &str,
    stored: Option<&StoredHistory>,
) -> Result<Option<(Vec<Json>, Json)>> {
    let now_ms = state.clock().now().timestamp_millis();
    let firestore = state.firestore()?;
    let stored_doc = stored.map(|stored| &stored.doc);

    let card_book = match state.marketplace_db() {
        Ok(db) => read_history_card_book(state, &db, uid).await,
        Err(error) => {
            tracing::debug!(%error, "portfolio read model is not configured");
            None
        }
    };
    // With no card book nothing is computed, and so neither ledger is read: a day cannot
    // be judged from a book that never arrived.
    let Some(card) = card_book else {
        return Ok(None);
    };
    let movements = read_ledger(&firestore, uid).await;
    let balance = read_balance(&firestore, uid).await;
    let wallet = wallet_series(&movements, balance, &utc_day_key_ms(now_ms));

    let computed = compute_history_series(state, uid, stored_doc, card, &wallet, now_ms);
    let guard = if computed.backfill.guarded() {
        stored
            .map(StoredHistory::write_guard)
            .unwrap_or(WriteGuard::Plain)
    } else {
        WriteGuard::Plain
    };
    let data = DocData::from_json(&computed.document);

    let written = match guard {
        WriteGuard::Plain => firestore
            .doc(format!("{HISTORY}/{uid}"))
            .set(data, false)
            .await
            .map_err(Box::new),
        WriteGuard::WhileUnmoved { updated_at_ms } => {
            write_history_if_unmoved(&firestore, uid, data, updated_at_ms).await
        }
    };
    if let Err(error) = written {
        // A series that cannot be written is still the series this collection
        // holds right now. Answering with it costs a recompute per visit; a 500
        // would leave the seller without a graph, on every visit, forever.
        tracing::warn!(%error, "portfolio history was computed but not stored");
    }

    Ok(Some((computed.days, computed.labels)))
}

/// The document a computed series is stored as.
///
/// `mark` is the whole story of the other games: only a recompute that can stand
/// behind it writes [`GAMES_COVERAGE`] (see
/// [`games_coverage_marker`](crate::domain::portfolio_history::games_coverage_marker)), and
/// an unmarked document whose games did not all answer stays as due as it was.
///
/// `segments_revision` is the revision the days beside it were cut under, which is
/// [`SEGMENTS_REVISION`] except while a recompute leaves the stored days as they were and
/// carries on the revision they were written under (see [`stored_segments_revision`]).
/// `None` stores no such field, which is what a document carrying none keeps doing.
///
/// `games_backfill` is the days this write raised, or the ones the document already
/// carried. `Backfill::games_backfill` answers which of the three a given recompute stores,
/// and no field at all is what a series that never raised a day looks like.
fn history_document(
    days: &[Json],
    labels: &Json,
    now_ms: i64,
    mark: bool,
    segments_revision: Option<i64>,
    games_backfill: Option<&Json>,
) -> Json {
    let mut doc = json!({
        "days": days,
        "segmentLabels": labels,
        "priceBasis": PRICE_BASIS,
        "seriesRevision": SERIES_REVISION,
        "segmentsRevision": SEGMENTS_REVISION,
        "updatedAt": utc_iso(now_ms),
    });
    match segments_revision {
        Some(revision) => doc["segmentsRevision"] = json!(revision),
        None => {
            if let Some(object) = doc.as_object_mut() {
                object.remove("segmentsRevision");
            }
        }
    }
    if mark {
        doc["gamesCoverage"] = json!(GAMES_COVERAGE);
    }
    if let Some(field) = games_backfill {
        doc[GAMES_BACKFILL_FIELD] = field.clone();
    }
    doc
}

/// The history write of a document that was read without a coverage marker: it
/// commits only while the stored document is still the one those days were judged
/// from.
///
/// A whole-document write is otherwise last-writer-wins, and the writers here are not
/// equal: a recompute whose game read failed stores the unraised days and no marker,
/// while one that completed stores the raised days with it. If the degraded one
/// commits after the complete one, the document would go back to missing games it was
/// already given — and, on a document the seller has since revisited, with a fresher
/// `updatedAt` that keeps anyone from looking again. So the update time read with the
/// document is re-read inside a transaction and the write dropped when it moved. The
/// computed days still answer the request: they are this collection's series, only
/// not the better record of its past.
async fn write_history_if_unmoved(
    firestore: &Firestore,
    uid: &str,
    data: DocData,
    updated_at_ms: Option<i64>,
) -> std::result::Result<(), Box<ApiError>> {
    let reference = firestore.doc(format!("{HISTORY}/{uid}"));
    let outcome = firestore
        .run_transaction(move |transaction| {
            let data = data.clone();
            let reference = reference.clone();
            Box::pin(async move {
                let seen = transaction.get_doc(&reference).await?;
                let seen_at = seen
                    .and_then(|document| document.update_time.map(Json::String))
                    .as_ref()
                    .and_then(|value| coerce_date_millis(Some(value)));
                if seen_at != updated_at_ms {
                    return Ok(false);
                }
                transaction.set(&reference, data, false)?;
                Ok(true)
            })
        })
        .await
        .map_err(Box::new)?;
    if !outcome {
        tracing::info!(
            uid,
            "portfolio history write dropped: the stored document moved since it was read"
        );
    }
    Ok(())
}

/// Uids with a history refresh running in this process.
fn refresh_claims() -> &'static Mutex<HashSet<String>> {
    static CLAIMS: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    CLAIMS.get_or_init(Default::default)
}

/// One uid held in the in-flight set while its refresh runs. Releasing happens
/// in `Drop`, so an error return and a panic both free the uid.
pub(super) struct RefreshClaim<'a>(&'a Mutex<HashSet<String>>, String);

impl Drop for RefreshClaim<'_> {
    fn drop(&mut self) {
        lock_claims(self.0).remove(&self.1);
    }
}

/// The in-flight set. A holder that panics already released its uid in `Drop`,
/// so a poisoned lock is no reason to stop refreshing: take it anyway.
fn lock_claims(claims: &Mutex<HashSet<String>>) -> MutexGuard<'_, HashSet<String>> {
    claims
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// The uid, when no refresh for it is already running.
pub(super) fn claim_uid<'a>(
    claims: &'a Mutex<HashSet<String>>,
    uid: &str,
) -> Option<RefreshClaim<'a>> {
    if !lock_claims(claims).insert(uid.to_string()) {
        return None;
    }
    Some(RefreshClaim(claims, uid.to_string()))
}

/// Recompute behind the response, at most once per uid at a time. A request
/// that finds the uid already refreshing just serves its stored series.
fn spawn_history_refresh(state: &DomainState, uid: &str, stored: Option<StoredHistory>) {
    let Some(claim) = claim_uid(refresh_claims(), uid) else {
        return;
    };
    let state = state.clone();
    let uid = uid.to_string();
    tokio::spawn(async move {
        let outcome = recompute_series(&state, &uid, stored.as_ref()).await;
        drop(claim);
        if let Err(error) = outcome {
            tracing::warn!(%error, "portfolio history background refresh failed");
        }
    });
}

fn utc_iso(millis: i64) -> String {
    chrono::DateTime::from_timestamp_millis(millis)
        .map(|value| value.to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
        .unwrap_or_default()
}

/// Every history response carries `Cache-Control: no-store`, including errors,
/// because the Node handler set it before doing any work.
fn ok_no_store(body: Json) -> Response {
    let mut response = json_with_cors(StatusCode::OK, body);
    response.headers_mut().insert(
        axum::http::header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("no-store"),
    );
    response
}

fn history_error(error: ApiError) -> Response {
    let status = error.status();
    if status.is_server_error() {
        tracing::error!(%error, "marketplace-portfolio-history failed");
    }
    let status = if status.is_client_error() || status.is_server_error() {
        status
    } else {
        StatusCode::INTERNAL_SERVER_ERROR
    };
    let mut body = Map::new();
    body.insert(
        "error".into(),
        json!(if error.message().is_empty() {
            "Portfolio history failed."
        } else {
            error.message()
        }),
    );
    if let Some(code) = error.code() {
        body.insert("code".into(), json!(code));
    }
    let mut response = json_with_cors(status, Json::Object(body));
    response.headers_mut().insert(
        axum::http::header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("no-store"),
    );
    response
}

/// `Allow: GET`.
pub async fn portfolio_history_other() -> Response {
    let mut response = method_not_allowed("GET");
    response.headers_mut().insert(
        axum::http::header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("no-store"),
    );
    response
}

// ---------------------------------------------------------------------------
// marketplace-portfolio-movers
// ---------------------------------------------------------------------------

/// The chart opens on a month, so the movers window does too.
const MOVER_DEFAULT_DAYS: i64 = 30;
const MOVER_DEFAULT_LIMIT: usize = 6;
const MOVER_MAX_LIMIT: usize = 12;

/// `?days=30|90|180|max` — the window is counted back from today; `max` (or no
/// parameter) prices the whole stored history. The chart's own 1M/3M/6M day
/// counts are accepted, so a tile always moves over the window it sits under.
fn movers_window(raw: Option<&str>, today_key: &str) -> (Json, String) {
    let text = raw.unwrap_or("").trim();
    if text.eq_ignore_ascii_case("max") {
        return (json!("max"), String::new());
    }
    let days = text
        .parse::<i64>()
        .ok()
        .filter(|value| *value > 0)
        .unwrap_or(MOVER_DEFAULT_DAYS)
        .clamp(1, HISTORY_DAYS);
    (json!(days), add_utc_days(today_key, -days))
}

/// `?limit=6`, bounded so one request cannot ask for the whole collection.
fn movers_limit(raw: Option<&str>) -> usize {
    raw.and_then(|value| value.trim().parse::<usize>().ok())
        .filter(|value| *value > 0)
        .unwrap_or(MOVER_DEFAULT_LIMIT)
        .min(MOVER_MAX_LIMIT)
}

/// Blueprint id → the catalog fields a tile needs. A failed join is logged and
/// answers with nothing, so the movers still carry their own numbers.
async fn read_mover_cards(
    db: &MarketplaceDb,
    ids: &[i64],
) -> std::collections::HashMap<String, Json> {
    let rows = match db
        .query_json(CARDS_BY_BLUEPRINT_SQL, &[SqlParam::IntArray(ids.to_vec())])
        .await
    {
        Ok(rows) => rows,
        Err(error) => {
            tracing::error!(%error, "portfolio mover cards failed");
            return Default::default();
        }
    };
    rows.iter()
        .filter_map(|row| {
            let blueprint_id = row_text(row, "blueprint_id");
            if blueprint_id.is_empty() {
                return None;
            }
            let images = react_image_urls(row);
            Some((
                blueprint_id,
                json!({
                    "cardId": row_text(row, "card_id"),
                    "name": row_text(row, "name"),
                    "setName": row_text(row, "expansion_name"),
                    "collectorNumber": row_text(row, "expansion_number"),
                    "imageUrl": images.get("imageUrl").and_then(Json::as_str).unwrap_or(""),
                }),
            ))
        })
        .collect()
}

/// A mover plus the card it is a picture of. A printing the catalog lost still
/// keeps its own numbers; the tile then shows no art rather than a wrong one.
fn mover_item(mover: &Mover, cards: &std::collections::HashMap<String, Json>) -> Json {
    let mut row = mover.to_json();
    if let Some(card) = cards.get(&mover.blueprint_id).and_then(Json::as_object) {
        if let Some(object) = row.as_object_mut() {
            for (key, value) in card {
                object.insert(key.clone(), value.clone());
            }
        }
    }
    if let Some(object) = row.as_object_mut() {
        for key in ["cardId", "name", "setName", "collectorNumber", "imageUrl"] {
            object
                .entry(key.to_string())
                .or_insert_with(|| Json::String(String::new()));
        }
    }
    row
}

/// `GET /api/marketplace-portfolio-movers`.
pub async fn marketplace_portfolio_movers(
    State(state): State<DomainState>,
    method: axum::http::Method,
    headers: HeaderMap,
    Query(query): Query<std::collections::HashMap<String, String>>,
) -> Response {
    if method != axum::http::Method::GET {
        return portfolio_history_other().await;
    }
    portfolio_movers_inner(&state, &headers, &query).await
}

async fn portfolio_movers_inner(
    state: &DomainState,
    headers: &HeaderMap,
    query: &std::collections::HashMap<String, String>,
) -> Response {
    let claims = match require_claims(state, headers).await {
        Ok(claims) => claims,
        Err(error) => return history_error(error),
    };
    let today_key = utc_day_key_ms(state.clock().now().timestamp_millis());
    let (days, from_day) = movers_window(query.get("days").map(String::as_str), &today_key);
    let limit = movers_limit(query.get("limit").map(String::as_str));
    // The same read model the history series uses; without it there is no
    // sold book to rank, which is an empty dashboard and not a failure.
    let no_movers = || {
        ok_no_store(json!({
            "ok": true, "days": days, "gainers": [], "losers": [],
        }))
    };
    let db = match state.marketplace_db() {
        Ok(db) => db,
        Err(error) => {
            tracing::debug!(%error, "portfolio movers read model is not configured");
            return no_movers();
        }
    };
    // The movers rank Pokémon printings, which no segment grouping changes. They
    // are a Pokémon leaderboard: another game's database is never asked here, so
    // a slow or broken Riftbound server cannot hold up this endpoint.
    let Some((holdings, book, _, _, _)) =
        read_card_book(state, &db, &claims.uid, GameScope::PokemonOnly).await
    else {
        return no_movers();
    };
    let movers = top_movers(&holdings, &book, &from_day, &today_key, limit);

    let ids: BTreeSet<i64> = movers
        .gainers
        .iter()
        .chain(movers.losers.iter())
        .filter_map(|mover| mover.blueprint_id.parse::<i64>().ok())
        .collect();
    let ids: Vec<i64> = ids.into_iter().collect();
    // The move is the substance; the picture is one join away.
    let cards = if ids.is_empty() {
        Default::default()
    } else {
        read_mover_cards(&db, &ids).await
    };

    ok_no_store(json!({
        "ok": true,
        "days": days,
        "gainers": movers.gainers.iter().map(|mover| mover_item(mover, &cards)).collect::<Vec<_>>(),
        "losers": movers.losers.iter().map(|mover| mover_item(mover, &cards)).collect::<Vec<_>>(),
    }))
}

// ---------------------------------------------------------------------------
// marketplace-portfolio (React Portfolio / Explore BFF)
// ---------------------------------------------------------------------------

const PORTFOLIO_SHORT_CACHE: &str = "public, max-age=15, s-maxage=30";
const PORTFOLIO_CACHE: &str = "public, max-age=15, s-maxage=30, stale-while-revalidate=60";

/// Per-game catalog pools. The Pokemon catalog is the configured default; every
/// other game resolves its own URL (the state's environment when it was given one,
/// else the process environment: explicit env, else derived from the base URL's
/// host) and uses the process-wide satellite pool (`pokoin_db` budget).
fn game_db(state: &DomainState, game: &str) -> Result<MarketplaceDb> {
    use crate::domain::marketplace_game::is_pokemon_game;
    if is_pokemon_game(game) {
        return state.marketplace_db();
    }
    let url = state.game_database_url(game);
    if url.is_empty() {
        return Err(ApiError::internal(
            "Marketplace database is not configured.",
        ));
    }
    let pool = pokoin_db::satellite_pool(&url).map_err(|error| {
        ApiError::internal(format!("Marketplace database pool failed: {error}"))
    })?;
    Ok(MarketplaceDb::from_pool(pool))
}

/// `relationExists(qualified)`.
async fn relation_exists(db: &MarketplaceDb, qualified: &str) -> Result<bool> {
    let rows = db
        .query_json(
            "select to_regclass($1)::text as rel",
            &[SqlParam::Text(qualified.to_string())],
        )
        .await?;
    Ok(rows
        .first()
        .map(|row| !row_text(row, "rel").is_empty())
        .unwrap_or(false))
}

/// `queryById({cardId, hasListings, hasCheap})`.
async fn query_by_id(
    db: &MarketplaceDb,
    card_id: i64,
    has_listings: bool,
    has_cheap: bool,
) -> Result<Vec<Json>> {
    let parts = catalog_select_sql(has_listings, has_cheap);
    let sql = format!(
        "select {} from public.marketplace_search_candidates c {}{}{} \
         where c.card_id = $1::bigint or c.ct_id = $1::bigint \
         order by case when c.card_id = $1::bigint then 0 else 1 end, c.card_id limit 1",
        parts.select,
        parts.listing_join,
        parts.cheap_join,
        urls_join_sql(),
    );
    db.query_json(&sql, &[SqlParam::Int(card_id)])
        .await
        .map_err(ApiError::from)
}

/// `queryPokemonPriced({limit, hasListings})`.
async fn query_pokemon_priced(
    db: &MarketplaceDb,
    limit: i64,
    has_listings: bool,
) -> Result<Vec<Json>> {
    let listing_join = if has_listings { listing_join_sql() } else { "" };
    let listing_floor = if has_listings {
        "listings.floor_pkn"
    } else {
        "null::float8"
    };
    let listing_total = if has_listings {
        "listings.total_pkn"
    } else {
        "null::float8"
    };
    let listing_qty = if has_listings {
        "listings.qty"
    } else {
        "null::int"
    };
    let listing_count = if has_listings {
        "coalesce(listings.listing_count, 0)"
    } else {
        "0"
    };
    let sealed = if has_listings {
        "coalesce(listings.sealed, c.item_kind = 'product')"
    } else {
        "c.item_kind = 'product'"
    };
    let card_name = if has_listings {
        "listings.card_name"
    } else {
        "null::text"
    };
    let collector = if has_listings {
        "listings.collector_number"
    } else {
        "null::text"
    };
    let condition = if has_listings {
        "listings.condition"
    } else {
        "null"
    };
    let language = if has_listings {
        "listings.language"
    } else {
        "null"
    };
    let sql = format!(
        "select card_id, ct_id, floor_pkn, \
                coalesce(listing_total, floor_pkn * qty)::float8 as total_pkn, \
                qty, listing_count, sealed, card_name, catalog_name, set_name, \
                expansion_name, card_number, collector_number, condition, language, \
                cdn_image_url, image_url, canonical_path \
           from ( \
             select distinct on (c.card_id) \
               c.card_id::text as card_id, c.ct_id, \
               coalesce({listing_floor}, cheap.cheapest_price_pkn, 0)::float8 as floor_pkn, \
               {listing_total} as listing_total, \
               coalesce({listing_qty}, cheap.eligible_quantity, 1)::int as qty, \
               ({listing_count})::int as listing_count, \
               ({sealed}) as sealed, \
               {card_name} as card_name, c.name as catalog_name, c.set_name, \
               c.expansion_name, c.card_number, \
               {collector} as collector_number, {condition} as condition, \
               {language} as language, c.cdn_image_url, c.image_url, urls.canonical_path \
             from public.cheapest_homepage_cache_blueprint cheap \
             join public.marketplace_search_candidates c \
               on c.card_id = cheap.pokoin_card_id::bigint \
             {listing_join} {urls} \
             where cheap.cheapest_price_pkn is not null \
               and cheap.cheapest_price_pkn > 0 \
               and coalesce(cheap.eligible_listing_count, 0) > 0 \
               and cheap.provider in ('pokoin_native', 'cardtrader') \
               and coalesce(c.cdn_image_url, c.image_url) is not null \
             order by c.card_id, \
               case when cheap.provider = 'pokoin_native' then 0 else 1 end, \
               cheap.cheapest_price_pkn asc \
           ) ranked \
          order by floor_pkn desc, qty desc, card_id limit $1",
        urls = urls_join_sql(),
    );
    db.query_json(&sql, &[SqlParam::Int(limit)])
        .await
        .map_err(ApiError::from)
}

/// `queryCatalogList({limit, hasListings, pokemon})`.
async fn query_catalog_list(
    db: &MarketplaceDb,
    limit: i64,
    has_listings: bool,
    pokemon: bool,
) -> Result<Vec<Json>> {
    let parts = catalog_select_sql(has_listings, false);
    let from_sql = if pokemon {
        "(select * from public.marketplace_search_candidates \
           where item_kind = 'single' and product_type = 'card' \
             and coalesce(cdn_image_url, image_url) is not null \
           order by search_weight desc, card_id desc limit $1) c"
            .to_string()
    } else {
        "public.marketplace_search_candidates c".to_string()
    };
    let sql = format!(
        "select {} from {} {} {} \
         where coalesce(c.cdn_image_url, c.image_url) is not null \
         order by floor_pkn desc, qty desc, c.card_id limit $1",
        parts.select,
        from_sql,
        parts.listing_join,
        urls_join_sql(),
    );
    db.query_json(&sql, &[SqlParam::Int(limit)])
        .await
        .map_err(ApiError::from)
}

/// `defaultLoadPortfolio({limit, cardId})`.
async fn load_portfolio(
    db: &MarketplaceDb,
    limit: i64,
    card_id: &str,
    game: &str,
) -> Result<Vec<Json>> {
    use crate::domain::marketplace_game::is_pokemon_game;
    let pokemon = is_pokemon_game(game);
    let mut has_listings = false;
    let mut has_cheap = false;
    match (
        relation_exists(db, "public.marketplace_user_listings").await,
        relation_exists(db, "public.cheapest_homepage_cache_blueprint").await,
    ) {
        (Ok(listings), Ok(cheap)) => {
            has_listings = listings;
            has_cheap = cheap;
        }
        (listings, cheap) => {
            // A missing relation is an empty catalog; anything else propagates.
            for error in [listings.err(), cheap.err()].into_iter().flatten() {
                if !is_undefined_table(&error) {
                    return Err(error);
                }
            }
        }
    }
    let id = if card_id.is_empty() {
        None
    } else {
        card_id.parse::<i64>().ok()
    };
    let first = match id {
        Some(id) => query_by_id(db, id, has_listings, has_cheap).await,
        None if pokemon && has_cheap => query_pokemon_priced(db, limit, has_listings).await,
        None => query_catalog_list(db, limit, has_listings, pokemon).await,
    };
    match first {
        Ok(rows) => Ok(rows),
        Err(error) if is_undefined_table(&error) => {
            // A gate table is missing entirely: fall back to a pure catalog read.
            let id = if card_id.is_empty() {
                None
            } else {
                card_id.parse::<i64>().ok()
            };
            match id {
                Some(id) => query_by_id(db, id, false, false).await,
                None => query_catalog_list(db, limit, false, false).await,
            }
        }
        Err(error) => Err(error),
    }
}

fn header_pairs(headers: &HeaderMap) -> Vec<(String, String)> {
    headers
        .iter()
        .filter_map(|(name, value)| {
            value
                .to_str()
                .ok()
                .map(|value| (name.as_str().to_string(), value.to_string()))
        })
        .collect()
}

/// The portfolio CORS set: `GET, OPTIONS` plus a day-long preflight cache.
fn portfolio_cors(mut response: Response) -> Response {
    response.headers_mut().insert(
        axum::http::header::ACCESS_CONTROL_ALLOW_METHODS,
        axum::http::HeaderValue::from_static("GET, OPTIONS"),
    );
    response.headers_mut().insert(
        axum::http::header::ACCESS_CONTROL_ALLOW_HEADERS,
        axum::http::HeaderValue::from_static("Content-Type, Authorization"),
    );
    response.headers_mut().insert(
        axum::http::header::ACCESS_CONTROL_MAX_AGE,
        axum::http::HeaderValue::from_static("86400"),
    );
    response
}

fn portfolio_ok(body: Json, cache: &'static str) -> Response {
    let mut response = portfolio_cors(json_with_cors(StatusCode::OK, body));
    response.headers_mut().insert(
        axum::http::header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static(cache),
    );
    response
}

/// `GET,OPTIONS /api/marketplace-portfolio`.
pub async fn marketplace_portfolio(
    State(state): State<DomainState>,
    method: axum::http::Method,
    headers: HeaderMap,
    Query(query): Query<std::collections::HashMap<String, String>>,
) -> Response {
    use crate::domain::marketplace_game::{is_pokemon_game, parse_game_from_request};
    use crate::domain::portfolio_catalog::{
        empty_payload, game_label, limit_for_game, parse_public_card_id, payload_from_rows,
    };

    if method == axum::http::Method::OPTIONS {
        let mut response = StatusCode::NO_CONTENT.into_response();
        apply_cors(response.headers_mut());
        return portfolio_cors(response);
    }
    if method != axum::http::Method::GET {
        let mut response = portfolio_cors(json_with_cors(
            StatusCode::METHOD_NOT_ALLOWED,
            json!({ "error": "Method not allowed." }),
        ));
        response.headers_mut().insert(
            axum::http::header::ALLOW,
            axum::http::HeaderValue::from_static("GET, OPTIONS"),
        );
        return response;
    }

    let pairs = header_pairs(&headers);
    let game = parse_game_from_request(
        &pairs,
        query.get("game").map(String::as_str),
        query.get("marketplaceGame").map(String::as_str),
    );
    let _ = is_pokemon_game(&game);
    let _ = game_label(&game);
    let id_json = query.get("id").map(|value| json!(value));
    let card_id_json = query.get("cardId").map(|value| json!(value));
    let card_id = {
        let from_id = parse_public_card_id(id_json.as_ref());
        if from_id.is_empty() {
            parse_public_card_id(card_id_json.as_ref())
        } else {
            from_id
        }
    };
    let limit_json = query.get("limit").map(|value| json!(value));
    let limit = limit_for_game(limit_json.as_ref(), &game);
    let generated = utc_iso(state.clock().now().timestamp_millis());

    let db = match game_db(&state, &game) {
        Ok(db) => db,
        Err(error) => return portfolio_failure(&state, error, &game, &generated),
    };
    match load_portfolio(&db, limit, &card_id, &game).await {
        Ok(rows) => {
            let payload = payload_from_rows(&rows, &game, &generated);
            let empty = payload
                .get("items")
                .and_then(Json::as_array)
                .map(Vec::is_empty)
                .unwrap_or(true);
            if empty && !card_id.is_empty() {
                let mut body = empty_payload(&game, &generated);
                body["id"] = json!(card_id);
                return portfolio_ok(body, PORTFOLIO_SHORT_CACHE);
            }
            portfolio_ok(payload, PORTFOLIO_CACHE)
        }
        Err(error) => portfolio_failure(&state, error, &game, &generated),
    }
}

/// A missing relation is an empty catalog, not a 500.
fn portfolio_failure(
    state: &DomainState,
    error: ApiError,
    game: &str,
    generated: &str,
) -> Response {
    use crate::domain::portfolio_catalog::{empty_payload, is_undefined_table};
    if is_undefined_table(&error) {
        return portfolio_ok(empty_payload(game, generated), PORTFOLIO_SHORT_CACHE);
    }
    let status = error.status();
    if status.is_server_error() {
        tracing::error!(%error, "marketplace-portfolio failed");
    }
    let _ = state;
    let status = if status.is_client_error() || status.is_server_error() {
        status
    } else {
        StatusCode::INTERNAL_SERVER_ERROR
    };
    portfolio_cors(json_with_cors(
        status,
        json!({
            "error": if error.message().is_empty() { "Marketplace portfolio failed." } else { error.message() }
        }),
    ))
}

/// `Allow: GET, OPTIONS`.
pub async fn portfolio_other() -> Response {
    let mut response = portfolio_cors(json_with_cors(
        StatusCode::METHOD_NOT_ALLOWED,
        json!({ "error": "Method not allowed." }),
    ));
    response.headers_mut().insert(
        axum::http::header::ALLOW,
        axum::http::HeaderValue::from_static("GET, OPTIONS"),
    );
    response
}

/// A game source that reports what became of each of its reads: polled, answered, or
/// dropped without answering.
///
/// A read that outlived the call it was started by is invisible in every return value
/// of [`price_other_games_from`] — it answers nobody, so it leaves nothing in a report,
/// a body or a row. The only way to test that a call takes its reads with it is to watch
/// the reads, which is what this does: each one marks itself down as polled, as answered
/// if it got that far, and as dropped when its future goes away for any other reason, and
/// counts how many of them are alive at any moment. A paused clock makes the *when* of
/// those events exact rather than a matter of machine speed.
#[cfg(test)]
pub(crate) struct WatchedGames {
    /// How long each read spends before it answers. A test parks its reads on a value no
    /// paused clock is advanced past, so that only a cancellation ever ends one.
    spent: std::time::Duration,
    /// How long a read of a game in [`WatchedGames::panicking`] spends before it dies,
    /// which is how a test puts a panic behind the reads it wants still in flight.
    panic_after: std::time::Duration,
    /// The games whose read panics rather than answers, so that a sibling's death is a
    /// thing a test can arrange at a moment of its choosing.
    panicking: BTreeSet<String>,
    /// Every event of every read of this source, in the order they happened.
    events: Arc<Mutex<Vec<String>>>,
    /// How many reads of this source are alive: polled, and not yet answered, failed or
    /// dropped. Another valuation asks this before it starts reading, which is how a test
    /// sees whether the reads of an earlier call had ended by then.
    live: Arc<std::sync::atomic::AtomicUsize>,
}

#[cfg(test)]
impl WatchedGames {
    /// Three card servers that never answer: no paused clock is advanced past a year.
    pub(crate) const NEVER: std::time::Duration =
        std::time::Duration::from_secs(365 * 24 * 60 * 60);

    /// A source whose every read spends `spent` answering one blueprint, and in which no
    /// game dies.
    pub(crate) fn new(spent: std::time::Duration, panicking: &[&str]) -> Arc<Self> {
        Self::dying_after(spent, std::time::Duration::ZERO, panicking)
    }

    /// The same, with the reads of `panicking` dying after `panic_after` rather than
    /// immediately — which is how a test puts a panic behind reads it wants still in
    /// flight, instead of in front of them.
    pub(crate) fn dying_after(
        spent: std::time::Duration,
        panic_after: std::time::Duration,
        panicking: &[&str],
    ) -> Arc<Self> {
        Arc::new(Self {
            spent,
            panic_after,
            panicking: panicking.iter().map(|game| (*game).to_string()).collect(),
            events: Arc::new(Mutex::new(Vec::new())),
            live: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        })
    }

    /// Every event of every read so far, in order.
    pub(crate) fn events(&self) -> Vec<String> {
        self.events.lock().unwrap().clone()
    }

    /// The events of one game's read, in order: `["riftbound polled"]` is a read that
    /// started and is still running, and one that ends in `dropped` without ever
    /// `answering` is a read that its call took with it.
    pub(crate) fn of(&self, game: &str) -> Vec<String> {
        let prefix = format!("{game} ");
        self.events()
            .into_iter()
            .filter(|event| event.starts_with(&prefix))
            .collect()
    }

    /// How many reads of this source are alive at the moment of the call.
    pub(crate) fn alive(&self) -> usize {
        self.live.load(std::sync::atomic::Ordering::SeqCst)
    }
}

/// One read of a [`WatchedGames`], counted alive from its first poll until it goes away.
#[cfg(test)]
struct ReadWatch {
    events: Arc<Mutex<Vec<String>>>,
    live: Arc<std::sync::atomic::AtomicUsize>,
    game: String,
}

#[cfg(test)]
impl Drop for ReadWatch {
    fn drop(&mut self) {
        self.live.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
        self.events
            .lock()
            .unwrap()
            .push(format!("{} dropped", self.game));
    }
}

#[cfg(test)]
impl GamePriceSource for WatchedGames {
    fn read<'a>(&'a self, game: String, card_ids: Vec<i64>) -> BoxFuture<'a, GameOutcome> {
        let events = self.events.clone();
        let live = self.live.clone();
        let spent = self.spent;
        let dies = self.panicking.contains(&game);
        let dies_after = self.panic_after;
        Box::pin(async move {
            live.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let _watch = ReadWatch {
                events: events.clone(),
                live,
                game: game.clone(),
            };
            events.lock().unwrap().push(format!("{game} polled"));
            tokio::time::sleep(if dies { dies_after } else { spent }).await;
            if dies {
                panic!("the {game} read died on the way out");
            }
            events.lock().unwrap().push(format!("{game} answered"));
            let catalog: Vec<Json> = card_ids
                .iter()
                .map(|id| {
                    json!({
                        "card_id": id.to_string(),
                        "blueprint_id": "1777",
                        "set_name": format!("{game} — first set"),
                        "product_type": "card",
                    })
                })
                .collect();
            let sold = catalog
                .iter()
                .map(|row| {
                    json!({
                        "game": game.clone(),
                        "blueprint_id": row_text(row, "blueprint_id"),
                        "day": "2026-10-07",
                        "median_cents": 900,
                    })
                })
                .collect();
            Ok(GamePrices { catalog, sold })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::portfolio_history::PricePoint;

    /// Thirteen games the platform's game table knows, so that one of them is
    /// always past [`OTHER_GAME_MAX`] however that cap is set.
    const THIRTEEN_GAMES: [&str; 13] = [
        "magic",
        "yugioh",
        "flesh_and_blood",
        "digimon",
        "dragon_ball_super",
        "vanguard",
        "one_piece",
        "lorcana",
        "star_wars",
        "union_arena",
        "riftbound",
        "gundam",
        "sorcery",
    ];

    /// A Pokémon card and one card of each of thirteen games: every row the same
    /// public card id, which the Pokémon catalog join answers with the same
    /// blueprint for all of them. Biggest holding first.
    fn one_card_per_game_across_thirteen() -> Vec<Json> {
        let mut rows = vec![json!({
            "card_id": "77", "blueprint_id": "999", "quantity": 4,
            "game": "pokemon", "set_code": "sv1",
        })];
        for (index, game) in THIRTEEN_GAMES.iter().enumerate() {
            rows.push(json!({
                "card_id": "77", "blueprint_id": "999",
                "quantity": 13 - index as i64, "game": game,
            }));
        }
        rows
    }

    #[test]
    fn a_game_past_the_cap_loses_what_the_pokemon_join_matched() {
        let (priced, cleared) = games_to_price(&one_card_per_game_across_thirteen());
        let asked: Vec<&str> = priced.iter().map(|(game, _)| game.as_str()).collect();
        let skipped: Vec<&str> = cleared.iter().map(String::as_str).collect();
        assert_eq!(asked, THIRTEEN_GAMES[..OTHER_GAME_MAX].to_vec());
        assert_eq!(skipped, THIRTEEN_GAMES[OTHER_GAME_MAX..].to_vec());

        let mut rows = one_card_per_game_across_thirteen();
        for game in cleared {
            apply_catalog_rows(&game, &mut rows, &[]);
        }
        // The Pokémon card of that id keeps the blueprint that prices it.
        assert_eq!(rows[0]["blueprint_id"], json!("999"));
        let groups = segment_holdings(&rows);
        assert_eq!(groups["game:pokemon"].iter().map(|h| h.qty).sum::<i64>(), 4);
        // A game nobody asked is still held, and is never priced by a card of
        // another game that happens to share its id.
        for game in &THIRTEEN_GAMES[OTHER_GAME_MAX..] {
            let holdings = &groups[&format!("game:{game}")];
            assert_eq!(holdings.len(), 1, "{game} lost its holding");
            assert!(
                holdings[0].key.starts_with("unpriced|"),
                "{game} is priced by {}",
                holdings[0].key
            );
        }
    }

    #[test]
    fn a_game_that_was_never_asked_is_a_clear_not_a_failure() {
        // Past the cap the game is not priceable by design, and a report of only
        // such games still lets the backfill touch history.
        let (_priced, cleared) = games_to_price(&one_card_per_game_across_thirteen());
        assert!(
            !cleared.is_empty(),
            "thirteen games are past the cap of {OTHER_GAME_MAX}"
        );
        let mut report = GamesReport::default();
        for game in &cleared {
            report.record(game, GamePricing::NotPriceable);
        }
        assert!(
            report.complete(),
            "{cleared:?} were never asked about, so nothing failed on them"
        );
    }

    #[test]
    fn a_nameless_game_is_never_asked_for_its_database() {
        // `fbecho` is no game the platform knows, and normalize_game answers
        // Pokémon for it: asking its database would read the Pokémon catalog.
        let rows = vec![json!({
            "card_id": "77", "blueprint_id": "999", "quantity": 1, "game": "fbecho",
        })];
        let (priced, cleared) = games_to_price(&rows);
        assert!(priced.is_empty(), "{priced:?}");
        assert_eq!(cleared, vec!["unknown".to_string()]);
    }

    #[test]
    fn a_pokemon_only_read_leaves_no_game_to_ask() {
        // Movers share the series' read model. With the other games filtered out
        // first there is no game left to look a database up for, and no foreign
        // blueprint in the price book the ranking reads.
        let mut rows = one_card_per_game_across_thirteen();
        keep_pokemon_rows(&mut rows);
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!(row_text(&rows[0], "game"), "pokemon");
        assert_eq!(row_text(&rows[0], "blueprint_id"), "999");
        let (priced, cleared) = games_to_price(&rows);
        assert!(priced.is_empty(), "{priced:?}");
        assert!(cleared.is_empty(), "{cleared:?}");
    }

    /// A game database that costs the test whatever it says: it spends virtual time
    /// and then answers with one catalog row per card id, so the window of a market
    /// read is a fact about this scheduling rather than about this machine.
    struct SlowGames {
        /// What a game that answers takes to do it.
        spent: std::time::Duration,
        /// Games that never answer: their task sleeps past any window, and the only
        /// thing that ends it is its own timeout.
        silent: BTreeSet<String>,
        /// Games whose task dies instead of returning, the shape of a read that
        /// panics on the way out.
        panicking: BTreeSet<String>,
    }

    impl GamePriceSource for SlowGames {
        fn read<'a>(&'a self, game: String, card_ids: Vec<i64>) -> BoxFuture<'a, GameOutcome> {
            let never = self.silent.contains(&game) || self.panicking.contains(&game);
            let spent = if never {
                std::time::Duration::from_secs(365 * 24 * 60 * 60)
            } else {
                self.spent
            };
            let answers = !self.panicking.contains(&game);
            Box::pin(async move {
                if !answers {
                    panic!("the {game} read died on the way out");
                }
                tokio::time::sleep(spent).await;
                let catalog: Vec<Json> = card_ids
                    .iter()
                    .map(|id| {
                        json!({
                            "card_id": id.to_string(),
                            "blueprint_id": "1777",
                            "set_name": format!("{game} — first set"),
                            "product_type": "card",
                        })
                    })
                    .collect();
                let sold = catalog
                    .iter()
                    .map(|row| {
                        json!({
                            "game": game.clone(),
                            "blueprint_id": row_text(row, "blueprint_id"),
                            "day": "2026-10-07",
                            "median_cents": 900,
                        })
                    })
                    .collect();
                Ok(GamePrices { catalog, sold })
            })
        }
    }

    /// One Pokémon card and one card of each of three games, all of the same public
    /// card id: the Pokémon join matched the same blueprint everywhere, so only a
    /// game's own catalog can say what its card really is.
    fn one_card_across_three_games() -> Vec<Json> {
        let mut rows = vec![json!({
            "card_id": "77", "blueprint_id": "999", "quantity": 2,
            "game": "pokemon", "set_code": "sv1",
        })];
        for game in ["riftbound", "gundam", "lorcana"] {
            rows.push(json!({
                "card_id": "77", "blueprint_id": "999", "quantity": 1, "game": game,
            }));
        }
        rows
    }

    /// The one slice a game's cards are held in, so a test can name what it is keyed
    /// on: a slice starting `unpriced|` is a card whose blueprint was taken back
    /// because its game did not answer, and one starting with a blueprint id is a
    /// card that game's own catalog priced.
    fn held_slice(rows: &[Json], game: &str) -> String {
        let groups = segment_holdings(rows);
        let holdings = groups
            .get(&format!("game:{game}"))
            .unwrap_or_else(|| panic!("{game} holds nothing of {groups:?}"));
        assert_eq!(holdings.len(), 1, "{game} split into {holdings:?}");
        holdings[0].key.clone()
    }

    #[tokio::test(start_paused = true)]
    async fn three_slow_games_are_asked_at_the_same_time() {
        // The cost finding, tested rather than argued: three card servers that each
        // take three seconds cost this request nine seconds one after another and
        // three seconds together. Nothing here is a socket or a wall clock — a unit
        // test binary shares one process environment and one machine across its
        // threads, so it can prove a schedule and nothing else.
        let source = Arc::new(SlowGames {
            spent: std::time::Duration::from_secs(3),
            silent: BTreeSet::new(),
            panicking: BTreeSet::new(),
        });
        let mut rows = one_card_across_three_games();
        let mut sold = Vec::new();
        let started = tokio::time::Instant::now();
        price_other_games_from(&source, &mut rows, &mut sold, KeepAlive::none()).await;

        assert_eq!(
            started.elapsed(),
            std::time::Duration::from_secs(3),
            "three games that each take three seconds were asked one after another"
        );
        assert_eq!(sold.len(), 3, "{sold:?}");
        for game in ["riftbound", "gundam", "lorcana"] {
            let key = held_slice(&rows, game);
            assert_eq!(key.split('|').next().unwrap(), "1777", "{game}");
        }
        // The Pokémon card keeps the blueprint its own catalog joined; only the rows
        // of the games that answered were rewritten.
        assert_eq!(rows[0]["blueprint_id"], json!("999"), "{rows:?}");
    }

    #[tokio::test(start_paused = true)]
    async fn a_game_that_never_answers_is_cleared_at_its_timeout() {
        // A card server that has stopped responding costs this request the one window
        // it is given and nothing more, and its cards are held unpriced rather than
        // priced off another game's card.
        let source = Arc::new(SlowGames {
            spent: std::time::Duration::from_secs(1),
            silent: ["gundam".to_string()].into_iter().collect(),
            panicking: BTreeSet::new(),
        });
        let mut rows = one_card_across_three_games();
        let mut sold = Vec::new();
        let started = tokio::time::Instant::now();
        price_other_games_from(&source, &mut rows, &mut sold, KeepAlive::none()).await;

        assert_eq!(
            started.elapsed(),
            OTHER_GAME_TIMEOUT,
            "a game that never answered was waited on past its own window"
        );
        assert_eq!(sold.len(), 2, "{sold:?}");
        assert!(
            held_slice(&rows, "gundam").starts_with("unpriced|"),
            "a game that never answered is priced by {}",
            held_slice(&rows, "gundam")
        );
        for game in ["riftbound", "lorcana"] {
            assert!(
                !held_slice(&rows, game).starts_with("unpriced|"),
                "{game} lost its prices to a game that never answered"
            );
        }
        assert_eq!(rows[0]["blueprint_id"], json!("999"), "{rows:?}");
    }

    #[tokio::test(start_paused = true)]
    async fn the_report_says_which_games_answered_and_which_were_never_asked() {
        // The verdict a caller reads, on the two ways a game ends up held and
        // unpriced. `one_card_per_game_across_thirteen` is more games than
        // OTHER_GAME_MAX, so the tail was never asked for a database at all — this
        // platform declining to price it — while one game that was asked spent its
        // window without answering, which is a read missing from this request and
        // leaves the answer incomplete.
        let source = Arc::new(SlowGames {
            spent: std::time::Duration::ZERO,
            silent: ["lorcana".to_string()].into_iter().collect(),
            panicking: BTreeSet::new(),
        });
        let mut rows = one_card_per_game_across_thirteen();
        let mut sold = Vec::new();
        let report = price_other_games_from(&source, &mut rows, &mut sold, KeepAlive::none()).await;

        for game in &THIRTEEN_GAMES[..OTHER_GAME_MAX] {
            let expected = if *game == "lorcana" {
                GamePricing::Failed
            } else {
                GamePricing::Priced
            };
            assert_eq!(report.pricing[*game], expected, "{game}");
        }
        for game in &THIRTEEN_GAMES[OTHER_GAME_MAX..] {
            assert_eq!(
                report.pricing[*game],
                GamePricing::NotPriceable,
                "{game} was never asked and is not this platform's to price"
            );
        }
        assert!(
            !report.complete(),
            "a game that was asked and did not answer left a complete report"
        );
        // A game that timed out still costs only its own window: the others priced.
        assert_eq!(
            sold.len(),
            THIRTEEN_GAMES[..OTHER_GAME_MAX]
                .iter()
                .filter(|game| **game != "lorcana")
                .count(),
            "{sold:?}"
        );

        // The same rows with every game answering: nothing failed, so a caller that
        // acts on the report acts as if nothing else had been held.
        let source = Arc::new(SlowGames {
            spent: std::time::Duration::ZERO,
            silent: BTreeSet::new(),
            panicking: BTreeSet::new(),
        });
        let mut rows = one_card_per_game_across_thirteen();
        let mut sold = Vec::new();
        let report = price_other_games_from(&source, &mut rows, &mut sold, KeepAlive::none()).await;
        assert!(report.complete(), "{:?}", report.pricing);
        for game in &THIRTEEN_GAMES[OTHER_GAME_MAX..] {
            assert_eq!(
                report.pricing[*game],
                GamePricing::NotPriceable,
                "{game} is past the cap either way"
            );
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_game_whose_read_panics_raises_again_rather_than_answering_short() {
        // A game read that panics is a bug in this crate rather than a condition of the
        // market, and it used to unwind the request at the very line it is now spawned
        // from. Spawning must keep that: the caller never gets a book back, so nothing is
        // stored and the seller sees a request that died rather than a total that quietly
        // omits a game.
        let source = Arc::new(SlowGames {
            spent: std::time::Duration::from_secs(1),
            silent: BTreeSet::new(),
            panicking: ["lorcana".to_string()].into_iter().collect(),
        });
        let answered = tokio::spawn(async move {
            let mut rows = one_card_across_three_games();
            let mut sold = Vec::new();
            price_other_games_from(&source, &mut rows, &mut sold, KeepAlive::none()).await
        })
        .await;
        let error = match answered {
            Ok(report) => panic!(
                "the pricing answered over a game whose read died: {:?}",
                report.pricing
            ),
            Err(error) => error,
        };
        assert!(
            error.is_panic(),
            "the dead game read came back as {error} rather than as the panic it was"
        );
        let payload = error
            .try_into_panic()
            .unwrap_or_else(|_| unreachable!("is_panic was checked above"));
        let message = payload
            .downcast_ref::<String>()
            .cloned()
            .or_else(|| {
                payload
                    .downcast_ref::<&str>()
                    .map(|text| (*text).to_string())
            })
            .unwrap_or_default();
        assert!(
            message.contains("the lorcana read died on the way out"),
            "some other panic came out of the pricing: {message}"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_cancelled_game_task_is_a_failed_read() {
        // The other half of a dead task: nothing blew up, the task simply never ran to an
        // answer. That is a read that did not answer rather than a bug here, so the report
        // says so and the valuation of that game is what a failed read makes it.
        let handle = tokio::spawn(async {
            tokio::time::sleep(std::time::Duration::from_secs(60)).await;
        });
        handle.abort();
        let error = handle
            .await
            .expect_err("an aborted task ends with a JoinError, not with a value");
        assert!(
            error.is_cancelled(),
            "the abort did not read as a cancellation: {error}"
        );
        assert_eq!(
            verdict_of_task_death("riftbound", error),
            GamePricing::Failed,
            "a task that was cancelled answered something it never answered"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_call_that_stopped_waiting_takes_every_game_read_with_it() {
        // Three card servers that never answer, and a request that gives up on them. The
        // reads were each started with `tokio::spawn`, and dropping a `JoinHandle` on its
        // own only detaches the task: the abandoned reads would go on asking three
        // databases for the rest of their own windows beside whoever was admitted next,
        // which is what the twelve-second bound of a collections valuation is for.
        let source = WatchedGames::new(WatchedGames::NEVER, &[]);
        let watching = source.clone();
        let call = tokio::spawn(async move {
            let mut rows = one_card_across_three_games();
            let mut sold = Vec::new();
            price_other_games_from(&watching, &mut rows, &mut sold, KeepAlive::none()).await
        });
        // All three reads are in flight before anything stops waiting for them.
        for _ in 0..3 {
            tokio::task::yield_now().await;
        }
        for game in ["riftbound", "gundam", "lorcana"] {
            assert_eq!(
                source.of(game),
                vec![format!("{game} polled")],
                "the call never got as far as asking {game}: {:?}",
                source.events()
            );
        }

        call.abort();
        // The runtime closes a task it was told to cancel on the turn after the one that
        // told it, so the drop of each read is seen one yield later.
        tokio::task::yield_now().await;

        for game in ["riftbound", "gundam", "lorcana"] {
            assert_eq!(
                source.of(game),
                vec![format!("{game} polled"), format!("{game} dropped")],
                "{game} was still being read by a task of a call that had stopped waiting"
            );
        }
        assert_eq!(
            source.alive(),
            0,
            "reads outlived the call that started them: {:?}",
            source.events()
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_game_read_that_panics_aborts_the_reads_beside_it() {
        // The half of the panic rule that the dying read cannot keep for itself: its
        // panic is raised again in the caller, and the unwind that carries it out of here
        // ends the reads that were asked beside it rather than leaving them to answer
        // nobody. [`other_game_cards`] asks the games of these rows in the order gundam,
        // lorcana, riftbound, so gundam is the first read the loop waits on; it is given
        // one second of work before it dies, and the other two a year of work no advanced
        // clock reaches. A read that was left behind would still be parked here; a read
        // that ended would say so, and none of them answered.
        let source = WatchedGames::dying_after(
            WatchedGames::NEVER,
            std::time::Duration::from_secs(1),
            &["gundam"],
        );
        let watching = source.clone();
        let call = tokio::spawn(async move {
            let mut rows = one_card_across_three_games();
            let mut sold = Vec::new();
            price_other_games_from(&watching, &mut rows, &mut sold, KeepAlive::none()).await
        });
        // All three reads are asked and parked before any clock time passes.
        for _ in 0..3 {
            tokio::task::yield_now().await;
        }
        assert_eq!(
            source.alive(),
            3,
            "not every read of the call was in flight: {:?}",
            source.events()
        );

        // Past the second gundam's read needs to die, and short of the four that bound a
        // read of its own: only the panic can be what ended the other two here.
        tokio::time::advance(std::time::Duration::from_secs(2)).await;
        let error = call
            .await
            .expect_err("a game read that panicked unwinds the call rather than answering");
        assert!(error.is_panic(), "the call ended with {error}");
        tokio::task::yield_now().await;

        for game in ["lorcana", "riftbound"] {
            assert_eq!(
                source.of(game),
                vec![format!("{game} polled"), format!("{game} dropped")],
                "{game} went on reading that game's database after the read beside it died"
            );
        }
        assert_eq!(
            source.alive(),
            0,
            "a panic left game reads running: {:?}",
            source.events()
        );
    }

    #[test]
    fn utc_iso_renders_milliseconds() {
        assert_eq!(utc_iso(1_791_417_600_000), "2026-10-08T00:00:00.000Z");
        assert_eq!(utc_iso(0), "1970-01-01T00:00:00.000Z");
    }

    #[test]
    fn error_bodies_only_carry_a_code_when_there_is_one() {
        let response = history_error(ApiError::internal("Firestore is not configured."));
        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(
            response.headers().get(axum::http::header::CACHE_CONTROL),
            Some(&axum::http::HeaderValue::from_static("no-store"))
        );
        let response = history_error(ApiError::bad_request("nope").with_code("invalid_token"));
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }

    #[test]
    fn the_movers_window_counts_back_from_today() {
        // The chart presets arrive as their day counts.
        assert_eq!(
            movers_window(Some("91"), "2026-10-08"),
            (json!(91), "2026-07-09".to_string())
        );
        // No parameter and junk both mean the month the dashboard opens on.
        assert_eq!(
            movers_window(None, "2026-10-08"),
            (json!(30), "2026-09-08".to_string())
        );
        assert_eq!(
            movers_window(Some("0"), "2026-10-08"),
            (json!(30), "2026-09-08".to_string())
        );
        assert_eq!(
            movers_window(Some("two"), "2026-10-08"),
            (json!(30), "2026-09-08".to_string())
        );
        // A window longer than the stored series is clamped, never refused.
        assert_eq!(
            movers_window(Some("4000"), "2026-10-08"),
            (json!(HISTORY_DAYS), "2025-09-03".to_string())
        );
        // MAX asks for everything and prices from the first stored day.
        assert_eq!(
            movers_window(Some("MAX"), "2026-10-08"),
            (json!("max"), String::new())
        );
    }

    #[test]
    fn the_movers_limit_defaults_and_bounds() {
        assert_eq!(movers_limit(None), 6);
        assert_eq!(movers_limit(Some("3")), 3);
        assert_eq!(movers_limit(Some("0")), 6);
        assert_eq!(movers_limit(Some("60")), 12);
    }

    #[test]
    fn a_mover_item_keeps_its_numbers_when_the_catalog_lost_the_card() {
        let mover = Mover {
            key: "502874|NM|EN|-|-|-".to_string(),
            blueprint_id: "502874".to_string(),
            condition: "NM".to_string(),
            language: "EN".to_string(),
            reverse: false,
            first_edition: false,
            graded: false,
            quantity: 2,
            start_pkn: 1000.0,
            end_pkn: 1450.0,
            change_pkn: 450.0,
            change_pct: 45.0,
            series: vec![PricePoint {
                day: "2026-10-01".to_string(),
                pkn: 1450.0,
            }],
        };
        let cards = std::collections::HashMap::from([(
            "502874".to_string(),
            json!({ "cardId": "1234", "name": "Snorlax", "imageUrl": "https://cdn/x.jpg" }),
        )]);
        let joined = mover_item(&mover, &cards);
        assert_eq!(joined["cardId"], json!("1234"));
        assert_eq!(joined["name"], json!("Snorlax"));
        assert_eq!(joined["changePct"], json!(45));
        assert_eq!(joined["endPkn"], json!(1450));
        assert_eq!(joined["series"].as_array().map(Vec::len), Some(1));

        // A missing join still answers with the empty fields the tile expects.
        let alone = mover_item(&mover, &std::collections::HashMap::new());
        for key in ["cardId", "name", "setName", "collectorNumber", "imageUrl"] {
            assert_eq!(alone[key], json!(""), "{key}");
        }
    }

    /// Noon, so an offset of hours still lands on the same UTC day.
    const NOON: i64 = 1_791_460_800_000;

    fn stored(updated_at: &str, days: Json) -> Json {
        json!({
            "priceBasis": PRICE_BASIS,
            "seriesRevision": SERIES_REVISION,
            "updatedAt": updated_at,
            "days": days,
        })
    }

    fn one_day() -> Json {
        json!([{ "date": "2026-10-08", "currencyPkn": 100, "cardsValuePkn": 30, "cardsHeld": 2 }])
    }

    #[test]
    fn a_series_recomputed_minutes_ago_is_served_without_a_refresh() {
        let doc = stored("2026-10-08T11:59:00.000Z", one_day());
        assert_eq!(history_plan(Some(&doc), NOON), Plan::ServeFresh);
    }

    #[test]
    fn a_series_sixteen_minutes_old_answers_at_once_and_refreshes() {
        let doc = stored("2026-10-08T11:44:00.000Z", one_day());
        assert_eq!(history_plan(Some(&doc), NOON), Plan::ServeStaleAndRefresh);
    }

    #[test]
    fn yesterdays_series_answers_at_once_and_refreshes() {
        // Visits are hours apart, so this is the common case the graph pays for.
        let doc = stored("2026-10-07T18:00:00.000Z", one_day());
        assert_eq!(history_plan(Some(&doc), NOON), Plan::ServeStaleAndRefresh);
    }

    #[test]
    fn another_basis_or_revision_is_never_served_stale() {
        let mut doc = stored("2026-10-08T11:59:00.000Z", one_day());
        doc["priceBasis"] = json!("old-basis");
        assert_eq!(history_plan(Some(&doc), NOON), Plan::ComputeNow);

        let mut doc = stored("2026-10-08T11:59:00.000Z", one_day());
        doc["seriesRevision"] = json!(SERIES_REVISION - 1);
        assert_eq!(history_plan(Some(&doc), NOON), Plan::ComputeNow);
    }

    #[test]
    fn an_empty_or_missing_series_leaves_nothing_to_serve() {
        let doc = stored("2026-10-07T18:00:00.000Z", json!([]));
        assert_eq!(history_plan(Some(&doc), NOON), Plan::ComputeNow);
        // A day row without a date is dropped, which empties the series.
        let doc = stored("2026-10-07T18:00:00.000Z", json!([{ "currencyPkn": 100 }]));
        assert_eq!(history_plan(Some(&doc), NOON), Plan::ComputeNow);
        assert_eq!(history_plan(None, NOON), Plan::ComputeNow);
    }

    #[test]
    fn one_refresh_per_uid_runs_at_a_time() {
        let claims = Mutex::new(HashSet::new());
        let first = claim_uid(&claims, "u1").expect("the uid is free");
        assert!(
            claim_uid(&claims, "u1").is_none(),
            "a second refresh is refused"
        );
        assert!(
            claim_uid(&claims, "u2").is_some(),
            "another uid is independent"
        );
        drop(first);
        assert!(
            claim_uid(&claims, "u1").is_some(),
            "the uid is free once held ends"
        );
    }

    #[test]
    fn a_refresh_that_panics_still_releases_its_uid() {
        let claims = Mutex::new(HashSet::new());
        let panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _claim = claim_uid(&claims, "u1").expect("the uid is free");
            panic!("the refresh blew up");
        }));
        assert!(panic.is_err());
        assert!(
            claim_uid(&claims, "u1").is_some(),
            "a panic must not strand the uid forever"
        );
    }

    #[tokio::test]
    async fn the_history_body_describes_the_segments_its_days_carry() {
        use http_body_util::BodyExt;
        let body = |response: Response| async move {
            let bytes = response
                .into_body()
                .collect()
                .await
                .map(|collected| collected.to_bytes())
                .unwrap_or_default();
            serde_json::from_slice::<Json>(&bytes).unwrap_or_default()
        };

        // A series without segments keeps the body it always had.
        let plain = body(history_body(vec![], None)).await;
        assert_eq!(plain, json!({ "ok": true, "days": [] }));
        assert_eq!(plain.get("segmentDefs"), None);
        let plain = body(history_body(vec![json!({ "date": "2026-10-08" })], None)).await;
        assert_eq!(plain.get("segmentDefs"), None);

        let days = vec![json!({
            "date": "2026-10-08", "cardsValuePkn": 20,
            "segments": { "game:pokemon": [20, 2, 2], "pokemon:era:vintage": [20, 2, 2] }
        })];
        let with_segments = body(history_body(days.clone(), None)).await;
        assert_eq!(with_segments["ok"], json!(true));
        // The days arrive untouched; the defs only describe them.
        assert_eq!(with_segments["days"], Json::Array(days));
        let defs = with_segments["segmentDefs"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        let keys: Vec<&str> = defs.iter().filter_map(|def| def["key"].as_str()).collect();
        assert_eq!(keys[0], "game:pokemon");
        assert_eq!(keys[1], "all:sealed");
        assert_eq!(keys[2], "all:graded");
        assert_eq!(keys[3], "pokemon:era:vintage");
        assert_eq!(keys[defs.len() - 1], "pokemon:graded");
        // The one held game, the two all-game cuts, the eight bands and the two
        // Pokémon cuts.
        assert_eq!(defs.len(), 13);
    }

    #[tokio::test]
    async fn the_history_body_labels_a_set_with_the_map_stored_beside_it() {
        use http_body_util::BodyExt;
        let body = |response: Response| async move {
            let bytes = response
                .into_body()
                .collect()
                .await
                .map(|collected| collected.to_bytes())
                .unwrap_or_default();
            serde_json::from_slice::<Json>(&bytes).unwrap_or_default()
        };

        let days = vec![json!({
            "date": "2026-10-08", "cardsValuePkn": 20,
            "segments": {
                "game:riftbound": [20, 2, 2],
                "riftbound:set:lost-canon": [20, 2, 2]
            }
        })];
        let drawn = body(history_body(
            days,
            Some(&json!({ "riftbound:set:lost-canon": "Lost Canon" })),
        ))
        .await;
        let defs = drawn["segmentDefs"].as_array().cloned().unwrap_or_default();
        let set = defs
            .iter()
            .find(|def| def["key"] == json!("riftbound:set:lost-canon"))
            .cloned()
            .unwrap_or_default();
        assert_eq!(
            set["label"],
            json!("Lost Canon"),
            "the stored name is what the graph titles its line with"
        );
        assert_eq!(
            set["group"],
            json!("set"),
            "and it belongs to the set group of its game"
        );
        assert_eq!(
            set["game"],
            json!("riftbound"),
            "and it belongs to the set group of its game"
        );

        // Without the stored map the key still reads as a set name.
        let plain = body(history_body(
            vec![json!({
                "date": "2026-10-08",
                "segments": {
                    "game:riftbound": [20, 2, 2],
                    "riftbound:set:lost-canon": [20, 2, 2]
                }
            })],
            None,
        ))
        .await;
        let defs = plain["segmentDefs"].as_array().cloned().unwrap_or_default();
        let set = defs
            .iter()
            .find(|def| def["key"] == json!("riftbound:set:lost-canon"))
            .cloned()
            .unwrap_or_default();
        assert_eq!(set["label"], json!("Lost Canon"));
    }

    #[tokio::test]
    async fn a_stale_series_answers_the_segments_it_was_stored_with() {
        // The path a second request takes: the hours-old document answers at once
        // while a refresh runs behind the response. What the client is given is the
        // stored days and the names stored beside them, not what this refresh would
        // have cut. (The flow binary cannot take this path twice: its clock is
        // frozen, so a replayed request is `ServeFresh` rather than stale.)
        use http_body_util::BodyExt;
        let mut document = stored(
            "2026-10-07T18:00:00.000Z",
            json!([{
                "date": "2026-10-07", "currencyPkn": 100, "cardsValuePkn": 130, "cardsHeld": 2,
                "segments": {
                    "game:pokemon": [100, 1, 1],
                    "game:riftbound": [30, 1, 1],
                    "riftbound:set:outcast": [30, 1, 1],
                    "riftbound:sealed": [30, 1, 1]
                }
            }]),
        );
        document["segmentLabels"] = json!({ "riftbound:set:outcast": "Outcast" });
        assert_eq!(
            history_plan(Some(&document), NOON),
            Plan::ServeStaleAndRefresh,
            "yesterday's series is served and refreshed"
        );

        let response = history_body(
            stored_days(Some(&document)),
            stored_labels(Some(&document)).as_ref(),
        );
        let bytes = response
            .into_body()
            .collect()
            .await
            .map(|collected| collected.to_bytes())
            .unwrap_or_default();
        let body: Json = serde_json::from_slice(&bytes).unwrap_or_default();

        let answered = body["days"].as_array().cloned().unwrap_or_default();
        assert_eq!(answered.len(), 1, "the stored series is the answer");
        assert_eq!(answered[0]["cardsValuePkn"], json!(130));
        assert_eq!(
            answered[0]["segments"], document["days"][0]["segments"],
            "the stored segments are drawn as they were stored, not repriced"
        );
        let defs = body["segmentDefs"].as_array().cloned().unwrap_or_default();
        let riftbound: Vec<&str> = defs
            .iter()
            .filter_map(|def| def["key"].as_str())
            .filter(|key| key.starts_with("riftbound") || *key == "game:riftbound")
            .collect();
        assert_eq!(
            riftbound,
            vec![
                "game:riftbound",
                "riftbound:set:outcast",
                "riftbound:sealed",
                "riftbound:graded",
            ],
            "the lines drawn are the ones the stored days carry, in the stored order"
        );
        let set = defs
            .iter()
            .find(|def| def["key"] == json!("riftbound:set:outcast"))
            .cloned()
            .unwrap_or_default();
        assert_eq!(
            set["label"],
            json!("Outcast"),
            "the name stored beside the days titles the line"
        );
    }
}

/// [`history_plan`] as the other games leave it, and the write guard an unmarked document
/// writes under: the backfill rides the ordinary plan, and a recompute that cannot finish
/// one does not overwrite a document another recompute may have completed underneath it.
#[cfg(test)]
mod games_coverage_plan {
    use super::*;

    /// 2026-11-20T06:00:00Z. A document written a minute ago is fresh at this instant.
    const NOW: i64 = 1_795_154_400_000;

    /// A current series written a minute ago on `segments_revision`, carrying the
    /// coverage marker when `covered`.
    fn stored(covered: bool, segments_revision: i64) -> StoredHistory {
        let mut doc = json!({
            "priceBasis": PRICE_BASIS,
            "seriesRevision": SERIES_REVISION,
            "segmentsRevision": segments_revision,
            "updatedAt": utc_iso(NOW - 60_000),
            "days": [{
                "date": "2026-11-17", "currencyPkn": 100, "cardsValuePkn": 40, "cardsHeld": 2
            }],
        });
        if covered {
            doc["gamesCoverage"] = json!(GAMES_COVERAGE);
        }
        StoredHistory {
            doc,
            updated_at_ms: Some(NOW - 60_000),
        }
    }

    /// The same series `minutes` old.
    fn aged(series: &StoredHistory, minutes: i64) -> StoredHistory {
        let mut aged = series.clone();
        aged.doc["updatedAt"] = json!(utc_iso(NOW - minutes * 60_000));
        aged
    }

    #[test]
    fn an_unmarked_fresh_series_is_served_fresh() {
        // Dropping the days is not what the marker is for: a forced refresh would run one
        // on every visit of a collection whose game database keeps failing,
        // which is the one case where it can never finish. The first ordinary recompute —
        // the stale one below — does the same work for a collection that can.
        for (title, revision) in [
            ("on the current segments revision", SEGMENTS_REVISION),
            (
                "written before segments were stored at all",
                SEGMENTS_REVISION - 1,
            ),
        ] {
            let stored = stored(false, revision);
            assert!(
                games_coverage_missing(Some(&stored.doc)),
                "{title}: its days are still due the backfill"
            );
            assert_eq!(
                history_plan(Some(&stored.doc), NOW),
                Plan::ServeFresh,
                "{title}: a series recomputed a minute ago is not recomputed again"
            );
        }
    }

    #[test]
    fn the_stale_refresh_an_unmarked_document_needs_is_the_one_it_already_had() {
        // Twenty minutes old, so the ordinary plan asks for a refresh on its own: that is
        // when the unmarked document's days are judged and raised, and a marked one is
        // refreshed no differently.
        for (title, covered) in [("unmarked", false), ("marked", true)] {
            let stale = aged(&stored(covered, SEGMENTS_REVISION - 1), 20);
            assert_eq!(
                history_plan(Some(&stale.doc), NOW),
                Plan::ServeStaleAndRefresh,
                "{title}"
            );
        }
        assert!(
            games_coverage_missing(Some(&aged(&stored(false, SEGMENTS_REVISION), 20).doc)),
            "and the document that is due the backfill is the one this plan refreshes"
        );
    }

    #[test]
    fn no_other_plan_moves() {
        // Nothing stored, so nothing to serve: the recompute is the answer either way.
        assert_eq!(history_plan(None, NOW), Plan::ComputeNow);

        // An older series revision is not a series this backfill may judge.
        let outdated = {
            let mut stored = stored(false, SEGMENTS_REVISION);
            stored.doc["seriesRevision"] = json!(SERIES_REVISION - 1);
            stored
        };
        assert_eq!(history_plan(Some(&outdated.doc), NOW), Plan::ComputeNow);

        // Another basis is discarded the same way.
        let other_basis = {
            let mut stored = stored(false, SEGMENTS_REVISION);
            stored.doc["priceBasis"] = json!("tcgplayer");
            stored
        };
        assert_eq!(
            history_plan(Some(&other_basis.doc), NOW),
            Plan::ComputeNow,
            "and it is not due a backfill either"
        );
        assert!(!games_coverage_missing(Some(&other_basis.doc)));

        // A marked series answers on the plain plan, fresh or not.
        for minutes in [1, 20] {
            let marked = aged(&stored(true, SEGMENTS_REVISION), minutes);
            assert_eq!(
                history_plan(Some(&marked.doc), NOW),
                history_plan(Some(&marked.doc), NOW + minutes * 60_000),
                "marked and {minutes} minutes old: only the clock moves the plan"
            );
        }
    }

    #[test]
    fn only_a_recompute_from_an_unmarked_stored_series_is_guarded() {
        assert_eq!(
            stored(true, SEGMENTS_REVISION).write_guard(),
            WriteGuard::Plain,
            "a marked document, or one built from nothing, replaces as it always did"
        );
        assert_eq!(
            stored(false, SEGMENTS_REVISION).write_guard(),
            WriteGuard::WhileUnmoved {
                updated_at_ms: Some(NOW - 60_000)
            },
            "an unmarked document may only be replaced while it sits where it was read"
        );
    }
}

/// The per-game verdicts that decide whether a valuation draws a total, and whether a
/// backfill may raise days or write the coverage marker (see [`GamesReport`]).
#[cfg(test)]
mod game_pricing_verdict {
    use super::*;

    fn verdict_of(miss: GameMiss) -> GamePricing {
        pricing_of(GameLookup::Answered(Err(miss)))
    }

    #[test]
    fn a_game_with_nothing_to_price_is_priceable_not_failed() {
        // The verdict comes out of whether the two queries ran, not out of what they
        // returned: a game whose sold table holds no matching day answered anyway, and
        // those holdings are simply worth zero.
        assert_eq!(
            pricing_of(GameLookup::Answered(Ok(()))),
            GamePricing::Priced,
            "an empty book is an answer"
        );
        let mut report = GamesReport::default();
        report.record("riftbound", GamePricing::Priced);
        assert!(
            report.complete(),
            "zero sold rows do not hold the pricing back"
        );
    }

    #[test]
    fn only_a_game_that_could_not_answer_holds_the_pricing_back() {
        for (case, miss) in [
            ("no database configured", GameMiss::NoDatabase),
            (
                "no catalog of its own to name its cards from",
                GameMiss::NoCatalog,
            ),
            ("no sold table to price out of", GameMiss::NoSoldTable),
        ] {
            assert!(!miss.blocks_backfill(), "{case}");
            assert_eq!(
                verdict_of(miss),
                GamePricing::NotPriceable,
                "{case} is not a reason to leave the valuation unjudged"
            );
        }
        let transient = GameMiss::Transient("connection refused".to_string());
        assert!(transient.blocks_backfill());
        assert_eq!(
            verdict_of(transient),
            GamePricing::Failed,
            "a query that merely failed says nothing about what that game is worth"
        );
        assert_eq!(
            pricing_of(GameLookup::TimedOut),
            GamePricing::Failed,
            "a game that did not answer in time is the same"
        );
    }

    #[test]
    fn only_a_game_that_could_not_answer_holds_the_backfill_back() {
        for (case, miss) in [
            ("no database configured", GameMiss::NoDatabase),
            ("no sold table to price out of", GameMiss::NoSoldTable),
        ] {
            assert!(!miss.blocks_marker(), "{case}");
            assert_eq!(
                verdict_of(miss),
                GamePricing::NotPriceable,
                "{case} is not a reason to leave the days unjudged"
            );
        }
        for (case, miss) in [
            (
                "a query that merely failed",
                GameMiss::Transient("connection refused".to_string()),
            ),
            // A game database with no catalog is one that is empty or still being
            // restored, and a document marked over it would promise games it never read.
            // Nothing forces a refresh now, so blocking costs that game nothing but the
            // days it is not in yet.
            ("a database with no catalog", GameMiss::NoCatalog),
        ] {
            assert!(miss.blocks_marker(), "{case}");
        }
        assert_eq!(
            verdict_of(GameMiss::Transient("connection refused".to_string())),
            GamePricing::Failed,
            "a query that merely failed says nothing about what that game is worth on a past day"
        );
        // The one place the two verdicts part: the shared read calls this game
        // unpriceable, which is what a live valuation draws, and it is only the marker of
        // a stored document that a catalog-less database holds back.
        assert_eq!(
            verdict_of(GameMiss::NoCatalog),
            GamePricing::NotPriceable,
            "a database with no catalog is a full answer to a valuation"
        );
        assert_eq!(
            pricing_of(GameLookup::TimedOut),
            GamePricing::Failed,
            "a game that did not answer in time is the same"
        );
    }

    #[test]
    fn a_query_that_failed_is_a_verdict_only_when_the_probe_found_its_table_gone() {
        let error = "failed query".to_string();
        for (table, probe, miss) in [
            (GameTable::Catalog, Some(false), GameMiss::NoCatalog),
            (GameTable::Sold, Some(false), GameMiss::NoSoldTable),
            (
                GameTable::Catalog,
                Some(true),
                GameMiss::Transient(error.clone()),
            ),
            (
                GameTable::Sold,
                Some(true),
                GameMiss::Transient(error.clone()),
            ),
            // A probe that could not be answered leaves the table in place. This is the
            // line that decides whether a database that merely refused the question fails
            // transiently — retried on the next visit — or is pronounced unpriceable for
            // good, with its seller's cards held at nought forever.
            (GameTable::Catalog, None, GameMiss::Transient(error.clone())),
            (GameTable::Sold, None, GameMiss::Transient(error)),
        ] {
            assert_eq!(
                miss_of_query(table, probe, "failed query".to_string()),
                miss,
                "{table:?} with a probe of {probe:?}"
            );
        }
    }

    #[test]
    fn one_failing_game_makes_the_whole_book_incomplete() {
        let mut report = GamesReport::default();
        assert!(
            report.complete(),
            "a collection of Pokémon only has no game left unanswered"
        );
        report.record("riftbound", GamePricing::Priced);
        report.record("lotg", GamePricing::NotPriceable);
        assert!(
            report.complete(),
            "priced and by-design-unpriceable games are a full answer"
        );
        report.record("swu", GamePricing::Failed);
        assert!(!report.complete(), "one game that did not answer is enough");
        report.record("swu", GamePricing::Priced);
        assert!(
            report.complete(),
            "the next request, retrying that game, can be complete"
        );
    }
}

/// [`history_document`] — the fields a recompute leaves in the document, and when the
/// coverage marker is one of them.
#[cfg(test)]
mod history_document_payload {
    use super::*;
    use crate::domain::portfolio_history::games_coverage_marker;

    /// 2026-11-20T06:00:00Z.
    const NOW: i64 = 1_795_154_400_000;

    fn days() -> Vec<Json> {
        vec![json!({"date": "2026-11-17", "cardsValuePkn": 40})]
    }

    fn series(covered: bool) -> Json {
        let mut doc = json!({
            "priceBasis": PRICE_BASIS,
            "seriesRevision": SERIES_REVISION,
            "segmentsRevision": SEGMENTS_REVISION,
            "days": days(),
        });
        if covered {
            doc["gamesCoverage"] = json!(GAMES_COVERAGE);
        }
        doc
    }

    /// What `recompute_series` stores for the document `source` and a read whose other
    /// games answered the way `every_game_priced` says.
    fn written_from(source: Option<&Json>, every_game_priced: bool) -> Json {
        written_backfill(true, source, every_game_priced, None)
    }

    /// The same write for a seller the switch is as `on` has it, and for a recompute whose
    /// raise recorded the days `raised`.
    fn written_backfill(
        on: bool,
        source: Option<&Json>,
        every_game_priced: bool,
        raised: Option<&Json>,
    ) -> Json {
        let backfill = backfill_plan(on, source, every_game_priced);
        history_document(
            &days(),
            &json!({"game:riftbound": "Riftbound"}),
            NOW,
            backfill.mark(source),
            stored_segments_revision(source, backfill.keep()),
            backfill.games_backfill(raised, source).as_ref(),
        )
    }

    /// The stored fields of a document, sorted.
    fn stored_fields(doc: &Json) -> Vec<String> {
        let mut names = doc
            .as_object()
            .map(|map| map.keys().cloned().collect::<Vec<_>>())
            .unwrap_or_default();
        names.sort();
        names
    }

    #[test]
    fn the_document_marks_exactly_the_recomputes_that_priced_every_game() {
        let unmarked = series(false);
        let marked = series(true);
        let outdated = {
            let mut doc = series(false);
            doc["seriesRevision"] = json!(SERIES_REVISION - 1);
            doc
        };
        let other_basis = {
            let mut doc = series(false);
            doc["priceBasis"] = json!("tcgplayer");
            doc
        };
        for (case, source, every_game_priced, has_marker) in [
            ("nothing stored, every game priced", None, true, true),
            (
                "nothing stored, a game failed: the series it rebuilt prices that game at \
                 nought on every day of it, marker included",
                None,
                false,
                false,
            ),
            (
                "an unmarked stored series, every game priced",
                Some(&unmarked),
                true,
                true,
            ),
            (
                "an unmarked stored series a game timed out on",
                Some(&unmarked),
                false,
                false,
            ),
            (
                "a marked stored series, every game priced",
                Some(&marked),
                true,
                true,
            ),
            (
                "a marked stored series a game timed out on",
                Some(&marked),
                false,
                true,
            ),
            (
                "a full rebuild of another series revision, a game timed out on",
                Some(&outdated),
                false,
                false,
            ),
            (
                "a full rebuild of another basis, a game timed out on",
                Some(&other_basis),
                false,
                false,
            ),
        ] {
            assert_eq!(
                written_from(source, every_game_priced)
                    .get("gamesCoverage")
                    .is_some(),
                has_marker,
                "{case}"
            );
        }
    }

    #[test]
    fn a_degraded_recompute_keeps_the_segments_revision_its_days_came_from() {
        let older = {
            let mut doc = series(false);
            doc["segmentsRevision"] = json!(SEGMENTS_REVISION - 1);
            doc
        };
        // The days of an unmarked document are put back as they were stored (see
        // [`keep_stored_days`]), and a day that names no game is judged by the revision
        // beside it — so the degraded write carries that revision, not its own.
        assert_eq!(
            written_from(Some(&older), false)["segmentsRevision"],
            json!(SEGMENTS_REVISION - 1),
            "a day the degraded read could not judge is still a day of the revision that \
             wrote it"
        );
        assert_eq!(
            written_from(Some(&older), true)["segmentsRevision"],
            json!(SEGMENTS_REVISION),
            "the read that does write the current revision also wrote its game lines"
        );
        let headless = {
            let mut doc = older.clone();
            doc.as_object_mut()
                .expect("a document is an object")
                .remove("segmentsRevision");
            doc
        };
        assert_eq!(
            written_from(Some(&headless), false).get("segmentsRevision"),
            None,
            "and a document that carries none is not given one by a write that judged \
             nothing"
        );
        // A marked document is not the one being repaired, so its recompute keeps storing
        // the current revision and trimming as it always did.
        assert_eq!(
            written_from(Some(&series(true)), false)["segmentsRevision"],
            json!(SEGMENTS_REVISION),
            "a degraded read of a marked document is an ordinary write"
        );
        assert_eq!(
            written_from(None, false)["segmentsRevision"],
            json!(SEGMENTS_REVISION),
            "and so is one that started from nothing"
        );
    }

    #[test]
    fn a_series_that_already_carries_the_marker_raises_nothing() {
        assert!(
            games_coverage_missing(Some(&series(false))),
            "an unmarked current series is still due"
        );
        assert!(
            !games_coverage_missing(Some(&series(true))),
            "a marked one has been judged already, so its days are never raised again"
        );
        assert!(
            games_coverage_marker(Some(&series(true)), false),
            "and a later recompute keeps the marker even when a game fails"
        );
    }

    #[test]
    fn the_marker_is_the_only_field_a_covered_recompute_adds() {
        let marked = written_from(None, true);
        assert_eq!(
            marked.get("gamesCoverage"),
            Some(&json!(GAMES_COVERAGE)),
            "the marker is stored as the number it is read as"
        );
        let mut without = marked.clone();
        without
            .as_object_mut()
            .expect("a document is an object")
            .remove("gamesCoverage");
        assert_eq!(
            without,
            written_from(Some(&series(false)), false),
            "the series itself is the same document either way"
        );
        // `preserve_order` keeps the fields in the order they were written, so the
        // set is what the contract states and what this checks.
        let mut keys = marked
            .as_object()
            .expect("a document is an object")
            .keys()
            .collect::<Vec<_>>();
        keys.sort();
        assert_eq!(
            keys,
            vec![
                "days",
                "gamesCoverage",
                "priceBasis",
                "segmentLabels",
                "segmentsRevision",
                "seriesRevision",
                "updatedAt"
            ],
            "the stored field set is the contract the graph reads"
        );
    }

    /// The record of a raise that touched the day [`days`] holds.
    fn raise_record() -> Json {
        json!({"at": utc_iso(NOW), "days": {"2026-11-17": [40, 2]}})
    }

    /// The defect's own document here: the current series, unmarked, its days written under
    /// the segments revision before the one whose code priced them.
    fn defect_document() -> Json {
        let mut doc = series(false);
        doc["segmentsRevision"] = json!(SEGMENTS_REVISION - 1);
        doc
    }

    #[test]
    fn the_switch_off_writes_the_document_the_backfill_replaced() {
        let defect = defect_document();
        let raised = raise_record();
        for priced in [true, false] {
            let off = written_backfill(false, Some(&defect), priced, Some(&raised));
            assert_eq!(
                off.get(GAMES_BACKFILL_FIELD),
                None,
                "off records no raise, and prices none it could record: priced={priced}"
            );
            assert_eq!(
                off.get("gamesCoverage"),
                None,
                "off earns no marker, and a document the defect left has none to keep: \
                 priced={priced}"
            );
            assert_eq!(
                off["segmentsRevision"],
                json!(SEGMENTS_REVISION),
                "off stores the revision its days were cut under, which is today's: \
                 priced={priced}"
            );
        }
        // Field for field and value for value, this is the write that existed before the
        // backfill did: six fields, and the days as this read priced them.
        assert_eq!(
            written_backfill(false, Some(&defect), true, Some(&raised)),
            json!({
                "days": days(),
                "segmentLabels": {"game:riftbound": "Riftbound"},
                "priceBasis": PRICE_BASIS,
                "seriesRevision": SERIES_REVISION,
                "segmentsRevision": SEGMENTS_REVISION,
                "updatedAt": utc_iso(NOW),
            }),
            "the off write is main's document"
        );
        // The switch on is the only thing that changes that: the same read, the same document.
        let on = written_backfill(true, Some(&defect), true, Some(&raised));
        assert_eq!(
            on.get(GAMES_BACKFILL_FIELD),
            Some(&raised),
            "the same write with the switch on stores the days it raised"
        );
        assert_eq!(
            stored_fields(&on),
            [
                "days",
                "gamesBackfill",
                "gamesCoverage",
                "priceBasis",
                "segmentLabels",
                "segmentsRevision",
                "seriesRevision",
                "updatedAt",
            ],
            "the record is the eighth field of a document that was raised"
        );
        assert_eq!(
            written_backfill(true, Some(&defect), false, None)["segmentsRevision"],
            json!(SEGMENTS_REVISION - 1),
            "which is the field off changes: a recompute that owes the repair and cannot \
             finish it keeps the revision its stored days were written under"
        );
    }

    #[test]
    fn only_a_write_that_raised_a_day_records_one() {
        let defect = defect_document();
        let raised = raise_record();
        assert_eq!(
            written_backfill(true, Some(&defect), false, Some(&raised)).get(GAMES_BACKFILL_FIELD),
            None,
            "a degraded repair raised nothing, so it records nothing"
        );
        assert_eq!(
            written_backfill(true, Some(&defect), true, None).get(GAMES_BACKFILL_FIELD),
            None,
            "and neither does the read that found no day for its record to name"
        );
    }

    #[test]
    fn a_raised_document_keeps_everything_the_raise_left_it() {
        let raised = raise_record();
        let repaired = {
            let mut doc = series(true);
            doc[GAMES_BACKFILL_FIELD] = raised.clone();
            doc
        };
        // Every recompute after the raise carries the record forward unchanged, and keeps the
        // marker beside it: the switch says who is due a repair, not what a repaired series
        // stores.
        for on in [true, false] {
            for priced in [true, false] {
                let written = written_backfill(on, Some(&repaired), priced, Some(&raised));
                assert_eq!(
                    written.get("gamesCoverage"),
                    Some(&json!(GAMES_COVERAGE)),
                    "the marker of a repaired series survives a recompute however the switch \
                     sits: on={on} priced={priced}"
                );
                assert_eq!(
                    written.get(GAMES_BACKFILL_FIELD),
                    Some(&raised),
                    "and so does the record of its days: on={on} priced={priced}"
                );
            }
        }
        // A record is not carried only by the writes that cannot raise: a repair that ran and
        // changed no day — the days it points at already price what they name — has no record
        // of its own to store, and the one the document came with is still the way back to
        // them. Such a document is unmarked, so this write is the raising kind.
        let unmarked = {
            let mut doc = series(false);
            doc[GAMES_BACKFILL_FIELD] = raised.clone();
            doc
        };
        assert_eq!(
            written_backfill(true, Some(&unmarked), true, None).get(GAMES_BACKFILL_FIELD),
            Some(&raised),
            "a raise that changed no day carries the record it found, rather than losing it"
        );
        // Only a rebuild drops it, because a rebuild is the one write that drops the days the
        // record is about.
        let stale_series = {
            let mut doc = repaired.clone();
            doc["seriesRevision"] = json!(SERIES_REVISION - 1);
            doc
        };
        let other_basis = {
            let mut doc = repaired.clone();
            doc["priceBasis"] = json!("tcgplayer");
            doc
        };
        for (case, source) in [
            ("another series revision", &stale_series),
            ("another basis", &other_basis),
        ] {
            for on in [true, false] {
                assert_eq!(
                    written_backfill(on, Some(source), true, None).get(GAMES_BACKFILL_FIELD),
                    None,
                    "a series rebuilt on {case} loses the days it was raised on, and the way \
                     back to them with them: on={on}"
                );
            }
        }
    }

    #[test]
    fn a_document_too_large_for_its_record_is_left_as_it_was() {
        let defect = defect_document();
        let plan = backfill_plan(true, Some(&defect), true);
        assert!(
            plan.raise(),
            "an unmarked current series is due its other games"
        );
        // The document exactly as the raise would store it, grown by a label the length of
        // `bytes`: the field is in both documents, so one character of it is one byte.
        let grown = |bytes: usize| {
            history_document(
                &days(),
                &json!({"game:riftbound": "Riftbound", "filler": "x".repeat(bytes)}),
                NOW,
                plan.mark(Some(&defect)),
                stored_segments_revision(Some(&defect), plan.keep()),
                Some(&raise_record()),
            )
        };
        let room = GAMES_BACKFILL_MAX_BYTES - firestore_document_bytes(&grown(0));
        let snug = grown(room);
        assert_eq!(
            firestore_document_bytes(&snug),
            GAMES_BACKFILL_MAX_BYTES,
            "the gate is the largest document a raise is written into"
        );
        assert!(
            !plan.raises_too_much(firestore_document_bytes(&snug), GAMES_BACKFILL_MAX_BYTES),
            "and a document of exactly that size is raised"
        );
        let over = grown(room + 1);
        assert!(
            plan.raises_too_much(firestore_document_bytes(&over), GAMES_BACKFILL_MAX_BYTES),
            "one byte more is a document Firestore would refuse"
        );
        // Giving the raise up is the same write a recompute that could not finish makes, down
        // to the guard it is written under.
        let given_up = plan.given_up();
        assert!(!given_up.raise(), "no day is raised");
        assert!(
            given_up.keep(),
            "the stored days go back exactly as they were stored"
        );
        assert!(
            !given_up.mark(Some(&defect)),
            "no marker is earned by a repair that did not happen"
        );
        assert_eq!(
            given_up.games_backfill(Some(&raise_record()), Some(&defect)),
            None,
            "and no record is kept of days that were never changed"
        );
        assert_eq!(
            stored_segments_revision(Some(&defect), given_up.keep()),
            Some(SEGMENTS_REVISION - 1),
            "with the revision those days were written under, not the one this code is on"
        );
        assert!(
            given_up.guarded(),
            "and the write is still the guarded one, because the document is still mid-repair"
        );
        assert!(
            !plan.raises_too_much(
                firestore_document_bytes(&grown(0)),
                GAMES_BACKFILL_MAX_BYTES
            ),
            "the gate is one document's: the next seller's series is measured on its own bytes"
        );
    }
}

/// The compute half of a recompute on its own: a card book built here rather than read, a
/// wallet line of nothing, and a stored document of the shape the defect left. Nothing here
/// reaches Firestore or a database, because the compute half reaches neither.
#[cfg(test)]
mod history_compute {
    use super::*;
    use crate::state::{Clock, GamesBackfill};

    /// 2026-11-20T06:00:00Z, the instant the payload tests above price their days against.
    const NOW: i64 = 1_795_154_400_000;

    /// The four past days of every stored document below, oldest first.
    const PAST: [&str; 4] = ["2026-11-16", "2026-11-17", "2026-11-18", "2026-11-19"];

    /// A clock that never moves, so the same document computes the same way twice.
    struct Frozen;

    impl Clock for Frozen {
        fn now(&self) -> chrono::DateTime<chrono::Utc> {
            chrono::DateTime::from_timestamp_millis(NOW).expect("the clock holds an instant")
        }
    }

    /// A state with that clock and the backfill as `on` says. It carries no service account,
    /// so [`DomainState::firestore`] is an error on it, and no market read model, so a
    /// compute reads nothing but the card book it is handed.
    fn state(on: bool) -> DomainState {
        let state = DomainState::default().with_clock(Arc::new(Frozen));
        if on {
            return state.with_games_backfill(GamesBackfill::On);
        }
        state
    }

    /// Two Riftbound cards held since 2020-01-01 and priced at five apiece, and no game but
    /// that one: every frozen day is owed the game, so a raise has something to add to each.
    fn card_book() -> HistoryCardBook {
        let holding = Holding {
            key: "riftbound|1".to_string(),
            qty: 2,
            since: "2020-01-01".to_string(),
        };
        let priced = PricePoint {
            day: "2020-01-01".to_string(),
            pkn: 5.0,
        };
        let mut book: HashMap<String, Vec<PricePoint>> = HashMap::new();
        book.insert("riftbound|1".to_string(), vec![priced]);
        let mut segments = BTreeMap::new();
        segments.insert("game:riftbound".to_string(), vec![holding]);
        HistoryCardBook((
            Vec::new(),
            book,
            segments,
            BTreeMap::new(),
            GamesReport::default(),
        ))
    }

    /// The defect's own document, with a label of `filler` characters: the size of the
    /// document a raise is measured on is what the gate reads, and this is the knob that
    /// moves it. Its four past days are frozen, none of them is cut by game and its segments
    /// revision is the one before this code's, so every one of them is owed every game.
    fn defect(filler: &str) -> Json {
        let day = |date: &str| {
            json!({
                "date": date, "currencyPkn": 0, "cardsValuePkn": 40, "totalPkn": 40,
                "cardsPriced": 2, "cardsHeld": 4, "cardsKnown": true, "cardsMove": 0,
            })
        };
        json!({
            "days": [
                day("2026-11-16"),
                day("2026-11-17"),
                day("2026-11-18"),
                day("2026-11-19"),
            ],
            "priceBasis": PRICE_BASIS,
            "seriesRevision": SERIES_REVISION,
            "segmentsRevision": SEGMENTS_REVISION - 1,
            "segmentLabels": { "filler": filler },
            "updatedAt": utc_iso(NOW),
        })
    }

    /// The card value one day of `days` carries, or nothing where that day is not there.
    fn day_value(days: &[Json], date: &str) -> Json {
        days.iter()
            .find(|day| day.get("date").and_then(Json::as_str) == Some(date))
            .and_then(|day| day.get("cardsValuePkn"))
            .cloned()
            .unwrap_or(Json::Null)
    }

    #[test]
    fn a_document_too_large_for_its_raise_keeps_the_days_it_was_stored_with() {
        let state = state(true);
        let probe = compute_history_series(&state, "u-1", Some(&defect("")), card_book(), &[], NOW);
        assert_eq!(
            probe.outcome,
            HistoryOutcome::Raised,
            "an unmarked current series of four frozen days is due its other games"
        );
        let room = GAMES_BACKFILL_MAX_BYTES
            .checked_sub(firestore_document_bytes(&probe.document))
            .expect("the document a raise is measured on fits inside the limit");

        // One character more than the room is a document Firestore would refuse.
        let over = defect(&"x".repeat(room + 1));
        let given_up = compute_history_series(&state, "u-1", Some(&over), card_book(), &[], NOW);
        assert_eq!(
            given_up.outcome,
            HistoryOutcome::TooLarge,
            "the raise was given up on size, not on a game that did not answer"
        );
        assert_eq!(
            given_up.document.get("gamesCoverage"),
            None,
            "no marker is earned by a repair that did not happen"
        );
        assert_eq!(
            given_up.document.get(GAMES_BACKFILL_FIELD),
            None,
            "and no record of days that were never changed"
        );
        for date in PAST {
            assert_eq!(
                day_value(&given_up.days, date),
                json!(40),
                "every past day comes back exactly as the document stored it: {date}"
            );
        }
        // The size the gate read is the size of the document the raise would have been written
        // into, and this recompute writes a smaller one: the two must not be confused.
        assert!(
            given_up
                .raised_bytes
                .is_some_and(|bytes| bytes > GAMES_BACKFILL_MAX_BYTES),
            "the raise was measured past the limit it was given up on"
        );
        assert!(
            given_up
                .raised_bytes
                .is_some_and(|bytes| bytes > firestore_document_bytes(&given_up.document)),
            "and larger than the stored document this recompute writes instead"
        );

        // A document of exactly the room is the largest one a raise is written into, and the
        // same call on it raises.
        let snug = defect(&"x".repeat(room));
        let raised = compute_history_series(&state, "u-1", Some(&snug), card_book(), &[], NOW);
        assert_eq!(
            raised.outcome,
            HistoryOutcome::Raised,
            "one byte less is a document Firestore takes"
        );
        assert_eq!(
            raised.document.get("gamesCoverage"),
            Some(&json!(GAMES_COVERAGE)),
            "and the marker the read justified"
        );
        assert!(
            raised.document.get(GAMES_BACKFILL_FIELD).is_some(),
            "with the record of the days it raised"
        );
        for date in PAST {
            assert_eq!(
                day_value(&raised.days, date),
                json!(50),
                "each past day carries the game it was owed: {date}"
            );
        }
        assert_eq!(
            raised.raised_bytes,
            Some(firestore_document_bytes(&raised.document)),
            "where the raise was written, the measured size is the document's own"
        );
    }

    #[test]
    fn the_switch_off_raises_no_day_of_the_same_document() {
        let state = state(false);
        let computed =
            compute_history_series(&state, "u-1", Some(&defect("")), card_book(), &[], NOW);
        assert_eq!(
            computed.outcome,
            HistoryOutcome::Nothing,
            "off is the write that existed before the backfill did"
        );
        assert_eq!(
            computed.document.get("gamesCoverage"),
            None,
            "off earns no marker"
        );
        assert_eq!(
            computed.document.get(GAMES_BACKFILL_FIELD),
            None,
            "off records no raise"
        );
        for date in PAST {
            assert_eq!(
                day_value(&computed.days, date),
                json!(40),
                "and raises no day of it either: {date}"
            );
        }
    }
}
