//! `GET|POST /api/marketplace-portfolio-collections` — the seller's own named card
//! lists, and the value series of each one.
//!
//! The lists are stored in Firestore and the maths happens in
//! [`crate::domain::portfolio_collections`]; this module is the HTTP hop, the
//! catalog resolution that turns a stored `card_id` into a priceable blueprint,
//! and the one sold price book every list is valued out of.
//!
//! A card's blueprint is resolved **here**, never taken from the client: the price
//! of a slice is found by blueprint alone, so a caller that named one could price
//! its graph from a card it does not hold. A Pokémon card is resolved by the Pokémon
//! catalog; every other game by its *own* database, through the same
//! [`price_other_games`] the main series uses, with its caps and its timeouts.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::{Arc, Mutex, OnceLock};

use axum::body::Bytes;
use axum::extract::{Query, State};
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::response::Response;
use serde_json::Value as Json;

use crate::domain::portfolio_collections::{
    answer_body, apply_save, collection_days, delete_body_id, delete_collection, last_day,
    list_collections, set_blueprint, valued_collections, Book, Collection, Rows, Save,
};
use crate::domain::portfolio_history::{sold_price_book, utc_day_key_ms, SOLD_BY_BLUEPRINT_SQL};
use crate::domain::portfolio_segments::{game_of, POKEMON};
use crate::error::ApiError;
use crate::sql::{row_text, SqlParam};
use crate::state::DomainState;

use super::portfolio::{
    claim_uid, numeric_id, price_other_games, BoxFuture, GamesReport, KeepAlive, RefreshClaim,
};
use super::{json_cached, method_not_allowed, parse_body, require_claims};

/// `ApiError` is wide, so the refusals of this route travel boxed, as
/// [`crate::domain::portfolio_collections`]'s do, and [`collections_error`] answers
/// from the unboxed error.
type Result<T> = std::result::Result<T, Box<ApiError>>;

/// The CardTrader blueprint of each Pokémon public card id — the one table that
/// says which printing a `card_id` is, and the reason a client's card id is never
/// trusted as a blueprint. `marketplace_card_versions.card_id` is unique, so a card
/// answers at most one row, and a card the catalog does not know answers none.
pub const POKEMON_BLUEPRINTS_SQL: &str = "\
  select card_id::text as card_id, coalesce(blueprint_id::text, '') as blueprint_id \
  from public.marketplace_card_versions \
  where card_id = any($1::bigint[])";

/// How long both Pokémon reads of one request may take **together** — the catalog that
/// names each printing and the sold book that prices it. The other games are bounded by
/// their own window inside [`price_other_games`] and are asked *beside* these two, never
/// between them, so the whole market read of a request costs at most these eight seconds
/// plus a Firestore round trip, whatever any card server is doing. A read that runs out
/// leaves its cards held and unpriced and the answer saying so, never a request that
/// waits forever.
const POKEMON_READ_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(8);

/// How many collections valuations run at a time, **process-wide**. Nothing else bounds
/// them: the windows above stop a *read* from costing the request, and no SQL timeout
/// says anything about the arithmetic after them, which is every valued list against
/// every day of its window out of a sold book read in full — a cost one seller's reload
/// can ask for as often as they like. A slot is therefore taken **before the first read
/// of the market**, not after it: a request that finds none free answers unpriced in
/// that same moment, without having asked the market anything, instead of spending a
/// valuation's whole read on a result it was never going to use.
const MAX_CONCURRENT_VALUATIONS: usize = 4;

/// What one valuation has from the slot it took to the body it answered with — its
/// market reads **and** the arithmetic after them, on one clock rather than a window
/// each. Reads of both Pokémon halves plus the other games already cost up to eight
/// seconds, so twelve seconds measured from the arithmetic alone would still put nearly
/// twenty in front of one seller's request.
const VALUATION_DEADLINE: std::time::Duration = std::time::Duration::from_secs(12);

/// The pool those permits come from, shared by every request of the process.
static VALUATIONS: tokio::sync::Semaphore =
    tokio::sync::Semaphore::const_new(MAX_CONCURRENT_VALUATIONS);

/// How many valuations **one seller** has running. One, because the process-wide pool
/// is no defence against a single client: four overlapping requests of one seller take
/// all four slots and hold them for the full, unbounded length of their arithmetic, and
/// every other seller's prices are the prices-unavailable answer for as long as that
/// lasts. A seller who reloads, or whose dashboard fires a read beside a write, is
/// refused the second valuation in the same moment and keeps the slot of the first.
const MAX_CONCURRENT_VALUATIONS_PER_SELLER: usize = 1;

/// Sellers with a valuation running in this process. The history route keeps the same
/// kind of set for its own detached refresh and for the same reason — one client's
/// reload pattern is not a budget — but the two sets are separate, because what they
/// hold back is different work: a refresh nobody is waiting for, and a valuation a
/// request is standing in. A `OnceLock` rather than a `static` because a `HashSet` is
/// not built in a `static`; [`super::portfolio::refresh_claims`] is the same shape for
/// the same reason.
fn valuation_claims() -> &'static Mutex<HashSet<String>> {
    static CLAIMS: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    CLAIMS.get_or_init(Default::default)
}

/// The bounds above as one value, so that the code which enforces them and the test
/// that proves they are enforced are the same code. Every request uses
/// [`PROCESS_BOUNDS`]; a test hands its own pool and its own set, because what every
/// request shares belongs to the other tests answering in this process as well, and none
/// of them may empty it.
struct Bounds {
    permits: &'static tokio::sync::Semaphore,
    claims: &'static Mutex<HashSet<String>>,
    deadline: std::time::Duration,
}

/// The bounds of every real request of this process: the pool and the set the process
/// shares, and the deadline it was given.
fn process_bounds() -> Bounds {
    Bounds {
        permits: &VALUATIONS,
        claims: valuation_claims(),
        deadline: VALUATION_DEADLINE,
    }
}

/// A valuation admission of one state's own: the pool its requests take a slot from and
/// the set that records which sellers are already being valued. Both are `&'static`
/// because the admission outlives the request that bought it — a game read a valuation
/// spawned keeps a clone through [`KeepAlive`] — so a state that wants its own owns it for
/// as long as the process lives, which is exactly as long as any state that holds it.
///
/// A state that installs one asks nothing of the two the whole process shares. That is the
/// seam a test of the answered body uses: the shared pool is what every other request of
/// the same binary is contending for, and a seller two requests name is admitted by one of
/// them and refused by the other, so whether a body carries prices comes down to which test
/// is running beside it. Production installs nothing and keeps the shared admission.
pub struct ValuationBudget {
    permits: &'static tokio::sync::Semaphore,
    claims: &'static Mutex<HashSet<String>>,
}

impl ValuationBudget {
    /// A pool of `slots` valuation slots and a seller set of its own.
    fn new(slots: usize) -> Self {
        ValuationBudget {
            permits: Box::leak(Box::new(tokio::sync::Semaphore::const_new(slots))),
            claims: Box::leak(Box::new(Mutex::new(HashSet::new()))),
        }
    }

    /// The bounds a request of this budget answers under: its own pool and set, with the
    /// deadline every valuation of this crate is given.
    fn bounds(&'static self) -> Bounds {
        Bounds {
            permits: self.permits,
            claims: self.claims,
            deadline: VALUATION_DEADLINE,
        }
    }
}

/// A valuation admission sized like the process one, owned by whoever asks: kept for as
/// long as the process lives, because the admission outlives the request that bought it.
pub fn private_valuations() -> &'static ValuationBudget {
    Box::leak(Box::new(ValuationBudget::new(MAX_CONCURRENT_VALUATIONS)))
}

/// The bounds this request answers under: the admission the state was given, or the one the
/// process shares when the state was given none.
fn bounds_for(state: &DomainState) -> Bounds {
    state
        .valuation_budget()
        .map_or_else(process_bounds, ValuationBudget::bounds)
}

/// What admission to a valuation buys, and what it holds for as long as the valuation is
/// work rather than waiting: one permit of the process-wide pool, and this seller's claim
/// on running one at all. Neither is read by anything — they are here to be dropped,
/// together, when the arithmetic the task was handed ends, and on every other way out of
/// [`priced`]: the answer, the deadline, and a panic unwinding through either.
///
/// It is owned through an `Arc`, because the valuation is not the only thing that owes
/// this: every game read it spawned holds a clone through [`KeepAlive`] until the runtime
/// destroys that read, so the guards return when the owner *and* its readers are gone
/// rather than when the owner stopped waiting.
///
/// The order of the two fields is the order they are given back, and the claim goes
/// first: fields drop in declaration order, so the seller that is no longer claimed is
/// decided before the slot a waiting request is watching for becomes free. The other way
/// round, a request that woke on the returning permit could look up a claim of the
/// valuation that had just ended and answer prices-unavailable for one poll too many.
struct Admission<'a> {
    _claim: RefreshClaim<'a>,
    _permit: tokio::sync::SemaphorePermit<'a>,
}

/// A `?action=` that is not one of the two writes, or a write attempted with the
/// wrong method: the contract has no third verb.
fn unknown_action_error() -> Box<ApiError> {
    Box::new(
        ApiError::bad_request(
            "Collections are written by POST with ?action=save or ?action=delete.",
        )
        .with_code("unknown_action"),
    )
}

/// The body of a write, read strictly. [`super::parse_body`] is the lenient
/// `req.body || {}` of the Node handlers, which turns a body that cannot be read into
/// an empty one — so `{"name":` answered `collection_name_required` and a delete
/// answered 404, both claiming to have understood a request that said nothing. The
/// rest of this API refuses that input with the runtime's own words before a route
/// ever runs, and a path that is not body-validated refuses it here.
///
/// An absent body — blank bytes, or the whitespace the runtime trims to nothing — is
/// not malformed input: it is the empty object, which each write refuses for what it
/// then is, a save with no name and a delete that names no list.
fn write_body(body: &Bytes) -> Result<Json> {
    if body.iter().all(u8::is_ascii_whitespace) {
        return Ok(parse_body(body));
    }
    let parsed: Json = serde_json::from_slice(body).map_err(|_| Box::new(invalid_body_error()))?;
    if !parsed.is_object() {
        return Err(Box::new(invalid_body_error()));
    }
    Ok(parsed)
}

/// The 400 every other hop of this API answers an unreadable body with, in the same
/// body: no `code`, because the request died before this route had an opinion about
/// collections.
fn invalid_body_error() -> ApiError {
    ApiError::bad_request("Invalid JSON request body.")
}

/// The identity a list belongs to. A verified token without a `uid` addresses no
/// seller, and storing a list under the empty string would hand it to the next such
/// token to find.
fn owner_uid(uid: &str) -> Result<&str> {
    if uid.is_empty() {
        return Err(Box::new(ApiError::unauthorized("Your account has no id.")));
    }
    Ok(uid)
}

/// `card_id → blueprint_id` as the Pokémon catalog answered [`POKEMON_BLUEPRINTS_SQL`].
fn pokemon_blueprints(found: &[Json]) -> HashMap<String, String> {
    found
        .iter()
        .map(|row| (row_text(row, "card_id"), row_text(row, "blueprint_id")))
        .collect()
}

/// Write each Pokémon row's resolved blueprint onto it. A card the catalog does not
/// know — or a lookup that failed, which leaves an empty map — keeps an empty
/// blueprint, and a row with no blueprint is held and unpriced rather than priced
/// off another card's sales.
///
/// Only Pokémon rows are touched: a card of another game keeps the empty blueprint
/// it was built with until its own database confirms one, so it can never borrow a
/// Pokémon price through a colliding public id.
fn apply_pokemon_blueprints(rows: &mut [Json], by_card: &HashMap<String, String>) {
    for row in rows.iter_mut() {
        if game_of(row) != POKEMON {
            continue;
        }
        let blueprint = by_card
            .get(&row_text(row, "card_id"))
            .map(String::as_str)
            .unwrap_or("");
        set_blueprint(row, blueprint);
    }
}

/// The public card ids to ask the Pokémon catalog about: one pass for every row of
/// that game, whether or not several collections hold the same card.
fn pokemon_card_ids(rows: &[Json]) -> Vec<i64> {
    rows.iter()
        .filter(|row| game_of(row) == POKEMON)
        .filter_map(|row| numeric_id(&row_text(row, "card_id")))
        .collect::<BTreeSet<i64>>()
        .into_iter()
        .collect()
}

/// The market this route prices from: the two Pokémon reads, and beside them every
/// other game's own database.
///
/// The seam exists for the same reason [`super::portfolio::GamePriceSource`] does —
/// see [`price_other_games`] — but it buys something here that no socket could:
/// whether one game's slowness spends the Pokémon window is a fact about *this*
/// schedule, and a test that waits on real seconds cannot tell it apart from a loaded
/// machine. The market of a test spends virtual seconds on a paused clock and the
/// window is measured exactly.
pub(crate) trait Market: Send + Sync {
    /// Is there a marketplace database to price Pokémon from at all? A deployment
    /// without one has no price read to attempt, which the answer reports as
    /// [`SERIES_ERROR`] rather than as a graph of nothing.
    fn is_configured(&self) -> bool;

    /// `card_id → blueprint_id` for these Pokémon public ids.
    fn pokemon_blueprints(
        &self,
        card_ids: Vec<i64>,
    ) -> BoxFuture<'_, std::result::Result<HashMap<String, String>, String>>;

    /// The sold rows of these Pokémon blueprints.
    fn pokemon_sold(
        &self,
        blueprints: Vec<i64>,
    ) -> BoxFuture<'_, std::result::Result<Vec<Json>, String>>;

    /// Every game but Pokémon, out of its own database: its catalog corrects its
    /// rows' blueprints in place and its sold medians are added to `sold`. What it
    /// answers with is the report [`price_other_games`] gives the main series — how
    /// each game ended, not an error — because "held and unpriced" covers two very
    /// different facts: a game this platform never prices, and a read that failed
    /// this time. Only the second makes this answer the prices-unavailable one.
    ///
    /// `keep_alive` is what every read this hop starts holds until that read's own future
    /// is destroyed: the valuation hands down its admission, so its slot and its seller's
    /// claim are given back when the last reader is gone rather than when the call was
    /// dropped and an abort merely requested.
    fn other_games<'a>(
        &'a self,
        rows: &'a mut Vec<Json>,
        sold: &'a mut Vec<Json>,
        keep_alive: KeepAlive,
    ) -> BoxFuture<'a, GamesReport>;
}

/// The real market: the marketplace pool of this state for Pokémon, the per-game
/// pools for the rest.
struct DatabaseMarket<'a> {
    state: &'a DomainState,
}

impl DatabaseMarket<'_> {
    /// The pool, or the reason this deployment has none, as the market's own error.
    fn pool(&self) -> std::result::Result<crate::sql::MarketplaceDb, String> {
        self.state
            .marketplace_db()
            .map_err(|error| error.message().to_string())
    }
}

impl Market for DatabaseMarket<'_> {
    fn is_configured(&self) -> bool {
        self.state.marketplace_db().is_ok()
    }

    fn pokemon_blueprints(
        &self,
        card_ids: Vec<i64>,
    ) -> BoxFuture<'_, std::result::Result<HashMap<String, String>, String>> {
        Box::pin(async move {
            let found = self
                .pool()?
                .query_json(POKEMON_BLUEPRINTS_SQL, &[SqlParam::IntArray(card_ids)])
                .await
                .map_err(|error| error.to_string())?;
            Ok(pokemon_blueprints(&found))
        })
    }

    fn pokemon_sold(
        &self,
        blueprints: Vec<i64>,
    ) -> BoxFuture<'_, std::result::Result<Vec<Json>, String>> {
        Box::pin(async move {
            self.pool()?
                .query_json(SOLD_BY_BLUEPRINT_SQL, &[SqlParam::IntArray(blueprints)])
                .await
                .map_err(|error| error.to_string())
        })
    }

    fn other_games<'a>(
        &'a self,
        rows: &'a mut Vec<Json>,
        sold: &'a mut Vec<Json>,
        keep_alive: KeepAlive,
    ) -> BoxFuture<'a, GamesReport> {
        Box::pin(async move { price_other_games(self.state, rows, sold, keep_alive).await })
    }
}

/// The sold rows of this seller's cards, and the blueprints its rows are now priced
/// by.
///
/// This is the whole market read of a request: the Pokémon catalog pass and the sold
/// book that prices it, with every other game's own database through
/// [`price_other_games`] beside both — the same three steps as the main series, run
/// against each other. [`pokemon_card_ids`] is what decides whether the Pokémon half
/// happens at all: a list of another game's cards asks neither of its queries. [`POKEMON_READ_TIMEOUT`] bounds the two Pokémon queries
/// together and the other games share their own window, so the wait this route can
/// add to a request is eight seconds whatever the market is doing. The rows are
/// returned as they were read: dropping the outliers and keying them into a book is
/// arithmetic over everything the seller sold, and the answer does it on the blocking
/// pool with the series.
///
/// A read that fails leaves its cards **held and unpriced** rather than failing the
/// request: the lists themselves are Firestore data, and a graph that cannot price a
/// card still shows the card. What it cannot do is pretend the series it then draws
/// is the seller's worth, so a failed read is reported to the answer as well as the
/// log.
///
/// The other games report themselves the way the main series reads them, through
/// [`price_other_games`], and their report is what decides whether their half of that
/// rule applies: a game whose read **failed** this time is a missing piece of the
/// valuation, so the answer is the prices-unavailable one, while a game this platform
/// never prices — no database configured for it, no sold table in the one it has, or
/// one of the games past the cap that keeps one request from opening a hundred pools —
/// is a card with no price on Pokoin and nothing wrong with this request. The lists
/// then answer with their items held and unpriced, exactly as a Pokémon card the
/// catalog does not name a blueprint for.
async fn read_collection_book(
    market: &impl Market,
    rows: &mut Rows,
    keep_alive: KeepAlive,
) -> PriceRead {
    if rows.rows().is_empty() {
        return PriceRead::complete(Vec::new());
    }
    let ids = pokemon_card_ids(rows.rows());
    // No Pokémon card among them means no Pokémon query of any kind, and that is not
    // merely the empty round trip saved: a deployment whose Pokémon pool is down or
    // unconfigured has nothing to fail here, and a Riftbound seller must not be told
    // their series is missing because a database they never use was unwell.
    if ids.is_empty() {
        let mut sold = Vec::new();
        let games = market
            .other_games(rows.rows_mut(), &mut sold, keep_alive)
            .await;
        return PriceRead {
            sold,
            unavailable: !games.complete(),
        };
    }
    if !market.is_configured() {
        tracing::warn!("portfolio collections have no marketplace database to price from");
        return PriceRead::unavailable();
    }
    let deadline = tokio::time::Instant::now() + POKEMON_READ_TIMEOUT;
    let mut sold: Vec<Json> = Vec::new();

    // The two Pokémon reads back to back on one window, and the other games beside
    // them on their own. The halves share nothing to write: the sold query is asked
    // for the blueprints this window's own catalog named, and a game corrects only the
    // rows of its own game. Asked in sequence instead — or with the second Pokémon
    // read waiting on the games the way a join that finishes both does — a game that
    // spent its whole window took part of the Pokémon one with it and expired a market
    // that had answered in time.
    let pokemon = async {
        let by_card = match tokio::time::timeout_at(deadline, market.pokemon_blueprints(ids)).await
        {
            Ok(Ok(found)) => found,
            Ok(Err(error)) => {
                tracing::warn!(
                    %error,
                    "collection blueprints are unavailable; those cards stay unpriced"
                );
                return (HashMap::new(), Vec::new(), true);
            }
            Err(_elapsed) => {
                tracing::warn!("collection blueprints timed out; those cards stay unpriced");
                return (HashMap::new(), Vec::new(), true);
            }
        };
        // The blueprints the catalog named, not the ones the rows will carry once the
        // games have had them: a Riftbound blueprint id has no business in a Pokémon
        // sold query.
        let blueprints = by_card
            .values()
            .filter_map(|blueprint| numeric_id(blueprint))
            .collect::<BTreeSet<i64>>();
        let read = if blueprints.is_empty() {
            Ok(Ok(Vec::new()))
        } else {
            tokio::time::timeout_at(
                deadline,
                market.pokemon_sold(blueprints.into_iter().collect()),
            )
            .await
        };
        match read {
            Ok(Ok(found)) => (by_card, found, false),
            Ok(Err(error)) => {
                tracing::warn!(
                    %error,
                    "collection sold prices are unavailable; those cards stay unpriced"
                );
                (by_card, Vec::new(), true)
            }
            Err(_elapsed) => {
                tracing::warn!("collection sold prices timed out; those cards stay unpriced");
                (by_card, Vec::new(), true)
            }
        }
    };
    let ((by_card, pokemon_sold, unavailable), games) = tokio::join!(
        pokemon,
        market.other_games(rows.rows_mut(), &mut sold, keep_alive)
    );
    apply_pokemon_blueprints(rows.rows_mut(), &by_card);
    sold.extend(pokemon_sold);
    PriceRead {
        sold,
        unavailable: unavailable || !games.complete(),
    }
}

/// The sold rows this answer is priced out of, and whether all of the market read
/// arrived. The rows are handed over unfiltered on purpose: the outlier filter and
/// the book are the first thing the blocking hop does with them, so a seller with
/// hundreds of sales is not the reason an I/O thread is busy.
pub struct PriceRead {
    pub sold: Vec<Json>,
    /// A read this answer needed did not happen — no market database, a query that
    /// failed, or one that ran out its window. There is then no series to draw *and*
    /// no price to show, whatever part of the market did answer: [`price_body`] is
    /// what makes that true, and the answer carries [`SERIES_ERROR`] beside the lists.
    pub unavailable: bool,
}

impl PriceRead {
    fn complete(sold: Vec<Json>) -> Self {
        Self {
            sold,
            unavailable: false,
        }
    }

    fn unavailable() -> Self {
        Self {
            sold: Vec::new(),
            unavailable: true,
        }
    }
}

/// The `seriesError` value of an answer whose price reads did not happen. The request
/// is still a 200: the seller's lists are Firestore data, and a market outage is not a
/// reason to tell them their collection is gone.
pub const SERIES_ERROR: &str = "prices_unavailable";

/// The body of an answer, from the rows the read left behind and what it brought back.
///
/// A market that did not answer prices **nothing**, not the part of it that did. The
/// other games fill their own sold rows beside a Pokémon read that failed, and a book
/// out of those would give a Riftbound card its `pricePkn` while the answer says there
/// is no series to draw: a number beside `seriesError` is a number the client is
/// simultaneously told not to trust. So the book is empty too, every item comes back
/// unpriced, and the one thing the answer is confident about is the seller's own lists.
fn price_body(
    rows: &Rows,
    sold: &[Json],
    collections: &[Collection],
    today: &str,
    unavailable: bool,
    saved: Option<&str>,
) -> Json {
    let book = if unavailable {
        Book::new()
    } else {
        sold_price_book(sold)
    };
    let days = if unavailable {
        Vec::new()
    } else {
        collection_days(rows, &book, today)
    };
    let day = last_day(&days, today);
    let mut body = answer_body(collections, rows, &book, &days, &day, saved);
    if unavailable {
        body["seriesError"] = Json::from(SERIES_ERROR);
    }
    body
}

/// Everything the answer's maths needs, shared rather than moved: the blocking task
/// and the request that handed the work over both need to read it, and a seller's sold
/// rows are the largest thing in this body — neither of them copies them.
#[derive(Clone)]
struct Priced {
    rows: Arc<Rows>,
    sold: Arc<Vec<Json>>,
    collections: Arc<Vec<Collection>>,
    saved: Arc<Option<String>>,
    today: Arc<String>,
    unavailable: bool,
}

impl Priced {
    fn body(&self) -> Json {
        price_body(
            &self.rows,
            &self.sold,
            &self.collections,
            &self.today,
            self.unavailable,
            self.saved.as_deref(),
        )
    }

    /// The same answer with no market behind it: the seller's lists, nothing priced.
    /// This is what a read that did not happen answers with, and what an answer whose
    /// own arithmetic died falls back to, because those two are the same failure as
    /// far as the seller is concerned.
    fn without_prices(&self) -> Self {
        Self {
            sold: Arc::new(Vec::new()),
            unavailable: true,
            ..self.clone()
        }
    }
}

/// The arithmetic of one answer on the blocking pool, with what admitted the valuation
/// travelling into the task as the shared owner of it. The guards come back when this
/// ends — or, if a game read of the same valuation was still being destroyed, when that
/// reader's future was.
///
/// A valuation that ran past its deadline stopped *waiting*, not *working*: [priced]
/// hands this permit over and lets the task run on beside the request it was made for,
/// because a pool that gave its permit back at the deadline would let every timed-out
/// request start that same computation again, and the limit would be a limit on the
/// waiting rather than on the work.
///
/// A panic here is arithmetic dying over data this request already holds, and the
/// seller's lists *are* that data: what is lost is the series, which is exactly what a
/// market that did not answer loses. So the answer is the same one — 200, the lists, no
/// series, the reason beside them — and never a 500 that would tell a seller their save
/// had failed after it had already committed. The `JoinError` is still logged as an
/// error: this is a bug in this crate, not an outage, and it has to be findable.
async fn compute(
    admission: Arc<Admission<'static>>,
    maths: impl FnOnce() -> Json + Send + 'static,
    fallback: impl FnOnce() -> Json,
) -> Json {
    let computation = tokio::task::spawn_blocking(move || {
        let _admission = admission;
        maths()
    });
    match computation.await {
        Ok(body) => body,
        // The task died of a panic, or of its thread pool shutting down.
        Err(error) => {
            tracing::error!(
                %error,
                "the portfolio collections series could not be computed; the lists answer without it"
            );
            fallback()
        }
    }
}

/// The answer of a valuation that did not run: the seller's lists, every card unpriced,
/// no series, the reason beside them, and the id of a write that committed. It is the
/// body of [`Priced::without_prices`] out of the data the request already had in hand
/// and **nothing else** — which is what lets a request that found no slot answer it
/// without having read a market, and a save that committed still be a 200 with its own
/// id after the market it asked for prices refused to admit it.
fn unpriced_answer(today: &str, collections: &[Collection], saved: Option<&str>) -> Response {
    let valued = valued_collections(collections);
    let priced = Priced {
        rows: Arc::new(Rows::new(valued)),
        sold: Arc::new(Vec::new()),
        collections: Arc::new(valued.to_vec()),
        saved: Arc::new(saved.map(str::to_string)),
        today: Arc::new(today.to_string()),
        unavailable: true,
    };
    json_cached(StatusCode::OK, priced.body(), "private, no-store")
}

/// The admitted half of [`priced`]: the whole market read, then the arithmetic the
/// caller hands in over what that read brought back.
///
/// That arithmetic is a parameter rather than a call to [`Priced::body`] because the
/// second half of a valuation is the half nothing else in this file can lengthen on
/// purpose: a paused clock has no effect on computation, and a test that wants to be
/// inside the arithmetic when its twelve seconds are up has to be given the arithmetic
/// to be inside. Production passes [`Priced::body`] and gets exactly what it got before.
async fn valuation(
    market: &impl Market,
    today: &str,
    admission: Arc<Admission<'static>>,
    collections: &[Collection],
    saved: Option<&str>,
    arithmetic: impl FnOnce(Priced) -> Json + Send + 'static,
) -> Response {
    let valued = valued_collections(collections);
    let mut rows = Rows::new(valued);
    // The slot and the seller's claim are held across these reads and handed into the
    // arithmetic with them: they pay for the valuation as a whole. A deadline that fires
    // in here drops this future — and it hands the same guard to every game read it
    // started, so the guards come back only when those futures are destroyed as well
    // (`the_slot_and_the_claim_come_back_when_the_last_reader_is_gone`), not when the
    // abort was merely requested (`the_deadline_ends_the_game_reads_before_it_gives_the_slot_back`).
    let read = read_collection_book(market, &mut rows, KeepAlive::of(&admission)).await;
    let priced = Priced {
        rows: Arc::new(rows),
        sold: Arc::new(read.sold),
        collections: Arc::new(valued.to_vec()),
        saved: Arc::new(saved.map(str::to_string)),
        today: Arc::new(today.to_string()),
        unavailable: read.unavailable,
    };
    let task = priced.clone();
    let body = compute(
        admission,
        move || arithmetic(task),
        move || priced.without_prices().body(),
    )
    .await;
    json_cached(StatusCode::OK, body, "private, no-store")
}

/// One valuation, bounded: admission first, then [`valuation`] under a deadline that
/// runs from the moment of that admission over the reads and the arithmetic together.
///
/// The order is the point, and it is the same for both bounds. A market read costs the
/// market the same whoever asks for it, and it is the arithmetic that costs this process;
/// a request that read the market first and only then looked for a free slot had already
/// spent somebody else's database time on a valuation it was not going to run, and still
/// queued its arithmetic behind the four it was told not to start. So a request that finds
/// its seller already valuing, or finds no slot, answers [`unpriced_answer`] in the same
/// poll it was called in, having asked the market nothing — and a request that gets both
/// cannot cost more than `deadline` for its two halves together.
///
/// Neither bound, and no failure inside either, changes what the seller is told about a
/// write: `saved` is carried into the fallback body because a list that committed is a
/// list the seller has, whatever the prices of the market that refused to value it
/// happen to say.
async fn priced(
    market: &impl Market,
    bounds: &Bounds,
    today: &str,
    uid: &str,
    collections: &[Collection],
    saved: Option<&str>,
) -> Response {
    priced_arithmetic(market, bounds, today, uid, collections, saved, |task| {
        task.body()
    })
    .await
}

/// [`priced`] with the arithmetic of the valuation handed to it rather than taken from
/// the seller's book. What production hands is [`Priced::body`], and what a test hands is
/// a computation it can watch: the deadline is one budget over the reads and this half
/// together, and the only way to be inside the second of them when it fires is to be
/// given the second of them to be inside.
async fn priced_arithmetic(
    market: &impl Market,
    bounds: &Bounds,
    today: &str,
    uid: &str,
    collections: &[Collection],
    saved: Option<&str>,
    arithmetic: impl FnOnce(Priced) -> Json + Send + 'static,
) -> Response {
    // One valuation per seller, asked for before the slot and before the first read:
    // whoever is already valuing for this uid is holding a slot for the length of their
    // own work, and a second valuation beside it is that work again. `Drop` is what
    // gives the claim back — the answer, the deadline, and a panic on the way to either
    // — and this is the shared owner of it: the arithmetic on the blocking pool and every
    // game read the valuation started each hold a clone, so a valuation that ran past its
    // deadline keeps its seller out of a second one beside it until that arithmetic ends
    // and until the runtime has destroyed the readers it aborted.
    let Some(claim) = claim_uid(bounds.claims, uid) else {
        tracing::warn!(
            per_seller = MAX_CONCURRENT_VALUATIONS_PER_SELLER,
            "this seller already has a portfolio collections valuation running; this one answers unpriced"
        );
        return unpriced_answer(today, collections, saved);
    };
    let Ok(permit) = bounds.permits.try_acquire() else {
        tracing::warn!(
            slots = MAX_CONCURRENT_VALUATIONS,
            "every portfolio collections valuation slot is busy; this one answers unpriced"
        );
        return unpriced_answer(today, collections, saved);
    };
    let admission = Arc::new(Admission {
        _claim: claim,
        _permit: permit,
    });
    match tokio::time::timeout(
        bounds.deadline,
        valuation(market, today, admission, collections, saved, arithmetic),
    )
    .await
    {
        Ok(response) => response,
        Err(_elapsed) => {
            tracing::error!(
                seconds = bounds.deadline.as_secs(),
                "the portfolio collections valuation ran past its deadline; the lists answer without prices"
            );
            unpriced_answer(today, collections, saved)
        }
    }
}

/// The answer of every method of this route: the seller's lists, each card priced
/// as of the last day of its series, and the series of every list. The lists are the
/// ones the caller read — or, after a write, the ones its own transaction read with
/// the write applied — because a store that fails after a committed write must not
/// turn a 200 into an error. At most
/// [`MAX_COLLECTIONS`](crate::domain::portfolio_collections::MAX_COLLECTIONS) of
/// them are valued and named: a read hands over more so the write check can count
/// everything, and the newest past that ceiling are dropped rather than priced.
///
/// The maths — the price book out of the sold rows, then every list against every day
/// of the window — is parked on the blocking pool: it is pure arithmetic over data
/// already in hand, and a seller with the full allowance of lists and cards would
/// otherwise hold an I/O thread through it. That hop cannot fail the request either,
/// which is why this returns a response rather than a [`Result`]: everything it needs
/// to answer is already in hand, and the only thing left to lose is the series.
async fn answer(
    state: &DomainState,
    uid: &str,
    collections: &[Collection],
    saved: Option<&str>,
) -> Response {
    let today = utc_day_key_ms(state.clock().now().timestamp_millis());
    let bounds = bounds_for(state);
    priced(
        &DatabaseMarket { state },
        &bounds,
        &today,
        uid,
        collections,
        saved,
    )
    .await
}

async fn collections_inner(
    state: &DomainState,
    method: &Method,
    query: &HashMap<String, String>,
    headers: &HeaderMap,
    body: &Bytes,
) -> Result<Response> {
    let claims = require_claims(state, headers).await?;
    let uid = owner_uid(&claims.uid)?;
    let firestore = state.firestore()?;
    let action = query.get("action").map(String::as_str).unwrap_or("");
    // Only a POST writes, and only these two actions do; a read — HEAD included,
    // which axum routes to the GET handler as the history route does — carries no
    // action at all. A write answers from the state its transaction read, so the
    // list the seller just stored is in the answer without a second read of the
    // store after the commit.
    let (collections, saved) = match (method.as_str(), action) {
        ("GET" | "HEAD", "") => (list_collections(&firestore, uid).await?, None),
        ("POST", "save") => {
            let save = Save::from_body(&write_body(body)?)?;
            let (collections, id) = apply_save(
                &firestore,
                uid,
                &save,
                state.clock().now().timestamp_millis(),
            )
            .await?;
            (collections, Some(id))
        }
        ("POST", "delete") => {
            let id = delete_body_id(&write_body(body)?)?;
            (delete_collection(&firestore, uid, &id).await?, None)
        }
        _ => return Err(unknown_action_error()),
    };
    Ok(answer(state, uid, &collections, saved.as_deref()).await)
}

/// `GET /api/marketplace-portfolio-collections` reads; `POST ?action=save` and
/// `POST ?action=delete` write. All three answer the same body.
pub async fn marketplace_portfolio_collections(
    State(state): State<DomainState>,
    method: Method,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
    body: Bytes,
) -> Response {
    match collections_inner(&state, &method, &query, &headers, &body).await {
        Ok(response) => response,
        Err(error) => collections_error(*error),
    }
}

/// The `{ error, code }` body of the crate, `private, no-store` like every other
/// answer of this route: these are the seller's own lists and their worth.
fn collections_error(error: ApiError) -> Response {
    let reported = error.status();
    if reported.is_server_error() {
        tracing::error!(%error, "marketplace-portfolio-collections failed");
    }
    let status = if reported.is_client_error() || reported.is_server_error() {
        reported
    } else {
        StatusCode::INTERNAL_SERVER_ERROR
    };
    json_cached(status, error.body(), "private, no-store")
}

/// `Allow: GET, POST` — what every other method of this path gets, `OPTIONS`
/// included, the way the history route answers its own fallback.
pub async fn portfolio_collections_other() -> Response {
    let mut response = method_not_allowed("GET, POST");
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    response
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::portfolio_collections::{collections_json, Collection, Item};
    use crate::domain::portfolio_history::holding_slices;
    use crate::handlers::portfolio::{
        price_other_games_from, GamePricing, KeepAlive, WatchedGames,
    };
    use serde_json::json;

    fn item(value: Json) -> Item {
        Item::from_input(&value, 0).unwrap()
    }

    /// The rows of one collection holding a Pokémon card and a Riftbound card of
    /// the same public card id — the collision the games' catalogs are read apart.
    fn two_games_one_id_each() -> Vec<Json> {
        Rows::new(&[Collection {
            id: "a1".into(),
            name: "Vault".into(),
            items: vec![
                item(json!({ "cardId": "11" })),
                item(json!({ "cardId": "11", "game": "riftbound" })),
            ],
            created_at: String::new(),
            updated_at: String::new(),
        }])
        .rows()
        .to_vec()
    }

    #[test]
    fn a_blueprint_is_written_only_on_the_game_it_came_from() {
        let mut item_rows = two_games_one_id_each();
        let by_card = pokemon_blueprints(&[json!({ "card_id": "11", "blueprint_id": "500" })]);
        apply_pokemon_blueprints(&mut item_rows, &by_card);
        assert_eq!(item_rows[0]["blueprint_id"], json!("500"));
        assert_eq!(
            item_rows[1]["blueprint_id"],
            json!(""),
            "a Riftbound card never takes the Pokémon blueprint of its id"
        );
        assert_eq!(
            pokemon_card_ids(&item_rows),
            vec![11],
            "the catalog is asked once per card, not once per row"
        );
    }

    #[test]
    fn an_unresolved_card_is_held_under_a_key_that_prices_nothing() {
        // An empty map is what a failed or empty catalog read leaves behind. Every
        // row is still a holding — under a key no sold price can be filed for it
        // with, which is how it comes back held and unpriced rather than missing.
        let mut item_rows = two_games_one_id_each();
        apply_pokemon_blueprints(&mut item_rows, &HashMap::new());
        let keys: Vec<String> = holding_slices(&item_rows)
            .into_iter()
            .map(|holding| holding.key)
            .collect();
        assert_eq!(keys.len(), 2, "both cards are still held");
        for key in keys {
            assert!(
                key.starts_with("unpriced|"),
                "a card with no blueprint files no price: {key}"
            );
        }
    }

    /// The resolution of point 17's weak test, run through the function the route
    /// actually calls: the catalog answered one card of this list and not the other,
    /// and the Riftbound card of a resolved public id is not in its answer at all.
    /// What the three cards then do — in the series and in the list — is the claim
    /// that used to be made by a test that wrote the blueprints out by hand.
    #[test]
    fn the_catalogs_answer_prices_the_series_and_nothing_else() {
        let collections = vec![Collection {
            id: "a1".into(),
            name: "Vault".into(),
            items: vec![
                item(json!({ "cardId": "11" })),
                item(json!({ "cardId": "12" })),
                item(json!({ "cardId": "11", "game": "riftbound" })),
            ],
            created_at: String::new(),
            updated_at: String::new(),
        }];
        let mut rows = Rows::new(&collections);
        let by_card = pokemon_blueprints(&[json!({ "card_id": "11", "blueprint_id": "500" })]);
        apply_pokemon_blueprints(rows.rows_mut(), &by_card);
        let book = sold_price_book(&[json!({
            "game": "pokemon",
            "card_id": "11",
            "blueprint_id": "500",
            "condition": "NM",
            "language": "en",
            "reverse": false,
            "first_edition": false,
            "graded": false,
            "observed_day": "2026-10-04",
            "median_pkn": 30.0,
        })]);

        let days = collection_days(&rows, &book, "2026-10-05");
        assert_eq!(
            days[0]["segments"]["collection:a1"],
            json!([30, 1, 3]),
            "the two cards no catalog named are held beside the one that prices: {days:?}"
        );

        let answered = collections_json(&collections, &rows, &book, "2026-10-05");
        let items = answered[0]["items"].as_array().cloned().unwrap_or_default();
        assert_eq!(items.len(), 3, "{answered:?}");
        assert_eq!(items[0]["pricePkn"], json!(30));
        assert_eq!(
            items[1]["pricePkn"],
            Json::Null,
            "a card the catalog does not know is unpriced, not free"
        );
        assert_eq!(
            items[2]["pricePkn"],
            Json::Null,
            "and a Riftbound card never takes the Pokémon price of its colliding id"
        );
        assert_eq!(
            pokemon_card_ids(rows.rows()),
            vec![11, 12],
            "the Pokémon catalog is asked for both of its cards and not for the third"
        );
    }

    /// A market that spends virtual time and answers what the test says, so a window
    /// is measured exactly instead of bounded from two sides. `None` is a read that
    /// fails; the durations are what each of its three parts costs.
    struct FakeMarket {
        /// Is there a marketplace database to price Pokémon from at all?
        configured: bool,
        blueprints: std::time::Duration,
        found: Option<HashMap<String, String>>,
        sold: std::time::Duration,
        sold_rows: Option<Vec<Json>>,
        /// What the other games take between them, which is the work of their own
        /// window and none of this route's.
        games: std::time::Duration,
    }

    impl Market for FakeMarket {
        fn is_configured(&self) -> bool {
            self.configured
        }

        fn pokemon_blueprints(
            &self,
            _card_ids: Vec<i64>,
        ) -> BoxFuture<'_, std::result::Result<HashMap<String, String>, String>> {
            let (spent, found) = (self.blueprints, self.found.clone());
            Box::pin(async move {
                tokio::time::sleep(spent).await;
                found.ok_or_else(|| "the catalog did not answer".to_string())
            })
        }

        fn pokemon_sold(
            &self,
            _blueprints: Vec<i64>,
        ) -> BoxFuture<'_, std::result::Result<Vec<Json>, String>> {
            let (spent, rows) = (self.sold, self.sold_rows.clone());
            Box::pin(async move {
                tokio::time::sleep(spent).await;
                rows.ok_or_else(|| "the sold book did not answer".to_string())
            })
        }

        /// Every non-Pokémon row of these rows names one blueprint of its own and
        /// brings one sale with it, which is what the real games' catalogs answer.
        /// Every game it is handed it therefore records as priced: recording one as
        /// failed while still pricing it would make the report a second, contradicting
        /// account of what this fake did.
        fn other_games<'a>(
            &'a self,
            rows: &'a mut Vec<Json>,
            sold: &'a mut Vec<Json>,
            _keep_alive: KeepAlive,
        ) -> BoxFuture<'a, GamesReport> {
            let spent = self.games;
            Box::pin(async move {
                tokio::time::sleep(spent).await;
                let mut report = GamesReport::default();
                for row in rows.iter_mut() {
                    if game_of(row) != POKEMON {
                        set_blueprint(row, "1777");
                        report.record(&game_of(row), GamePricing::Priced);
                    }
                }
                sold.push(json!({
                    "game": "riftbound",
                    "blueprint_id": "1777",
                    "condition": "NM",
                    "language": "en",
                    "reverse": false,
                    "first_edition": false,
                    "graded": false,
                    "observed_day": "2026-10-04",
                    "median_pkn": 40.0,
                }));
                report
            })
        }
    }

    /// One list holding a Pokémon card and a Riftbound card of the same public id.
    fn a_pokemon_and_a_riftbound() -> Vec<Collection> {
        vec![Collection {
            id: "a1".into(),
            name: "Vault".into(),
            items: vec![
                item(json!({ "cardId": "11" })),
                item(json!({ "cardId": "11", "game": "riftbound" })),
            ],
            created_at: String::new(),
            updated_at: String::new(),
        }]
    }

    /// The catalog that says card 11 is blueprint 500.
    fn catalog_naming_11() -> Option<HashMap<String, String>> {
        Some(
            [("11".to_string(), "500".to_string())]
                .into_iter()
                .collect(),
        )
    }

    /// One sold print of a blueprint, in the shape of the sold query's answer.
    fn sold_row(blueprint: &str, median: f64) -> Json {
        json!({
            "game": "pokemon", "card_id": "11", "blueprint_id": blueprint,
            "condition": "NM", "language": "en", "reverse": false,
            "first_edition": false, "graded": false,
            "observed_day": "2026-10-04", "median_pkn": median,
        })
    }

    #[tokio::test(start_paused = true)]
    async fn a_game_that_spends_its_window_leaves_the_pokemon_window_whole() {
        // The scheduling finding, tested rather than argued. Asked *between* the two
        // Pokémon reads, a game that used all four of its seconds spent four of the
        // Pokémon eight as well, and a market that answered both its queries in three
        // seconds each was reported as one that had failed. Asked beside them it
        // costs the Pokémon reads nothing they had not already been given.
        let market = FakeMarket {
            configured: true,
            blueprints: std::time::Duration::from_secs(3),
            found: catalog_naming_11(),
            sold: std::time::Duration::from_secs(3),
            sold_rows: Some(vec![sold_row("500", 30.0)]),
            games: std::time::Duration::from_secs(4),
        };
        let collections = a_pokemon_and_a_riftbound();
        let mut rows = Rows::new(&collections);
        let started = tokio::time::Instant::now();
        let read = read_collection_book(&market, &mut rows, KeepAlive::none()).await;

        assert_eq!(
            started.elapsed(),
            std::time::Duration::from_secs(6),
            "the other games ran between the two Pokémon reads instead of beside them"
        );
        assert!(
            !read.unavailable,
            "a market that answered both its reads is reported as one that failed"
        );
        assert_eq!(rows.rows()[0]["blueprint_id"], json!("500"), "{rows:?}");
        assert_eq!(rows.rows()[1]["blueprint_id"], json!("1777"), "{rows:?}");
        assert_eq!(read.sold.len(), 2, "{:?}", read.sold);
    }

    #[tokio::test(start_paused = true)]
    async fn both_pokemon_reads_share_the_one_window() {
        // Five seconds each is ten seconds of a market that never failed, and the
        // window this route gives a request is eight: the second read is cut at the
        // deadline rather than carrying the request past it. The other games spend
        // their whole four seconds beside that, so the worst case of the read — which
        // was twelve when they ran between the two queries — is the window itself.
        let market = FakeMarket {
            configured: true,
            blueprints: std::time::Duration::from_secs(5),
            found: catalog_naming_11(),
            sold: std::time::Duration::from_secs(5),
            sold_rows: Some(vec![sold_row("500", 30.0)]),
            games: std::time::Duration::from_secs(4),
        };
        let collections = a_pokemon_and_a_riftbound();
        let mut rows = Rows::new(&collections);
        let started = tokio::time::Instant::now();
        let read = read_collection_book(&market, &mut rows, KeepAlive::none()).await;

        assert_eq!(
            started.elapsed(),
            POKEMON_READ_TIMEOUT,
            "the read outlived the window it was given"
        );
        assert!(
            read.unavailable,
            "a read cut at its deadline answered as though it had completed"
        );
        // The games still answered on their own: their rows are corrected and their
        // sales are in the read, which is why the answer must not price from a book
        // whose Pokémon half never arrived.
        assert_eq!(rows.rows()[1]["blueprint_id"], json!("1777"), "{rows:?}");
        assert_eq!(read.sold.len(), 1, "{:?}", read.sold);
    }

    #[tokio::test(start_paused = true)]
    async fn a_deployment_without_a_market_is_said_so_before_anything_is_asked() {
        let market = FakeMarket {
            configured: false,
            blueprints: std::time::Duration::ZERO,
            found: catalog_naming_11(),
            sold: std::time::Duration::ZERO,
            sold_rows: Some(Vec::new()),
            games: std::time::Duration::ZERO,
        };
        let collections = a_pokemon_and_a_riftbound();
        let mut rows = Rows::new(&collections);
        let read = read_collection_book(&market, &mut rows, KeepAlive::none()).await;

        assert!(read.unavailable, "no market is a reason to say so");
        assert!(read.sold.is_empty(), "{:?}", read.sold);
        // Nothing was asked of it: the Pokémon row keeps the empty blueprint it was
        // built with, and no game's catalog corrected the other row.
        assert_eq!(rows.rows()[0]["blueprint_id"], json!(""), "{rows:?}");
        assert_eq!(rows.rows()[1]["blueprint_id"], json!(""), "{rows:?}");
    }

    #[tokio::test(start_paused = true)]
    async fn a_market_that_answered_partly_prices_nothing() {
        // The Pokémon sold book failed while the Riftbound database answered. The rows
        // it brought back do price that card — they are its own game's sales — and an
        // answer that says there is no series to draw may not also offer a number to
        // read beside the sentence.
        let market = FakeMarket {
            configured: true,
            blueprints: std::time::Duration::ZERO,
            found: catalog_naming_11(),
            sold: std::time::Duration::ZERO,
            sold_rows: None,
            games: std::time::Duration::ZERO,
        };
        let collections = a_pokemon_and_a_riftbound();
        let mut rows = Rows::new(&collections);
        let read = read_collection_book(&market, &mut rows, KeepAlive::none()).await;

        assert!(
            read.unavailable,
            "a sold book that did not answer was reported as one that did"
        );
        // The games answered, and their sale is in the read: what must not happen is
        // the *answer* pricing from a book that is half of the market.
        assert_eq!(read.sold.len(), 1, "{:?}", read.sold);
        let body = price_body(
            &rows,
            &read.sold,
            &collections,
            "2026-10-05",
            read.unavailable,
            None,
        );
        assert_eq!(body["seriesError"], json!(SERIES_ERROR), "{body}");
        assert_eq!(body["days"], json!([]), "{body}");
        let items = body["collections"][0]["items"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        assert_eq!(items.len(), 2, "{body}");
        for item in &items {
            assert_eq!(
                item["pricePkn"],
                Json::Null,
                "a price offered beside a reported seriesError: {item}"
            );
        }

        // The control: this list and these rows are priceable, so the nulls above come
        // from the failed half of the market and not from a fixture that could never
        // have priced anything.
        let market = FakeMarket {
            sold_rows: Some(vec![sold_row("500", 30.0)]),
            ..market
        };
        let mut rows = Rows::new(&collections);
        let read = read_collection_book(&market, &mut rows, KeepAlive::none()).await;
        let body = price_body(
            &rows,
            &read.sold,
            &collections,
            "2026-10-05",
            read.unavailable,
            None,
        );
        assert_eq!(body["seriesError"], Json::Null, "{body}");
        let items = body["collections"][0]["items"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        assert_eq!(items[0]["pricePkn"], json!(30), "{body}");
        assert_eq!(items[1]["pricePkn"], json!(40), "{body}");
        assert!(
            body["days"].as_array().is_some_and(|days| !days.is_empty()),
            "a market that answered draws a series: {body}"
        );
    }

    /// The market of a list that holds no Pokémon card at all. It records every call
    /// it was asked for, fails both Pokémon reads, and prices the other games like
    /// [`FakeMarket`] does. The failing Pokémon half is the point: an answer that shows
    /// a price and reports no missing series can only have come from never asking it.
    struct WatchingMarket {
        asked: Arc<std::sync::Mutex<Vec<&'static str>>>,
    }

    impl WatchingMarket {
        fn new() -> Self {
            Self {
                asked: Arc::new(std::sync::Mutex::new(Vec::new())),
            }
        }

        fn names(&self) -> Vec<String> {
            self.asked
                .lock()
                .unwrap()
                .iter()
                .map(|each| (*each).to_string())
                .collect()
        }
    }

    impl Market for WatchingMarket {
        fn is_configured(&self) -> bool {
            true
        }

        fn pokemon_blueprints(
            &self,
            _card_ids: Vec<i64>,
        ) -> BoxFuture<'_, std::result::Result<HashMap<String, String>, String>> {
            let asked = self.asked.clone();
            Box::pin(async move {
                asked.lock().unwrap().push("blueprints");
                Err("the Pokémon catalog did not answer".to_string())
            })
        }

        fn pokemon_sold(
            &self,
            _blueprints: Vec<i64>,
        ) -> BoxFuture<'_, std::result::Result<Vec<Json>, String>> {
            let asked = self.asked.clone();
            Box::pin(async move {
                asked.lock().unwrap().push("sold");
                Err("the Pokémon sold book did not answer".to_string())
            })
        }

        fn other_games<'a>(
            &'a self,
            rows: &'a mut Vec<Json>,
            sold: &'a mut Vec<Json>,
            _keep_alive: KeepAlive,
        ) -> BoxFuture<'a, GamesReport> {
            Box::pin(async move {
                let mut report = GamesReport::default();
                for row in rows.iter_mut() {
                    if game_of(row) != POKEMON {
                        set_blueprint(row, "1777");
                        report.record(&game_of(row), GamePricing::Priced);
                    }
                }
                sold.push(json!({
                    "game": "riftbound",
                    "blueprint_id": "1777",
                    "condition": "NM",
                    "language": "en",
                    "reverse": false,
                    "first_edition": false,
                    "graded": false,
                    "observed_day": "2026-10-04",
                    "median_pkn": 40.0,
                }));
                report
            })
        }
    }

    /// A market that answers both Pokémon reads with a normal, empty answer and
    /// reports the games it was handed exactly what the test says. This is the fake
    /// the report needs: [`FakeMarket`] prices every row it is given, so the only
    /// verdict it can honestly record is `Priced`, and the two outcomes a report tells
    /// apart — a game this platform never prices and a read that failed this time —
    /// are what the answer now turns on.
    #[derive(Clone)]
    struct VerdictMarket {
        /// Each game's verdict, by the name the rows hold it under. A game recorded
        /// as priced corrects its rows' blueprints and brings one of its sales, like
        /// a real catalog; one that was not leaves them held and unpriced.
        games: Vec<(&'static str, GamePricing)>,
    }

    impl Market for VerdictMarket {
        fn is_configured(&self) -> bool {
            true
        }

        fn pokemon_blueprints(
            &self,
            _card_ids: Vec<i64>,
        ) -> BoxFuture<'_, std::result::Result<HashMap<String, String>, String>> {
            Box::pin(async { Ok(HashMap::new()) })
        }

        fn pokemon_sold(
            &self,
            _blueprints: Vec<i64>,
        ) -> BoxFuture<'_, std::result::Result<Vec<Json>, String>> {
            Box::pin(async { Ok(Vec::new()) })
        }

        fn other_games<'a>(
            &'a self,
            rows: &'a mut Vec<Json>,
            sold: &'a mut Vec<Json>,
            _keep_alive: KeepAlive,
        ) -> BoxFuture<'a, GamesReport> {
            let games = self.games.clone();
            Box::pin(async move {
                let mut report = GamesReport::default();
                for (game, pricing) in games {
                    if pricing == GamePricing::Priced {
                        for row in rows.iter_mut() {
                            if game_of(row) == game {
                                set_blueprint(row, "1777");
                            }
                        }
                        sold.push(json!({
                            "game": game, "blueprint_id": "1777", "condition": "NM",
                            "language": "en", "reverse": false, "first_edition": false,
                            "graded": false, "observed_day": "2026-10-04",
                            "median_pkn": 40.0,
                        }));
                    }
                    report.record(game, pricing);
                }
                report
            })
        }
    }

    /// One list of a single card of another game — no Pokémon item for the catalog to
    /// look up, which is what decides the shape of the read.
    fn a_riftbound_only() -> Vec<Collection> {
        vec![Collection {
            id: "a1".into(),
            name: "Vault".into(),
            items: vec![item(json!({ "cardId": "11", "game": "riftbound" }))],
            created_at: String::new(),
            updated_at: String::new(),
        }]
    }

    /// One list with one card of each of three games and no Pokémon card at all, so that
    /// the whole market read of its valuation is the game hop — the hop that spawns.
    fn three_games_one_card_each() -> Vec<Collection> {
        vec![Collection {
            id: "a1".into(),
            name: "Vault".into(),
            items: ["riftbound", "gundam", "lorcana"]
                .into_iter()
                .map(|game| item(json!({ "cardId": "11", "game": game })))
                .collect(),
            created_at: String::new(),
            updated_at: String::new(),
        }]
    }

    #[tokio::test(start_paused = true)]
    async fn a_list_of_another_game_never_asks_the_pokemon_database() {
        // Neither of the two Pokémon queries is made for a list that holds no Pokémon
        // card: not the empty round trip, and — because the window and the failure
        // reporting hang off them — not the Pokémon database's health either. The
        // seller's own game is still priced.
        let market = WatchingMarket::new();
        let collections = a_riftbound_only();
        let mut rows = Rows::new(&collections);
        let started = tokio::time::Instant::now();
        let read = read_collection_book(&market, &mut rows, KeepAlive::none()).await;

        assert_eq!(
            market.names(),
            Vec::<String>::new(),
            "a Pokémon query was asked for a list with no Pokémon card"
        );
        assert_eq!(
            started.elapsed(),
            std::time::Duration::ZERO,
            "the Pokémon window was spent on a list that asks nothing of it"
        );
        assert!(
            !read.unavailable,
            "a market this list never needed was reported as one that failed"
        );
        assert_eq!(rows.rows()[0]["blueprint_id"], json!("1777"), "{rows:?}");

        let body = price_body(
            &rows,
            &read.sold,
            &collections,
            "2026-10-05",
            read.unavailable,
            None,
        );
        assert_eq!(body["seriesError"], Json::Null, "{body}");
        assert_eq!(
            body["collections"][0]["items"][0]["pricePkn"],
            json!(40),
            "the seller's own game did not price: {body}"
        );
        assert!(
            body["days"].as_array().is_some_and(|days| !days.is_empty()),
            "a read that answered drew no series: {body}"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_game_whose_read_failed_leaves_the_lists_unpriced() {
        // The sequence the report exists for: a Riftbound-only list whose card priced
        // at 40 PKN, and this time its own database does not answer. No Pokémon read is
        // involved — the list asks none — so before there was a report to read this
        // answered 200 with a graph and no word about the market that was missing. A
        // piece of the valuation is missing, which is what
        // `a_market_that_answered_partly_prices_nothing` already says of a missing
        // Pokémon half, and the answer can only be the same one.
        let market = VerdictMarket {
            games: vec![("riftbound", GamePricing::Failed)],
        };
        let collections = a_riftbound_only();
        let mut rows = Rows::new(&collections);
        let read = read_collection_book(&market, &mut rows, KeepAlive::none()).await;

        assert!(
            read.unavailable,
            "a game whose read failed was reported as a market that answered"
        );
        assert!(read.sold.is_empty(), "{:?}", read.sold);
        let body = price_body(
            &rows,
            &read.sold,
            &collections,
            "2026-10-05",
            read.unavailable,
            None,
        );
        assert_eq!(body["seriesError"], json!(SERIES_ERROR), "{body}");
        assert_eq!(body["days"], json!([]), "{body}");
        assert_eq!(
            body["collections"][0]["items"][0]["pricePkn"],
            Json::Null,
            "a price offered beside a reported seriesError: {body}"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_game_this_platform_never_prices_is_not_a_missing_market() {
        // The other half of the report, and the half that decides what a seller is
        // told: no database configured for their game, no sold table in the one it has,
        // or one of the games past the cap this platform declines to open pools for.
        // Those cards are held and unpriced, the same shape as a Pokémon card no
        // catalog named, and the rest of the collection is still worth something.
        let market = VerdictMarket {
            games: vec![("riftbound", GamePricing::NotPriceable)],
        };
        let collections = a_pokemon_and_a_riftbound();
        let mut rows = Rows::new(&collections);
        let read = read_collection_book(&market, &mut rows, KeepAlive::none()).await;

        assert!(
            !read.unavailable,
            "a game this platform never prices was reported as a market that failed"
        );
        // Nothing was asked of it, so its row keeps the blueprint it was built with:
        // empty, which files a holding no sold price can be answered for.
        assert_eq!(rows.rows()[1]["blueprint_id"], json!(""), "{rows:?}");
        assert!(read.sold.is_empty(), "{:?}", read.sold);

        let body = price_body(
            &rows,
            &read.sold,
            &collections,
            "2026-10-05",
            read.unavailable,
            None,
        );
        assert_eq!(body["seriesError"], Json::Null, "{body}");
        let items = body["collections"][0]["items"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        for item in &items {
            assert_eq!(item["pricePkn"], Json::Null, "nothing priced here: {body}");
        }
        // Held, both of them, and not counted as priced: the segment line of the list.
        assert_eq!(
            body["days"][0]["segments"]["collection:a1"],
            json!([0, 0, 2]),
            "{body}"
        );
    }

    /// One list of two cards and a market that answered, as the answer's maths holds
    /// them — so a fallback can be read off the same data.
    fn priced_vault() -> Priced {
        let collections = a_pokemon_and_a_riftbound();
        Priced {
            rows: Arc::new(Rows::new(&collections)),
            sold: Arc::new(vec![sold_row("500", 30.0)]),
            collections: Arc::new(collections),
            saved: Arc::new(Some("a1".to_string())),
            today: Arc::new("2026-10-05".to_string()),
            unavailable: false,
        }
    }

    #[test]
    fn an_answer_that_lost_its_arithmetic_keeps_the_lists_and_loses_the_prices() {
        // What a `JoinError` falls back to. The first assertion is the control: this
        // very data priced a card and drew a series, so what the fallback took away is
        // the market and not a fixture that could never have priced anything.
        let priced = priced_vault();
        let body = priced.body();
        assert_ne!(
            body["days"],
            json!([]),
            "this fixture prices nothing: {body}"
        );
        assert_eq!(body["seriesError"], Json::Null, "{body}");

        let lost = priced.without_prices().body();
        assert_eq!(lost["seriesError"], json!(SERIES_ERROR), "{lost}");
        assert_eq!(lost["days"], json!([]), "{lost}");
        assert_eq!(
            lost["saved"],
            json!("a1"),
            "a save that committed still reports its own id: {lost}"
        );
        assert_eq!(lost["collections"][0]["name"], json!("Vault"), "{lost}");
        let items = lost["collections"][0]["items"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        assert_eq!(items.len(), 2, "{lost}");
        for item in &items {
            assert_eq!(
                item["pricePkn"],
                Json::Null,
                "a price offered beside a reported seriesError: {item}"
            );
        }
    }

    /// The pool of the test that hands an admission straight to one helper. The requests
    /// of this process share [`VALUATIONS`] and [`valuation_claims`], which no test may
    /// empty while the others are answering.
    static ONE_TEST_SLOT: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);

    /// The seller a test's valuation belongs to.
    const SELLER: &str = "seller-1";

    /// A claims set of a test's own. The process's set is what the valuations other
    /// tests are answering share, and a test that claimed a uid there would refuse
    /// whichever of them ran beside it.
    fn claims_set() -> &'static Mutex<HashSet<String>> {
        Box::leak(Box::new(Mutex::new(HashSet::new())))
    }

    #[tokio::test]
    async fn a_blocking_task_that_dies_answers_the_fallback_and_not_an_error() {
        // The hop, with its maths failing: the request is still answered, out of the
        // same data, by the fallback the caller kept a handle to. Both halves of the
        // admission come back with the panic rather than going down with it, or a route
        // whose arithmetic has one bug would end up priced by nobody ever again.
        let claims = claims_set();
        let admission = Arc::new(Admission {
            _permit: ONE_TEST_SLOT
                .try_acquire()
                .expect("the test's own pool starts free"),
            _claim: claim_uid(claims, SELLER).expect("a fresh set has nothing claimed"),
        });
        let body = compute(
            admission,
            || panic!("the series arithmetic died"),
            || json!({ "answered": "without prices" }),
        )
        .await;
        assert_eq!(body, json!({ "answered": "without prices" }));
        assert_eq!(
            ONE_TEST_SLOT.available_permits(),
            1,
            "the panic took its slot down with it instead of returning it"
        );
        assert!(
            claims.lock().unwrap().is_empty(),
            "the panic took its seller's claim down with it, so that seller is priced by nobody ever again"
        );
    }

    /// The market of the bounds tests: it records every read it was asked for together
    /// with how many valuation slots were free at the moment it was asked. That second
    /// half is the fact no answer body carries — "the slot is taken before the first
    /// market read" is a property of the order inside the request, and a read taken
    /// under a permit is one that records a pool with nothing left in it. It prices the
    /// games it is handed the way [`FakeMarket`] prices them, and spends the virtual
    /// seconds the test says.
    struct BoundedMarket {
        /// What the read of the other games costs the valuation asking for it.
        games: std::time::Duration,
        /// The pool the valuation took its slot from.
        permits: &'static tokio::sync::Semaphore,
        /// Each read, with the free slots when it started.
        asked: Arc<std::sync::Mutex<Vec<(&'static str, usize)>>>,
    }

    impl BoundedMarket {
        fn new(games: std::time::Duration, permits: &'static tokio::sync::Semaphore) -> Self {
            Self {
                games,
                permits,
                asked: Arc::new(std::sync::Mutex::new(Vec::new())),
            }
        }

        /// Every read this market was asked for, in order.
        fn names(&self) -> Vec<String> {
            self.asked
                .lock()
                .unwrap()
                .iter()
                .map(|(name, _)| (*name).to_string())
                .collect()
        }

        /// How many slots were free when each read started.
        fn free_at_read(&self) -> Vec<usize> {
            self.asked
                .lock()
                .unwrap()
                .iter()
                .map(|(_, free)| *free)
                .collect()
        }
    }

    impl Market for BoundedMarket {
        fn is_configured(&self) -> bool {
            true
        }

        fn pokemon_blueprints(
            &self,
            _card_ids: Vec<i64>,
        ) -> BoxFuture<'_, std::result::Result<HashMap<String, String>, String>> {
            let asked = self.asked.clone();
            let free = self.permits.available_permits();
            Box::pin(async move {
                asked.lock().unwrap().push(("blueprints", free));
                Ok(HashMap::new())
            })
        }

        fn pokemon_sold(
            &self,
            _blueprints: Vec<i64>,
        ) -> BoxFuture<'_, std::result::Result<Vec<Json>, String>> {
            let asked = self.asked.clone();
            let free = self.permits.available_permits();
            Box::pin(async move {
                asked.lock().unwrap().push(("sold", free));
                Ok(Vec::new())
            })
        }

        fn other_games<'a>(
            &'a self,
            rows: &'a mut Vec<Json>,
            sold: &'a mut Vec<Json>,
            _keep_alive: KeepAlive,
        ) -> BoxFuture<'a, GamesReport> {
            let asked = self.asked.clone();
            let free = self.permits.available_permits();
            let spent = self.games;
            Box::pin(async move {
                asked.lock().unwrap().push(("other_games", free));
                tokio::time::sleep(spent).await;
                let mut report = GamesReport::default();
                for row in rows.iter_mut() {
                    if game_of(row) != POKEMON {
                        set_blueprint(row, "1777");
                        report.record(&game_of(row), GamePricing::Priced);
                    }
                }
                sold.push(json!({
                    "game": "riftbound",
                    "blueprint_id": "1777",
                    "condition": "NM",
                    "language": "en",
                    "reverse": false,
                    "first_edition": false,
                    "graded": false,
                    "observed_day": "2026-10-04",
                    "median_pkn": 40.0,
                }));
                report
            })
        }
    }

    /// The answer of one valuation, in the shape of [`answer`] but with a market whose
    /// other-game reads are started the way production starts them: one task per game,
    /// through [`price_other_games_from`]. [`BoundedMarket`] sleeps where it is asked,
    /// which is precisely why it cannot see a read that outlived the call that started it.
    struct SpawnedMarket {
        /// How long this market takes to *start* reading the games. Ten virtual seconds
        /// puts a spawned game read in flight when the twelve-second deadline arrives,
        /// which is the moment this has to be right about: the arithmetic never started,
        /// so nothing else is holding anything.
        slow_start: std::time::Duration,
        /// The reads this market starts.
        games: Arc<WatchedGames>,
        /// The reads of an earlier valuation, counted at the moment this market begins to
        /// read: what a valuation that was admitted next actually sees.
        before: Option<Arc<WatchedGames>>,
        seen: Arc<Mutex<Vec<usize>>>,
    }

    impl SpawnedMarket {
        fn new(
            slow_start: std::time::Duration,
            games: Arc<WatchedGames>,
            before: Option<Arc<WatchedGames>>,
        ) -> Self {
            Self {
                slow_start,
                games,
                before,
                seen: Arc::new(Mutex::new(Vec::new())),
            }
        }

        /// How many reads of the earlier valuation were alive each time this market
        /// started reading.
        fn seen(&self) -> Vec<usize> {
            self.seen.lock().unwrap().clone()
        }
    }

    impl Market for SpawnedMarket {
        fn is_configured(&self) -> bool {
            true
        }

        fn pokemon_blueprints(
            &self,
            _card_ids: Vec<i64>,
        ) -> BoxFuture<'_, std::result::Result<HashMap<String, String>, String>> {
            Box::pin(async { Ok(HashMap::new()) })
        }

        fn pokemon_sold(
            &self,
            _blueprints: Vec<i64>,
        ) -> BoxFuture<'_, std::result::Result<Vec<Json>, String>> {
            Box::pin(async { Ok(Vec::new()) })
        }

        fn other_games<'a>(
            &'a self,
            rows: &'a mut Vec<Json>,
            sold: &'a mut Vec<Json>,
            keep_alive: KeepAlive,
        ) -> BoxFuture<'a, GamesReport> {
            let slow_start = self.slow_start;
            let games = self.games.clone();
            let before = self.before.clone();
            let seen = self.seen.clone();
            Box::pin(async move {
                tokio::time::sleep(slow_start).await;
                if let Some(before) = &before {
                    seen.lock().unwrap().push(before.alive());
                }
                // The caller's guard goes on to the reads exactly as the real market
                // hands it to [`price_other_games`], because a fake that dropped it here
                // would test a hop and not the valuation.
                price_other_games_from(&games, rows, sold, keep_alive).await
            })
        }
    }

    /// The status and the body of one answer of this route, so that a test can go
    /// through [`priced`] — a whole valuation, in the order it really runs in — rather
    /// than through one of its parts, which is what let a bound be placed around the
    /// wrong half of it.
    async fn answered(response: Response) -> (StatusCode, Json) {
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("the answer body is readable");
        (
            status,
            serde_json::from_slice(&bytes).expect("the answer body is this route's JSON"),
        )
    }

    /// The bounds of a test's own valuation: the process-wide deadline, over a pool the
    /// test can afford to empty.
    fn bounds(
        permits: &'static tokio::sync::Semaphore,
        claims: &'static Mutex<HashSet<String>>,
    ) -> Bounds {
        Bounds {
            permits,
            claims,
            deadline: VALUATION_DEADLINE,
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_valuation_with_no_slot_reads_no_market_and_answers_at_once() {
        // Four requests are valuing and this one is the fifth. It asked for its slot
        // before its first read of the market, so what it costs the market and this
        // process is nothing at all, and what it costs its seller is the same moment:
        // no queue, because a line of valuations waiting for a slot is one seller's
        // reload making the next one slower than the reload it is reloading behind.
        static FOUR_SLOTS: tokio::sync::Semaphore =
            tokio::sync::Semaphore::const_new(MAX_CONCURRENT_VALUATIONS);
        // Nobody is valuing in this set, so what refuses this request is the pool. That
        // a seller who is already valuing is refused the same way, before the pool is
        // even asked, is the test after this one.
        let claims = claims_set();
        assert_eq!(
            MAX_CONCURRENT_VALUATIONS, 4,
            "the number of valuations one process runs at a time"
        );
        let mut held: Vec<_> = (0..MAX_CONCURRENT_VALUATIONS)
            .map(|_| {
                FOUR_SLOTS
                    .try_acquire()
                    .expect("the test's own pool starts free")
            })
            .collect();

        let market = BoundedMarket::new(std::time::Duration::ZERO, &FOUR_SLOTS);
        let collections = a_riftbound_only();
        let started = tokio::time::Instant::now();
        let (status, body) = answered(
            priced(
                &market,
                &bounds(&FOUR_SLOTS, claims),
                "2026-10-05",
                SELLER,
                &collections,
                Some("a1"),
            )
            .await,
        )
        .await;

        assert_eq!(
            market.names(),
            Vec::<String>::new(),
            "a valuation with no slot read the market before looking for one"
        );
        assert_eq!(
            started.elapsed(),
            std::time::Duration::ZERO,
            "the request waited for a slot instead of answering without one"
        );
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["seriesError"], json!(SERIES_ERROR), "{body}");
        assert_eq!(body["days"], json!([]), "{body}");
        assert_eq!(
            body["saved"],
            json!("a1"),
            "a save that committed is still a save the seller made, bound or not: {body}"
        );
        let items = body["collections"][0]["items"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        assert_eq!(items.len(), 1, "{body}");
        for item in &items {
            assert_eq!(
                item["pricePkn"],
                Json::Null,
                "a price offered beside a reported seriesError: {item}"
            );
        }
        assert_eq!(
            FOUR_SLOTS.available_permits(),
            0,
            "the refused valuation took a slot it never had, or queued one for later"
        );

        // The control, one slot free: the same call reads its market and prices its
        // card, and the read records that it did so holding the last free slot. That is
        // the ordering every assertion above depends on. `pop` releases one permit and
        // leaves the other three in the vec, where an iterator would drop them with it.
        drop(held.pop().expect("four slots were held by this test"));
        let (status, body) = answered(
            priced(
                &market,
                &bounds(&FOUR_SLOTS, claims),
                "2026-10-05",
                SELLER,
                &collections,
                Some("a1"),
            )
            .await,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(
            market.names(),
            vec!["other_games".to_string()],
            "a valuation with a slot never reached its market"
        );
        assert_eq!(
            market.free_at_read(),
            vec![0],
            "the market was read before the valuation had taken its slot"
        );
        assert_eq!(body["seriesError"], Json::Null, "{body}");
        assert!(
            body["days"].as_array().is_some_and(|days| !days.is_empty()),
            "a valuation with a slot drew no series: {body}"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn the_deadline_runs_over_the_market_reads_as_well_as_the_arithmetic() {
        // A market that costs a second more than the whole valuation is allowed. When
        // the deadline started with the arithmetic it never covered a read at all, so
        // this answer came at thirteen seconds and a slow market plus slow series added
        // up in front of one seller's request; measured from the slot it was taken in,
        // the answer is the prices-unavailable one at twelve seconds exactly. The slot
        // comes back with the dropped reads: no arithmetic was ever started, so there
        // is no work left to pay for.
        static ONE_SLOT: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);
        let claims = claims_set();
        let market = BoundedMarket::new(
            VALUATION_DEADLINE + std::time::Duration::from_secs(1),
            &ONE_SLOT,
        );
        let collections = a_riftbound_only();
        let budget = bounds(&ONE_SLOT, claims);
        let started = tokio::time::Instant::now();
        let (response, ()) = tokio::join!(
            priced(
                &market,
                &budget,
                "2026-10-05",
                SELLER,
                &collections,
                Some("a1"),
            ),
            async {
                // The clock is moved by hand rather than left to run itself out: the one
                // task of this runtime is parked on a read that has no timer but this
                // test's.
                tokio::task::yield_now().await;
                tokio::time::advance(VALUATION_DEADLINE).await;
            }
        );
        let (status, body) = answered(response).await;

        assert_eq!(
            started.elapsed(),
            VALUATION_DEADLINE,
            "the answer came at a different moment than the deadline: {body}"
        );
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["seriesError"], json!(SERIES_ERROR), "{body}");
        assert_eq!(
            body["saved"],
            json!("a1"),
            "a save that committed keeps its id when the valuation runs out of time: {body}"
        );
        assert_eq!(
            market.names(),
            vec!["other_games".to_string()],
            "the deadline ended a valuation that never reached its market"
        );
        assert_eq!(
            market.free_at_read(),
            vec![0],
            "the market was read before the valuation had taken its slot"
        );
        assert_eq!(
            ONE_SLOT.available_permits(),
            1,
            "a deadline that fired during the reads kept the slot of a valuation that started no arithmetic"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn the_deadline_ends_the_game_reads_before_it_gives_the_slot_back() {
        // The reads of a valuation are spawned, one task per game, and a spawned task that
        // nobody waits for does not stop by itself: dropping its handle only detaches it.
        // This market is the real shape, asked ten seconds in, so the twelve-second
        // deadline lands while three card servers are still being read and no arithmetic
        // has started — the moment at which giving the slot and this seller's claim back
        // would otherwise hand the market's time to a valuation that already gave up.
        static FOUR_SLOTS: tokio::sync::Semaphore =
            tokio::sync::Semaphore::const_new(MAX_CONCURRENT_VALUATIONS);
        let claims = claims_set();
        let budget = bounds(&FOUR_SLOTS, claims);
        let collections = three_games_one_card_each();
        let first = SpawnedMarket::new(
            std::time::Duration::from_secs(10),
            WatchedGames::new(WatchedGames::NEVER, &[]),
            None,
        );
        let watching = first.games.clone();
        let valuation = priced(&first, &budget, "2026-10-05", SELLER, &collections, None);
        tokio::pin!(valuation);
        let (response, ()) = tokio::join!(valuation, async {
            // The ten seconds of market, then the three game tasks themselves, then
            // the last two seconds to the deadline: in that order, so what ends here
            // is proven to have been in flight.
            tokio::time::advance(std::time::Duration::from_secs(10)).await;
            for _ in 0..3 {
                tokio::task::yield_now().await;
            }
            assert_eq!(
                watching.alive(),
                3,
                "the valuation never got as far as reading three games: {:?}",
                watching.events()
            );
            tokio::time::advance(std::time::Duration::from_secs(2)).await;
            for _ in 0..3 {
                tokio::task::yield_now().await;
            }
        });
        let (status, body) = answered(response).await;

        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(
            body["seriesError"],
            json!(SERIES_ERROR),
            "a valuation whose reads ran past its deadline answered something else: {body}"
        );
        for game in ["gundam", "lorcana", "riftbound"] {
            assert_eq!(
                watching.of(game),
                vec![format!("{game} polled"), format!("{game} dropped")],
                "{game} was still being read by a task of a valuation that had been cut off"
            );
        }
        assert_eq!(
            watching.alive(),
            0,
            "a deadline left game reads running: {:?}",
            watching.events()
        );
        assert_eq!(
            FOUR_SLOTS.available_permits(),
            MAX_CONCURRENT_VALUATIONS,
            "a deadline that ended its reads kept a slot"
        );
        assert!(
            claims.lock().unwrap().is_empty(),
            "a deadline that ended its reads kept this seller's claim"
        );

        // The same seller asks again, in the same virtual second, and is admitted: what it
        // counts when it starts reading is the reads of the valuation that was cut off, and
        // it must find none of them.
        let second = SpawnedMarket::new(
            std::time::Duration::ZERO,
            WatchedGames::new(std::time::Duration::ZERO, &[]),
            Some(watching.clone()),
        );
        let (status, body) =
            answered(priced(&second, &budget, "2026-10-05", SELLER, &collections, None).await)
                .await;

        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(
            body["seriesError"],
            Json::Null,
            "a seller was refused prices by a valuation that had already been cut off: {body}"
        );
        assert_eq!(
            second.seen(),
            vec![0],
            "the second valuation started reading while a read of the first was still alive"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn the_slot_and_the_claim_come_back_when_the_last_reader_is_gone() {
        // The same valuation as that test, looked at one turn of the runtime earlier. An
        // abort is a request: a game read of this call is destroyed when the runtime next
        // polls it, and until it is, the rows it was inside are still being read on this
        // seller's behalf. So the slot and the claim are owed to those reads as well as to
        // the call, and this is the window in which they are still owed: the deadline has
        // been observed and the valuation dropped, but nothing here has handed the runtime
        // another turn, so its three readers are alive. `priced` is where the deadline is
        // installed, and it hands its guard on to those reads through the same token as
        // the real route, which is what this has to be right about.
        static ONE_SLOT: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);
        let claims = claims_set();
        let budget = bounds(&ONE_SLOT, claims);
        let collections = three_games_one_card_each();
        let first = SpawnedMarket::new(
            std::time::Duration::from_secs(10),
            WatchedGames::new(WatchedGames::NEVER, &[]),
            None,
        );
        let watching = first.games.clone();
        let valuation = priced(
            &first,
            &budget,
            "2026-10-05",
            SELLER,
            &collections,
            Some("a1"),
        );
        tokio::pin!(valuation);
        let (response, ()) = tokio::join!(valuation, async {
            tokio::time::advance(std::time::Duration::from_secs(10)).await;
            for _ in 0..3 {
                tokio::task::yield_now().await;
            }
            assert_eq!(
                watching.alive(),
                3,
                "this valuation never got as far as reading three games: {:?}",
                watching.events()
            );
            // The last two seconds to the deadline, and no turn of the runtime after
            // them: what is looked at below is the state of the pool in the instant this
            // valuation ended, not the state of it once its reads were destroyed.
            tokio::time::advance(VALUATION_DEADLINE - std::time::Duration::from_secs(10)).await;
        });

        assert_eq!(
            watching.alive(),
            3,
            "the valuation ended after its readers did, and the window here is about is gone: {:?}",
            watching.events()
        );
        for game in ["gundam", "lorcana", "riftbound"] {
            assert_eq!(
                watching.of(game),
                vec![format!("{game} polled")],
                "{game} was started by this call and destroyed before it answered, so the two \
                 assertions below are about a window that did not exist"
            );
        }
        assert!(
            ONE_SLOT.try_acquire().is_err(),
            "the slot came back while a game read of that valuation was still alive"
        );
        assert!(
            claims.lock().unwrap().contains(SELLER),
            "this seller's claim came back while a game read of their valuation was still alive"
        );

        // And a second valuation of the same seller, asked inside that window, is refused:
        // not by a timer this test set, but because the claim it would take is still owed.
        let second = SpawnedMarket::new(
            std::time::Duration::ZERO,
            WatchedGames::new(std::time::Duration::ZERO, &[]),
            Some(watching.clone()),
        );
        let (second_status, second_body) =
            answered(priced(&second, &budget, "2026-10-05", SELLER, &collections, None).await)
                .await;
        assert_eq!(second_status, StatusCode::OK, "{second_body}");
        assert_eq!(
            second_body["seriesError"],
            json!(SERIES_ERROR),
            "a second valuation of this seller was admitted while a read of the first was \
             still alive: {second_body}"
        );
        assert!(
            second.seen().is_empty(),
            "the valuation that was refused read the market anyway: {:?}",
            second.seen()
        );

        let (status, body) = answered(response).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(
            body["seriesError"],
            json!(SERIES_ERROR),
            "a valuation cut off among its reads answered something else: {body}"
        );
        assert_eq!(
            body["saved"],
            json!("a1"),
            "a list that committed lost its id when the valuation ended among its readers: {body}"
        );
        // The runtime is given its turns now, and in them it destroys those three reads;
        // what ends the hold is the last of them going, not the deadline.
        let mut turns = 0;
        while watching.alive() > 0 && turns < 16 {
            turns += 1;
            tokio::task::yield_now().await;
        }
        assert_eq!(
            watching.alive(),
            0,
            "a read of this valuation was never destroyed: {:?}",
            watching.events()
        );
        for game in ["gundam", "lorcana", "riftbound"] {
            assert_eq!(
                watching.of(game),
                vec![format!("{game} polled"), format!("{game} dropped")],
                "{game} was still alive once the readers of this valuation were destroyed"
            );
        }
        assert_eq!(
            ONE_SLOT.available_permits(),
            1,
            "the slot was never given back after the last reader was destroyed"
        );
        assert!(
            claims.lock().unwrap().is_empty(),
            "the claim was never given back after the last reader was destroyed"
        );

        // The same seller asks again, having waited for its reads, and is admitted.
        let third = SpawnedMarket::new(
            std::time::Duration::ZERO,
            WatchedGames::new(std::time::Duration::ZERO, &[]),
            Some(watching.clone()),
        );
        let (third_status, third_body) =
            answered(priced(&third, &budget, "2026-10-05", SELLER, &collections, None).await).await;
        assert_eq!(third_status, StatusCode::OK, "{third_body}");
        assert_eq!(
            third_body["seriesError"],
            Json::Null,
            "this seller was still refused once their readers were gone: {third_body}"
        );
        assert_eq!(
            third.seen(),
            vec![0],
            "a read of the cut-off valuation was alive when this seller was admitted again"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_valuation_past_its_deadline_holds_its_slot_until_the_arithmetic_ends() {
        // The other half of the same bound, below `priced` and around the hop it makes:
        // the maths here is a computation that ends when the test says so, out of a
        // channel, which is the only way to have an arithmetic *still running* when the
        // deadline fires — the arithmetic of a real valuation is over the rows the
        // market handed back and ends when it ends, on seconds this test cannot name.
        // What the request gets is the unpriced answer and what the pool keeps is the
        // slot: giving it back at the deadline would let every retry start the same
        // arithmetic again and fill the process with computations nobody is waiting for
        // any more. Nothing sleeps; the clock is a paused one and the gate is a channel.
        static ONE_HELD_SLOT: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);
        let held_claims = claims_set();
        let (gate_tx, gate_rx) = std::sync::mpsc::channel::<()>();
        let answering = tokio::spawn(async move {
            let admission = Arc::new(Admission {
                _permit: ONE_HELD_SLOT
                    .try_acquire()
                    .expect("the test's own pool starts free"),
                _claim: claim_uid(held_claims, SELLER).expect("the test's own claims start empty"),
            });
            let maths = compute(
                admission,
                move || {
                    // Parked until the test opens the gate, which is the only way this
                    // computation ends.
                    gate_rx.recv().expect("the test ends the arithmetic");
                    json!({ "answered": "with prices" })
                },
                || json!({ "answered": "without prices" }),
            );
            match tokio::time::timeout(VALUATION_DEADLINE, maths).await {
                Ok(body) => body,
                Err(_elapsed) => json!({ "answered": "without prices" }),
            }
        });
        // Let the valuation take its slot before the clock moves.
        tokio::task::yield_now().await;
        assert_eq!(
            ONE_HELD_SLOT.available_permits(),
            0,
            "the valuation never entered the slot it was given"
        );
        // The clock is moved by hand rather than left to run itself out: a paused clock
        // waits for every task of the runtime, and one of them is parked here.
        tokio::time::advance(VALUATION_DEADLINE).await;
        let body = answering
            .await
            .expect("the task running the valuation died");
        assert_eq!(
            body,
            json!({ "answered": "without prices" }),
            "a valuation that ran past its deadline answered something else"
        );
        assert_eq!(
            ONE_HELD_SLOT.available_permits(),
            0,
            "the deadline returned the slot of an arithmetic that is still running"
        );
        assert!(
            !held_claims.lock().unwrap().is_empty(),
            "the deadline returned this seller while their arithmetic was still running"
        );
        // Let it end, and the slot comes back on its own: a request that waits for it
        // rather than trying its luck is what proves it was returned. The guard beside it
        // is the failure, not a wait: nothing sleeps while the clock runs out.
        gate_tx
            .send(())
            .expect("the arithmetic is still listening for the gate");
        let _taken =
            tokio::time::timeout(std::time::Duration::from_secs(60), ONE_HELD_SLOT.acquire())
                .await
                .expect("the slot of a valuation whose arithmetic ended was never returned");

        assert_eq!(
            ONE_HELD_SLOT.available_permits(),
            0,
            "the slot that came back is not the one this test now holds"
        );
        assert!(
            held_claims.lock().unwrap().is_empty(),
            "the seller stayed claimed after the work that held the claim had ended"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn seven_seconds_of_reads_and_the_work_after_them_cost_the_deadline_together() {
        // One budget, over both halves of a valuation. The reads here are seven seconds of
        // [`BoundedMarket`], which finish and hand the book on; the half that follows them
        // is this test's own arithmetic, handed to `priced` through [`priced_arithmetic`]
        // and parked on a gate, which is the only way to be *inside the computation* when
        // the twelve seconds are up — a paused clock has no effect on arithmetic, and the
        // arithmetic of a real valuation ends the moment the rows it is over arrive. So the
        // deadline is what cuts this valuation short, and it cuts it after its market, in
        // the second half, which is where [`Admission`] is owed rather than given back.
        static ONE_SLOT: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);
        let claims = claims_set();
        let (gate_tx, gate_rx) = std::sync::mpsc::channel::<()>();
        let market = BoundedMarket::new(std::time::Duration::from_secs(7), &ONE_SLOT);
        let collections = a_riftbound_only();
        let budget = bounds(&ONE_SLOT, claims);
        let started = tokio::time::Instant::now();
        let (response, ()) = tokio::join!(
            priced_arithmetic(
                &market,
                &budget,
                "2026-10-05",
                SELLER,
                &collections,
                Some("a1"),
                move |task| {
                    // The arithmetic of the valuation, on the blocking pool, with the
                    // admission beside it: nothing ends this but the gate below.
                    let _ = gate_rx.recv();
                    task.body()
                }
            ),
            async {
                // The clock is moved by hand rather than left to run itself out: the only
                // thing parked at the far end of it is a blocking read of this test's own.
                for _ in 0..2 {
                    tokio::task::yield_now().await;
                }
                tokio::time::advance(VALUATION_DEADLINE).await;
            }
        );
        let (status, body) = answered(response).await;

        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(
            started.elapsed(),
            VALUATION_DEADLINE,
            "the answer came at a different moment than the deadline of a valuation that              read its market for seven of its seconds: {body}"
        );
        assert_eq!(
            body["seriesError"],
            json!(SERIES_ERROR),
            "a valuation whose reads and arithmetic together ran past the deadline answered              with prices: {body}"
        );
        assert_eq!(
            body["days"],
            json!([]),
            "the deadline left a series behind: {body}"
        );
        assert_eq!(
            body["saved"],
            json!("a1"),
            "a save that committed lost its id when the budget ran out in the arithmetic: {body}"
        );

        // The request has been answered, and the computation it was answered for is still
        // running with the admission in it: the slot and this seller's claim are owed to
        // that, so neither is available here. A free slot at this line is a retry starting
        // the same arithmetic beside the one that is running, which is the four slots spent.
        assert_eq!(
            ONE_SLOT.available_permits(),
            0,
            "the slot came back at the deadline while the arithmetic the deadline found              running was still running"
        );
        assert!(
            claims.lock().unwrap().contains(SELLER),
            "this seller was unclaimed at the deadline while their own arithmetic was still              running: {:?}",
            claims.lock().unwrap()
        );

        // The gate is opened because a blocking task that stays parked for the rest of
        // the test is a thread this runtime would carry with it; what matters above is
        // that the admission was still owed to that task when the deadline was up. What
        // the slot and the claim do when such a computation ends is the valuation beside
        // it, `a_valuation_past_its_deadline_holds_its_slot_until_the_arithmetic_ends`.
        gate_tx
            .send(())
            .expect("nothing was listening for the gate: this valuation never reached the arithmetic its reads were meant to hand the book to");
    }

    #[tokio::test(start_paused = true)]
    async fn one_seller_has_one_valuation_at_a_time() {
        // Four requests' worth of slots are free here, so nothing but this seller's own
        // in-flight valuation can refuse this one — and it is refused the same way the
        // pool refuses: before the slot, before the market, in the same poll. Without
        // this bound, four overlapping requests of one seller take the whole pool and
        // hold it for the full length of their arithmetic, and every other seller's
        // prices are the prices-unavailable answer while that lasts.
        static FOUR_FREE_SLOTS: tokio::sync::Semaphore =
            tokio::sync::Semaphore::const_new(MAX_CONCURRENT_VALUATIONS);
        let free_claims = claims_set();
        let budget = bounds(&FOUR_FREE_SLOTS, free_claims);
        let market = BoundedMarket::new(std::time::Duration::ZERO, &FOUR_FREE_SLOTS);
        let collections = a_riftbound_only();
        // The seller's first valuation: this test holds what that valuation's claim
        // holds, and for the same reason — until its work has really ended.
        let running = claim_uid(free_claims, SELLER).expect("the test's own claims start empty");

        let started = tokio::time::Instant::now();
        let (status, body) = answered(
            priced(
                &market,
                &budget,
                "2026-10-05",
                SELLER,
                &collections,
                Some("a1"),
            )
            .await,
        )
        .await;

        assert_eq!(
            market.names(),
            Vec::<String>::new(),
            "a second valuation for a seller who already has one read the market anyway"
        );
        assert_eq!(
            started.elapsed(),
            std::time::Duration::ZERO,
            "the seller's second request waited behind the first instead of answering at once"
        );
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["seriesError"], json!(SERIES_ERROR), "{body}");
        assert_eq!(
            body["saved"],
            json!("a1"),
            "a save that committed keeps its id when the seller is already valuing: {body}"
        );
        assert_eq!(
            FOUR_FREE_SLOTS.available_permits(),
            MAX_CONCURRENT_VALUATIONS,
            "a valuation refused for its seller still took one of the process's slots"
        );

        // The control: the same call once the first valuation is over does read, and
        // giving the claim back is the answer's own doing, not this test's.
        drop(running);
        let (status, body) = answered(
            priced(
                &market,
                &budget,
                "2026-10-05",
                SELLER,
                &collections,
                Some("a1"),
            )
            .await,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(
            market.names(),
            vec!["other_games".to_string()],
            "a seller with nothing running never reached their market"
        );
        assert_eq!(body["seriesError"], Json::Null, "{body}");
        assert!(
            free_claims.lock().unwrap().is_empty(),
            "a valuation that answered left its seller claimed forever"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_valuation_that_ran_out_of_time_gives_its_seller_the_next_one() {
        // The deadline half of the claim's life. A market that costs more than the
        // valuation is allowed ends it at twelve seconds with its reads still in flight,
        // and the seller must not be locked out by work that is no longer anybody's
        // answer: the next request from the same uid reaches its market again.
        static ONE_SLOT: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);
        let claims = claims_set();
        let budget = bounds(&ONE_SLOT, claims);
        let market = BoundedMarket::new(
            VALUATION_DEADLINE + std::time::Duration::from_secs(1),
            &ONE_SLOT,
        );
        let collections = a_riftbound_only();
        let (_, first) =
            answered(priced(&market, &budget, "2026-10-05", SELLER, &collections, None).await)
                .await;
        assert_eq!(first["seriesError"], json!(SERIES_ERROR), "{first}");
        assert!(
            claims.lock().unwrap().is_empty(),
            "a valuation whose deadline fired still holds its seller"
        );
        let (_, second) =
            answered(priced(&market, &budget, "2026-10-05", SELLER, &collections, None).await)
                .await;
        assert_eq!(
            market.names().len(),
            2,
            "the seller of a valuation that timed out was refused a second read by a claim nobody holds: {second}"
        );
    }

    #[tokio::test]
    async fn every_other_method_is_the_routes_own_405() {
        // A preflight lands here too, exactly as on the history route: `OPTIONS` is
        // not one of the two methods the contract has.
        let response = portfolio_collections_other().await;
        assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED);
        assert_eq!(
            response
                .headers()
                .get(header::ALLOW)
                .map(|value| value.as_bytes()),
            Some("GET, POST".as_bytes())
        );
        assert_eq!(
            response
                .headers()
                .get(header::CACHE_CONTROL)
                .map(|value| value.as_bytes()),
            Some("private, no-store".as_bytes())
        );
    }

    #[test]
    fn an_answer_of_the_route_is_never_cacheable() {
        let response = collections_error(*unknown_action_error());
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert_eq!(
            response
                .headers()
                .get(header::CACHE_CONTROL)
                .map(|value| value.as_bytes()),
            Some("private, no-store".as_bytes()),
            "a failed read of someone's collections is not cacheable either"
        );

        // A token whose subject is absent addresses nobody, so no list is stored
        // under the empty uid for the next such token to find.
        assert_eq!(
            owner_uid("").unwrap_err().status(),
            StatusCode::UNAUTHORIZED,
            "a uid-less token is not a seller"
        );
        assert_eq!(owner_uid("user-1").unwrap(), "user-1");
    }

    #[test]
    fn a_body_that_cannot_be_read_is_not_treated_as_an_empty_one() {
        // The lenient `req.body || {}` of the Node handlers turned `{"name":` into a
        // save with no name and a garbage delete into a list that does not exist, so
        // the route answered as if it had understood a request that said nothing.
        for raw in [
            r#"{"name":"#,
            "null",
            r#"[{ "name": "Vault" }]"#,
            "not json",
        ] {
            let error = write_body(&Bytes::from(raw.to_string())).unwrap_err();
            assert_eq!(error.status(), StatusCode::BAD_REQUEST, "body={raw}");
            assert_eq!(
                error.body(),
                json!({ "error": "Invalid JSON request body." }),
                "a malformed body is the runtime's own 400, with no code: body={raw}"
            );
        }

        // An absent body is not malformed input: it is the empty object, which each
        // write then refuses for what it is — a save with no name, a delete with no id.
        // Blank bytes are the same thing, because that is what the runtime trims them to.
        assert_eq!(write_body(&Bytes::new()).unwrap(), json!({}));
        assert_eq!(write_body(&Bytes::from("  \n")).unwrap(), json!({}));
        assert_eq!(
            write_body(&Bytes::from(r#"{"id":"a1"}"#)).unwrap(),
            json!({ "id": "a1" })
        );
    }

    #[test]
    fn the_blueprint_query_reads_the_catalog_by_card_id() {
        assert!(
            POKEMON_BLUEPRINTS_SQL.contains("where card_id = any($1::bigint[])"),
            "{POKEMON_BLUEPRINTS_SQL}"
        );
        assert!(
            POKEMON_BLUEPRINTS_SQL.contains("blueprint_id::text"),
            "a bigint column arrives as the text a row is keyed by: {POKEMON_BLUEPRINTS_SQL}"
        );
    }
}
