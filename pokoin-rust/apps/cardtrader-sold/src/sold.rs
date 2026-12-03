//! `refresh_cardtrader_sold_daily`: observations → one row per blueprint, day
//! and slice (condition × language × reverse/foil × 1st edition × graded). An
//! inferred sale is priced at the cheapest other listing of its facet in the book of
//! the night it disappeared — see [`price_against_reference`].

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use serde_json::Value;

use crate::fx::{FxMap, FxSet};

use crate::engine::{Day, Engine, Episode, Reason, Status, MIN_AGE_DAYS};
use crate::listing::{round_pkn, sold_condition, Listing, Strings, EMPTY, REVERSE_FACET};

#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SoldKey {
    pub blueprint: i64,
    pub day: Day,
    pub condition: String,
    pub language: String,
    /// Pokémon: a reverse holo only. Every other game: any foil facet — [`row_reverse`].
    pub reverse: bool,
    pub first_edition: bool,
    pub graded: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SoldRow {
    pub key: SoldKey,
    pub median_pkn: f64,
    pub min_pkn: f64,
    pub max_pkn: f64,
    pub sold_qty: i64,
    pub listings: i64,
    pub sample_count: i64,
    pub graded_comments: Vec<String>,
}

/// What one facet's row accumulates: the prices it stores and the units, graded
/// comments and own-asking prices those prices came with.
type Group = (Vec<f64>, i64, BTreeSet<String>);

/// (night, facet, cheapest other ask) — what one book said about one facet on the night
/// it was taken. The engine records these while it walks the nights; [`Reference`] gathers
/// them per facet.
pub(crate) type NightFloor = (Day, FacetKey, f64);

impl SoldRow {
    /// A stored row, for the dry run that reports what a rewrite would change. `day` comes
    /// back as the text the table holds.
    pub fn from_json(row: &Value) -> Self {
        let number = |name: &str| row.get(name).and_then(Value::as_f64).unwrap_or(0.0);
        let text = |name: &str| {
            row.get(name)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string()
        };
        Self {
            key: SoldKey {
                blueprint: row
                    .get("blueprint")
                    .and_then(Value::as_i64)
                    .unwrap_or_default(),
                day: row
                    .get("day")
                    .and_then(Value::as_str)
                    .and_then(|day| crate::nights::parse_date(day).ok())
                    .map_or(0, crate::nights::day_of),
                condition: text("condition"),
                language: text("language"),
                reverse: row.get("reverse").and_then(Value::as_bool).unwrap_or(false),
                first_edition: row
                    .get("firstEdition")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                graded: row.get("graded").and_then(Value::as_bool).unwrap_or(false),
            },
            median_pkn: number("median"),
            min_pkn: number("min"),
            max_pkn: number("max"),
            sold_qty: row.get("qty").and_then(Value::as_i64).unwrap_or(0),
            listings: row.get("listings").and_then(Value::as_i64).unwrap_or(0),
            sample_count: row.get("samples").and_then(Value::as_i64).unwrap_or(0),
            graded_comments: row
                .get("gradedComments")
                .and_then(Value::as_array)
                .map(|list| {
                    list.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default(),
        }
    }

    /// The row's key as one line, for `--compare`'s diff report: a mismatch should be
    /// readable off the output, not re-derived from the table.
    pub fn key_text(&self) -> String {
        format!(
            "{} {} {}|{} rev={} 1st={} graded={}",
            self.key.blueprint,
            crate::nights::date_of(self.key.day),
            self.key.condition,
            self.key.language,
            self.key.reverse,
            self.key.first_edition,
            self.key.graded,
        )
    }

    /// Which facet fields differ from another row of the same blueprint and day. The
    /// blueprint and the day are already equal, so anything left here is a field the two
    /// writers spell or decide differently.
    fn facet_diff(&self, other: &Self) -> Vec<&'static str> {
        let mut out = Vec::new();
        if self.key.condition != other.key.condition {
            out.push("condition");
        }
        if self.key.language != other.key.language {
            out.push("language");
        }
        if self.key.reverse != other.key.reverse {
            out.push("reverse");
        }
        if self.key.first_edition != other.key.first_edition {
            out.push("first_edition");
        }
        if self.key.graded != other.key.graded {
            out.push("graded");
        }
        out
    }
}

/// One reason's share of a key-set difference, with the examples an operator can look up.
#[derive(Clone, Debug, Default)]
pub struct DiffBucket {
    pub count: usize,
    pub examples: Vec<String>,
}

impl DiffBucket {
    fn push(&mut self, example: String, limit: usize) {
        self.count += 1;
        if self.examples.len() < limit {
            self.examples.push(example);
        }
    }
}

/// The two key sets compared, as the rows the stored table has and the engine does not
/// and the rows the engine wrote and the table does not, each bucketed by the reason that
/// follows from the keys alone. This reports a difference and never fixes one: the reason
/// says which side to read, [`sold_rows_guarded`]'s drops say which engine rule skipped a
/// listing, and `refresh_cardtrader_sold_daily`'s `where` says which SQL predicate.
///
/// `rewritten` is the set of nights a roll would replace and `partial` the ones whose
/// book covered part of the catalog. A difference on a partial night is that book's
/// doing, so its buckets carry the suffix and the unsuffixed counts say what the rules
/// differ on over the nights both sides really saw.
pub fn key_diff(
    stored: &[SoldRow],
    ours: &[SoldRow],
    rewritten: &BTreeSet<Day>,
    partial: &BTreeSet<Day>,
    examples: usize,
) -> (BTreeMap<String, DiffBucket>, BTreeMap<String, DiffBucket>) {
    use std::collections::{HashMap, HashSet};

    let mut ours_by_bp_day: HashMap<(i64, Day), Vec<&SoldRow>> = HashMap::new();
    let mut stored_by_bp_day: HashMap<(i64, Day), Vec<&SoldRow>> = HashMap::new();
    for row in ours {
        ours_by_bp_day
            .entry((row.key.blueprint, row.key.day))
            .or_default()
            .push(row);
    }
    for row in stored {
        stored_by_bp_day
            .entry((row.key.blueprint, row.key.day))
            .or_default()
            .push(row);
    }
    let ours_keys: HashSet<&SoldKey> = ours.iter().map(|row| &row.key).collect();
    let stored_keys: HashSet<&SoldKey> = stored.iter().map(|row| &row.key).collect();

    // One pass per side: a row is missing from the other side because that side has no
    // row for the blueprint-day at all, or because a row is there under a facet this one
    // does not match. The second case names the field, which is the whole point.
    let diff = |left: &[SoldRow],
                right_keys: &HashSet<&SoldKey>,
                right_by_bp_day: &HashMap<(i64, Day), Vec<&SoldRow>>,
                right_name: &str|
     -> BTreeMap<String, DiffBucket> {
        let mut out: BTreeMap<String, DiffBucket> = BTreeMap::new();
        let mut slot = |reason: String, example: String| {
            out.entry(reason).or_default().push(example, examples)
        };
        for row in left {
            if right_keys.contains(&row.key) {
                continue;
            }
            // A night the replay has no book for is never rewritten, so a difference
            // there is not something this roll would change. A night whose book covered
            // part of the catalog is not either, and is counted under its own name: the
            // expansions the dump never reached are missing from it, not sold.
            let tail = if partial.contains(&row.key.day) {
                "_partial_night"
            } else if rewritten.contains(&row.key.day) {
                ""
            } else {
                slot("day_not_rewritten".to_string(), row.key_text());
                continue;
            };
            match right_by_bp_day.get(&(row.key.blueprint, row.key.day)) {
                None => slot(
                    format!("no_{name}_row_for_blueprint_day{tail}", name = right_name),
                    format!("{} (no {} row for it at all)", row.key_text(), right_name),
                ),
                Some(candidates) => {
                    // Prefer a candidate that agrees where the row can be matched, so the
                    // field that actually disagrees is the one reported.
                    let found = candidates
                        .iter()
                        .map(|other| (row.facet_diff(other), other))
                        .min_by_key(|(fields, _)| fields.len());
                    match found {
                        Some((fields, other)) if !fields.is_empty() => slot(
                            format!("{fields}{tail}", fields = fields.join("+")),
                            format!("{} ({} {})", row.key_text(), right_name, other.key_text()),
                        ),
                        // Same blueprint, same day, every facet field equal, and still no
                        // matching key: only a duplicate row on one side can do that.
                        _ => slot(
                            format!("duplicate_{name}_key{tail}", name = right_name),
                            row.key_text(),
                        ),
                    }
                }
            }
        }
        out
    };

    let only_stored = diff(stored, &ours_keys, &ours_by_bp_day, "engine");
    let only_ours = diff(ours, &stored_keys, &stored_by_bp_day, "stored");
    (only_stored, only_ours)
}

/// How many rows differ from a stored row in `reverse` and nothing else: same blueprint,
/// same night, same condition, language, edition and grading, the flag the other way.
/// `--compare` prints it per database, because that one field is the whole of the Pokémon
/// facet rule [`row_reverse`] changed and the lead has to see its size on production
/// before any write. A pair is counted once, and only when both sides actually have the
/// row, so a night the engine never priced contributes nothing.
pub fn reverse_only_pairs(
    stored: &[SoldRow],
    ours: &[SoldRow],
    examples: usize,
) -> (usize, Vec<String>) {
    use std::collections::HashMap;

    // The key without the flag: what two rows must share to be the same row arguing about
    // one column.
    type Slot<'a> = (i64, Day, &'a str, &'a str, bool, bool);
    fn slot(row: &SoldRow) -> Slot<'_> {
        (
            row.key.blueprint,
            row.key.day,
            row.key.condition.as_str(),
            row.key.language.as_str(),
            row.key.first_edition,
            row.key.graded,
        )
    }
    let mut open: HashMap<Slot<'_>, Vec<&SoldRow>> = HashMap::new();
    for row in ours {
        open.entry(slot(row)).or_default().push(row);
    }
    let mut pairs = 0;
    let mut out: Vec<String> = Vec::new();
    for row in stored {
        let Some(candidates) = open.get_mut(&slot(row)) else {
            continue;
        };
        let Some(found) = candidates
            .iter()
            .position(|other| other.key.reverse != row.key.reverse)
        else {
            continue;
        };
        let other = candidates.remove(found);
        pairs += 1;
        if out.len() < examples {
            out.push(format!("{} -> {}", row.key_text(), other.key_text()));
        }
    }
    (pairs, out)
}

/// A removed-listing "sale" priced more than this many times its facet's
/// reference is an overpriced ask a seller pulled, not a copy that changed hands.
/// The row stays in `cardtrader_market_listing_removed_history` untouched; only
/// its contribution to the sold series is skipped. A sale the guard rejects is not
/// thrown away at once: it waits as a pending observation, and a level the facet
/// keeps returning to counts — see [`level_recovers`].
pub const OUTLIER_FACTOR: f64 = 10.0;
/// `pro_floor_all_sql` reads an offer no dump saw for this many days as gone.
const OUTLIER_ASK_DAYS: Day = 3;
/// The trailing days of counted sales a facet's own series is measured over.
const OUTLIER_MEDIAN_DAYS: Day = 30;
/// One value is a price, not a median: neither a lone ask nor a lone counted sale
/// is a reference.
const OUTLIER_MEDIAN_SAMPLES: usize = 2;
/// How far a pending observation may sit from a rejected sale and still be the same
/// level. Recovery asks for a price the facet keeps returning to, not for anything
/// within [`OUTLIER_FACTOR`], so a pending observation outside this band neither
/// confirms nor blocks the candidate — see [`level_recovers`].
const LEVEL_BAND: f64 = 2.0;

/// Which listings of a facet form its reference set — the cheapest copy of the night's
/// book an inferred sale is capped to and the facet's ask median. `false` is every
/// listing of the facet; `true` is only the Zero (hub-eligible) ones, the sellers
/// CardTrader can move stock through, which is what `cardtrader_facet_prices` prices a
/// set from.
pub const REFERENCE_ZERO_ONLY: bool = false;

/// The group a live ask is measured over: `pro_floor_all_sql`'s `group by`, plus the
/// `graded` column this roll already splits rows on, so a slab is never priced against
/// a raw ask, plus the signed and altered copies. The table's own key stays
/// `(blueprint_id, observed_day, condition, language, reverse, first_edition, graded)`
/// — `scripts/sql/131_cardtrader_sold_daily_all_games.sql` — so a signed copy rolls
/// into the same row as an unsigned one; it is only never *priced* against it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) struct FacetKey {
    blueprint: i64,
    condition: u32,
    language: u32,
    /// The listing's whole foil facet, not the row's collapsed `reverse` boolean: a
    /// reverse holo and a cold foil are separate reference sets, so neither ever caps the
    /// other. The row key [`row_reverse`] folds them for Pokémon because that is the
    /// column `cardtrader_sold_daily` has; the cap has no reason to.
    foil: u32,
    first_edition: bool,
    graded: bool,
    /// `properties->>'signed'`: a signed copy is not capped by an unsigned ask.
    signed: bool,
    /// `properties->>'altered'`: the same for an altered copy.
    altered: bool,
}

impl FacetKey {
    pub(crate) fn of(listing: &Listing) -> Self {
        Self {
            blueprint: listing.blueprint,
            condition: listing.condition_key,
            language: listing.language_key,
            foil: listing.foil,
            first_edition: listing.first_edition,
            graded: listing.graded,
            signed: listing.signed,
            altered: listing.altered,
        }
    }
}

/// Whether one provisional sale price enters its day's median. The reference is the
/// larger of `ask_median` — the median of the facet's live asks — and `sold_median`,
/// the median of the sales this facet counted over the trailing month. Taking the
/// larger is what stops one cheap listing from pulling a whole facet's series out:
/// a sale is skipped only when it is over `OUTLIER_FACTOR` times both of them. A
/// facet with neither reference counts as it did before the guard, and exactly
/// `OUTLIER_FACTOR` times still counts.
pub fn counts_as_sale(price: f64, ask_median: Option<f64>, sold_median: Option<f64>) -> bool {
    let reference = [ask_median, sold_median]
        .into_iter()
        .flatten()
        .filter(|value| *value > 0.0)
        .fold(0.0, f64::max);
    reference == 0.0 || price <= reference * OUTLIER_FACTOR
}

/// The middle of a count, or the mean of the two middles — `percentile_cont(0.5)`.
fn median(mut values: Vec<f64>) -> f64 {
    values.sort_by(f64::total_cmp);
    percentile_cont(&values, 0.5)
}

/// A facet's median current live ask: a lone ask is a price, not a reference, so a
/// facet with one ask has none at all and no single cheap seller can pull a whole
/// facet's series down.
pub fn ask_median(asks: &[f64]) -> Option<f64> {
    (asks.len() >= OUTLIER_MEDIAN_SAMPLES).then(|| median(asks.to_vec()))
}

/// Whether a listing of a facet belongs to the reference set that caps an inferred
/// sale: every copy, or only the Zero (hub-eligible) ones under `zero_only`. The roll
/// passes [`REFERENCE_ZERO_ONLY`]; a test passes its own choice.
pub fn is_reference(listing: &Listing, zero_only: bool) -> bool {
    !zero_only || listing.zero
}

/// One copy of the facet still on the book when the replay ended: the last price it
/// carried and the last night a dump saw it, which is all [`Reference::ask_median`]
/// needs. The cap does not read these — see [`Reference::floors`].
struct LiveCopy {
    last_seen: Day,
    price: f64,
}

/// A facet's reference for the whole replay, in the two shapes its two rules need.
///
/// [`Reference::floors`] is the owner's rule's reference: what the facet's book looked
/// like on each night a sale of it vanished. [`Reference::ask_median`] is the merged
/// guard's ask reference, over the copies that survived to the end of the replay, and
/// it is only consulted for a sale with no floor on its night.
#[derive(Default)]
pub struct Reference {
    copies: Vec<LiveCopy>,
    floors: BTreeMap<Day, f64>,
}

impl Reference {
    /// The facet's cheapest other listing in the book of night `day`, as the replay
    /// recorded it while it walked that night. `None` for a night the replay had no
    /// book for and for a night on which nothing but the vanished copies were on sale:
    /// no reference, so the merged guard judges that sale.
    pub fn cheapest_on(&self, day: Day) -> Option<f64> {
        self.floors.get(&day).copied()
    }

    /// The same facet's median ask as of `as_of`, one ask being a price and not a
    /// median, exactly as the merged guard measured it.
    pub fn ask_median(&self, as_of: Day) -> Option<f64> {
        let prices: Vec<f64> = self
            .copies
            .iter()
            .filter(|copy| copy.last_seen >= as_of - OUTLIER_ASK_DAYS)
            .map(|copy| copy.price)
            .collect();
        ask_median(&prices)
    }
}

/// Each facet's reference set. The floors come from the replay itself, and the live
/// copies are read the way `pro_floor_all_sql` reads the book: copies left, not a
/// seller on vacation, priced above zero, and (since it is a book of live listings)
/// seen by a dump. The in-memory listing carries no seller type, so that last SQL
/// filter is not applied here.
pub(crate) fn reference_sets(engine: &Engine) -> FxMap<FacetKey, Reference> {
    let mut sets: FxMap<FacetKey, Reference> = FxMap::default();
    for book in engine.books.values() {
        for snap in book.values() {
            let listing = &snap.listing;
            if listing.quantity <= 0
                || listing.on_vacation
                || engine.seller_on_vacation(listing.seller)
                || !is_reference(listing, REFERENCE_ZERO_ONLY)
            {
                continue;
            }
            let Some(price) = listing.price_pkn.filter(|price| *price > 0.0) else {
                continue;
            };
            let reference = sets.entry(FacetKey::of(listing)).or_default();
            reference.copies.push(LiveCopy {
                last_seen: snap.last_seen,
                price,
            });
        }
    }
    for &(day, facet, price) in engine.floors() {
        sets.entry(facet).or_default().floors.insert(day, price);
    }
    sets
}

/// The owner's rule (2026-12-02), which replaces the guard wherever the facet had a
/// reference on the night in question: an inferred sale is recorded at `min(its own
/// price, the cheapest copy of the same facet that was on sale the night it vanished)`,
/// and it counts. A pulled listing above that copy can never set a price above it; a
/// pulled listing that WAS the cheapest keeps its own price, since the cap only ever
/// lowers. With nothing else on the facet's book that night, nothing measures the facet,
/// so the merged behaviour stands: the 10x guard against the facet's references, and the
/// pending observation a repeated level recovers.
///
/// `cheapest` is [`Reference::cheapest_on`], the facet's cheapest other copy in the book
/// of the night this sale vanished, and `ask_median` [`Reference::ask_median`], both
/// `None` for a facet the replay has no reference for. A quantity drop is not priced
/// this way: the book still holds that stack, so its own ask is not a copy of it.
#[allow(clippy::too_many_arguments)] // one argument per input the rule reads
pub(crate) fn price_against_reference(
    inferred: bool,
    price: f64,
    cheapest: Option<f64>,
    ask_median: Option<f64>,
    sold_median: Option<f64>,
    day: Day,
    pending: &[Pending],
    seller: u32,
) -> SalePrice {
    if !inferred {
        return SalePrice::Own(price);
    }
    if let Some(cheapest) = cheapest {
        // A pulled listing that WAS the cheapest keeps its own price: the cap never
        // raises a sale to the ask, and only a lowered number is capped provenance.
        return if cheapest < price {
            SalePrice::Capped(cheapest)
        } else {
            SalePrice::Own(price)
        };
    }
    if counts_as_sale(price, ask_median, sold_median) || level_recovers(day, price, seller, pending)
    {
        return SalePrice::Own(price);
    }
    SalePrice::Skipped
}

/// What [`price_against_reference`] decided about one provisional sale.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SalePrice {
    /// The sale at its own price: it was the cheapest copy, or nothing else was live.
    Own(f64),
    /// The sale at the facet's cheapest live copy, which is below its own price.
    Capped(f64),
    /// The guard rejected it and no repeated level recovered it.
    Skipped,
}

/// A sale the guard rejected, kept for the rest of the run as its facet's own
/// pending observation. Nothing is stored: the next night's replay starts from the
/// book again, and a level that is real shows up in the book every time.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Pending {
    day: Day,
    price: f64,
    seller: u32,
}

/// Whether a rejected sale is a level the facet keeps returning to rather than one
/// ask that left. It counts when pending observations within [`LEVEL_BAND`] of its
/// price — the only ones that speak to this candidate, the rest being different
/// events — sit on at least [`OUTLIER_MEDIAN_SAMPLES`] distinct days before it: one
/// is a price, not a repetition, and two rejections of the same day are one event.
/// Sellers count too: a single seller pulling and relisting the same stack is the
/// same listing leaving twice, so where a seller is known the confirming set needs
/// [`OUTLIER_MEDIAN_SAMPLES`] of them.
fn level_recovers(day: Day, price: f64, seller: u32, pending: &[Pending]) -> bool {
    let earlier: Vec<&Pending> = pending
        .iter()
        .filter(|seen| seen.day < day)
        .filter(|seen| seen.price * LEVEL_BAND >= price && seen.price <= price * LEVEL_BAND)
        .collect();
    let days: BTreeSet<Day> = earlier.iter().map(|seen| seen.day).collect();
    if days.len() < OUTLIER_MEDIAN_SAMPLES {
        return false;
    }
    let sellers: FxSet<u32> = earlier
        .iter()
        .map(|seen| seen.seller)
        .chain([seller])
        .filter(|known| *known != EMPTY)
        .collect();
    // A confirming set with no seller known at all measures nothing, so the day
    // count alone decides it.
    sellers.is_empty() || sellers.len() >= OUTLIER_MEDIAN_SAMPLES
}

/// One sale the roll may count, with everything the row needs.
struct Sale {
    facet: FacetKey,
    key: SoldKey,
    price: f64,
    quantity: i64,
    seller: u32,
    /// A vanished stack, priced against the facet's book of its night. A quantity drop
    /// is a sale the book still holds a part of, so its own ask is not a copy of itself.
    inferred: bool,
    comment: Option<Box<str>>,
}

/// Why one removal episode is not a sold row. The `--compare` pass counts these per
/// reason so the difference against the stored table can be attributed rather than
/// argued about; nothing here changes what the roll writes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Drop {
    /// No reason that sells: id rotation, vacation, a whole-shop withdraw, a cutover.
    NotSale,
    /// No dump in this replay ever saw the listing, so its price is not ours to know.
    NotObserved,
    /// The event was taken back: a suspicious night, or a copy that came back.
    NotProvisional,
    /// Listed for less than [`MIN_AGE_DAYS`], which the rules do not treat as a listing.
    TooYoung,
    /// No positive PKN price on the row.
    NoPrice,
    /// That listing id vanished on more than one day, so no single day can be blamed.
    SoldTwice,
    /// A copy of that listing id is still on the book.
    StillListed,
    /// Its condition or language has no sold code, so there is no facet to key it on.
    NoKey,
}

impl Drop {
    pub fn name(self) -> &'static str {
        match self {
            Drop::NotSale => "not_a_sale_reason",
            Drop::NotObserved => "never_seen_by_a_dump",
            Drop::NotProvisional => "event_retracted",
            Drop::TooYoung => "listed_under_three_days",
            Drop::NoPrice => "no_positive_price",
            Drop::SoldTwice => "same_listing_sold_twice",
            Drop::StillListed => "copy_still_on_the_book",
            Drop::NoKey => "no_condition_or_language",
        }
    }
}

/// The episode as the roll sees it: a sale, or the first rule of [`sale_of`] that
/// refused it.
fn sale_of(
    strings: &Strings,
    episode: &Episode,
    sale_days: &FxMap<u64, BTreeSet<Day>>,
    live: &FxSet<u64>,
    pokemon: bool,
) -> Result<Sale, Drop> {
    if !episode.reason.is_sale() {
        // The engine already names a young removal its own reason, so the two rules that
        // refuse a removal get two buckets here.
        return Err(if episode.reason == Reason::YoungListingRemoved {
            Drop::TooYoung
        } else {
            Drop::NotSale
        });
    }
    if !episode.observed {
        return Err(Drop::NotObserved);
    }
    if episode.status != Status::Provisional {
        return Err(Drop::NotProvisional);
    }
    if episode.first_seen > episode.removed_day - MIN_AGE_DAYS {
        return Err(Drop::TooYoung);
    }
    let Some(price) = episode.listing.price_pkn.filter(|price| *price > 0.0) else {
        return Err(Drop::NoPrice);
    };
    if episode.reason == Reason::InferredSale {
        let once = sale_days
            .get(&episode.listing.id)
            .is_some_and(|days| days.len() == 1);
        if !once {
            return Err(Drop::SoldTwice);
        }
        if live.contains(&episode.listing.id) {
            return Err(Drop::StillListed);
        }
    }
    let facet = FacetKey::of(&episode.listing);
    let Some(key) = sold_key(strings, &episode.listing, episode.removed_day, pokemon) else {
        return Err(Drop::NoKey);
    };
    Ok(Sale {
        facet,
        key,
        price,
        quantity: i64::from(episode.listing.quantity),
        seller: episode.listing.seller,
        inferred: episode.reason == Reason::InferredSale,
        comment: episode.listing.comment.clone(),
    })
}

/// The row's `reverse` column from the listing's foil facet.
///
/// Pokémon: [`crate::listing::listing_is_reverse`], so a cold foil, a rainbow foil or a
/// "Gold Cold Foil" is an ordinary copy of the printing and only a reverse holo is
/// `reverse` — exactly what
/// `refresh_cardtrader_sold_daily` writes (`scripts/sql/cardtrader-listing-qty-diff.sql:72`-`86`,
/// called at `scripts/sql/sanitize-same-stack-still-listed-inferred-sales.sql:142`-`146`) and
/// what the sold graph's reader expects (`crates/external/src/price_sources.rs:98`-`101`:
/// "Pokémon's only finish is reverse"). Before this rule the engine wrote any facet as
/// `reverse`, which folded a Pokémon cold-foil sale into its reverse-holo row.
///
/// Every other game: any foil facet, unchanged, because the 15 game databases were filled
/// that way and their readers still read it that way.
pub fn row_reverse(pokemon: bool, facet: &str) -> bool {
    if pokemon {
        facet == REVERSE_FACET
    } else {
        !facet.is_empty()
    }
}

/// The row's sold facet: the collapsed condition and the sold language, exactly
/// as the graph's slices read them.
fn sold_key(strings: &Strings, listing: &Listing, day: Day, pokemon: bool) -> Option<SoldKey> {
    let condition = strings.get(listing.condition);
    let condition = if condition.is_empty() {
        "NM"
    } else {
        condition
    };
    let condition = sold_condition(condition)?;
    let language = strings.get(listing.sold_language).to_string();
    if language.is_empty() {
        return None;
    }
    Some(SoldKey {
        blueprint: listing.blueprint,
        day,
        condition,
        language,
        reverse: row_reverse(pokemon, strings.get(listing.foil)),
        first_edition: listing.first_edition,
        graded: listing.graded,
    })
}

/// The facet's median of the sales the guard kept before `day` — never the day
/// under judgment, so an outlier cannot vouch for itself — when that series has
/// the samples a median needs.
fn median_before(counted: &VecDeque<(Day, f64)>, day: Day) -> Option<f64> {
    let prices: Vec<f64> = counted
        .iter()
        .filter(|(seen, _)| *seen < day)
        .map(|(_, price)| *price)
        .collect();
    if prices.len() < OUTLIER_MEDIAN_SAMPLES {
        return None;
    }
    Some(median(prices))
}

/// Rows for removed days in `[from, to]`, from the engine's final state (the
/// last night's full rebuild). Every night is priced from the replay's own book.
pub fn sold_rows(engine: &Engine, strings: &Strings, from: Day, to: Day) -> Vec<SoldRow> {
    sold_rows_guarded(engine, strings, from, to).0
}

/// The roll with what it decided: the rows, per removed day how many sale rows the
/// outlier guard skipped, and per reason how many removals in the window never became a
/// sale row at all. A skipped sale is pending, not lost: a level its facet keeps
/// returning to counts, and the days that waited for it stay out of the series.
pub fn sold_rows_guarded(
    engine: &Engine,
    strings: &Strings,
    from: Day,
    to: Day,
) -> (Vec<SoldRow>, BTreeMap<Day, usize>, BTreeMap<Drop, usize>) {
    // once_sold: a vanished listing counts on exactly one day.
    let mut sale_days: FxMap<u64, BTreeSet<Day>> = FxMap::default();
    for episode in engine
        .episodes
        .iter()
        .filter(|e| e.observed && e.reason != Reason::QuantityDecreased)
    {
        sale_days
            .entry(episode.listing.id)
            .or_default()
            .insert(episode.removed_day);
    }
    let live = engine.live_listing_ids();
    let references = reference_sets(engine);
    // Every sale of the replay, by facet and then by day, so each day is measured
    // against the sales the nights before it already counted. The refusals are counted
    // for the days this pass writes, which is what `--compare` attributes a row-count
    // difference with.
    let mut sales: Vec<Sale> = Vec::new();
    let mut drops: BTreeMap<Drop, usize> = BTreeMap::new();
    for episode in engine.episodes.iter() {
        match sale_of(strings, episode, &sale_days, &live, engine.pokemon) {
            Ok(sale) => sales.push(sale),
            Err(drop) => {
                if episode.removed_day >= from && episode.removed_day <= to {
                    *drops.entry(drop).or_default() += 1;
                }
            }
        }
    }
    sales.sort_unstable_by_key(|sale| (sale.facet, sale.key.day));

    let mut groups: BTreeMap<SoldKey, Group> = BTreeMap::new();
    let mut skipped: BTreeMap<Day, usize> = BTreeMap::new();
    let mut counted: VecDeque<(Day, f64)> = VecDeque::new();
    let mut pending: Vec<Pending> = Vec::new();
    let mut facet: Option<FacetKey> = None;
    for sale in sales.iter() {
        // The replay reaches further back than the roll writes: an older day only
        // feeds the median the written days are measured against.
        let in_window = sale.key.day >= from && sale.key.day <= to;
        if facet != Some(sale.facet) {
            facet = Some(sale.facet);
            counted.clear();
            pending.clear();
        }
        while counted
            .front()
            .is_some_and(|(seen, _)| *seen < sale.key.day - OUTLIER_MEDIAN_DAYS)
        {
            counted.pop_front();
        }
        pending.retain(|seen| seen.day >= sale.key.day - OUTLIER_MEDIAN_DAYS);
        let book = references.get(&sale.facet);
        // The reference is the facet's book of this very night: whatever else was on
        // sale when this listing left, at the price it carried that night. A night the
        // replay has no book for has no reference, so the merged guard judges it — with
        // no stored-ask fallback, since a night without a book is not rewritten at all.
        let cheapest = book.and_then(|set| set.cheapest_on(sale.key.day));
        let decided = price_against_reference(
            sale.inferred,
            sale.price,
            cheapest,
            book.and_then(|set| set.ask_median(sale.key.day)),
            median_before(&counted, sale.key.day),
            sale.key.day,
            &pending,
            sale.seller,
        );
        let price = match decided {
            SalePrice::Skipped => {
                pending.push(Pending {
                    day: sale.key.day,
                    price: sale.price,
                    seller: sale.seller,
                });
                if in_window {
                    *skipped.entry(sale.key.day).or_default() += 1;
                }
                continue;
            }
            SalePrice::Own(price) => price,
            SalePrice::Capped(price) => price,
        };
        // The window holds the asking price the sale went to market at, not the capped
        // one the row stores: a facet with one cheap copy would else judge its own
        // later sales against that copy's floor, and the cap would starve the guard.
        counted.push_back((sale.key.day, sale.price));
        if !in_window {
            continue;
        }
        let entry = groups
            .entry(sale.key.clone())
            .or_insert_with(|| (Vec::new(), 0, BTreeSet::new()));
        entry.0.push(price);
        entry.1 += sale.quantity;
        if sale.key.graded {
            if let Some(comment) = &sale.comment {
                entry.2.insert(comment.to_string());
            }
        }
    }
    let rows = groups
        .into_iter()
        .map(|(key, (mut prices, quantity, comments))| {
            prices.sort_by(f64::total_cmp);
            let count = prices.len() as i64;
            SoldRow {
                graded_comments: if key.graded {
                    comments.into_iter().collect()
                } else {
                    Vec::new()
                },
                key,
                // The prices are whole PKN by the time they get here (`listing::price_pkn`
                // rounds the conversion); the interpolated median of an even count is the
                // one value this roll can still halve, and `cardtrader_sold_daily` has no
                // scale to hold it. Rounding all three keeps every report surface whole.
                median_pkn: round_pkn(percentile_cont(&prices, 0.5)),
                min_pkn: round_pkn(prices[0]),
                max_pkn: round_pkn(prices[prices.len() - 1]),
                sold_qty: quantity,
                listings: count,
                sample_count: count,
            }
        })
        .collect();
    (rows, skipped, drops)
}

/// Postgres `percentile_cont` over sorted values.
pub fn percentile_cont(sorted: &[f64], fraction: f64) -> f64 {
    if sorted.is_empty() {
        return f64::NAN;
    }
    let position = fraction * (sorted.len() - 1) as f64;
    let low = position.floor() as usize;
    let high = position.ceil() as usize;
    sorted[low] + (sorted[high] - sorted[low]) * (position - low as f64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percentile_interpolates_like_postgres() {
        assert_eq!(percentile_cont(&[1.0], 0.5), 1.0);
        assert_eq!(percentile_cont(&[1.0, 4.0], 0.5), 2.5);
        assert_eq!(percentile_cont(&[1.0, 2.0, 10.0], 0.5), 2.0);
    }

    #[test]
    fn a_day_s_prices_keep_their_median_above_their_own_cheapest_sale() {
        // The roll's three stored prices come out of one sorted list of that day's sales,
        // so pulling a facet down to the night's cheapest ask pulls the day's cheapest
        // with it. 22 copies of one pulled listing at 4.60 EUR is the shape the production
        // compare printed: the median equals the minimum rather than sitting under it.
        let dusty = 4.6_f64 / 0.005;
        assert_ne!(dusty, 920.0);
        let capped = vec![dusty; 22];
        assert_eq!(percentile_cont(&capped, 0.5), dusty);
        assert_eq!(capped[0], dusty);
        // A day that mixes a capped pull with a sale that needed no cap keeps its spread:
        // the floor of the night is the minimum, the median stands inside the list.
        let mixed = [900.0, 1_000.0, 1_210.0, 1_500.0];
        let median = percentile_cont(&mixed, 0.5);
        assert_eq!(median, 1_105.0);
        assert!(median >= mixed[0] && median <= mixed[mixed.len() - 1]);
        // An even count interpolates between the two middles, which is the one value here
        // that can land on a half and the reason the write boundary rounds.
        assert_eq!(percentile_cont(&[1_210.0, 1_211.0], 0.5), 1_210.5);
    }

    #[test]
    fn the_outlier_guard_counts_up_to_ten_times_the_reference() {
        // Exactly ten times the reference counts, the smallest step above it does not.
        assert!(counts_as_sale(620.0, Some(62.0), Some(20.0)));
        assert!(!counts_as_sale(620.0001, Some(62.0), Some(20.0)));
        // The live ask is the reference; the median only stands in without it.
        assert!(counts_as_sale(400.0, Some(900.0), Some(20.0)));
        assert!(!counts_as_sale(400.0, None, Some(20.0)));
        // A facet the guard cannot measure keeps its row, and an unusable
        // reference is no reference at all.
        assert!(counts_as_sale(1_800.0, None, None));
        assert!(counts_as_sale(1_800.0, Some(0.0), None));
    }

    #[test]
    fn the_guard_takes_the_larger_median_as_the_reference() {
        // The larger median measures the sale, so a 2 PKN ask cannot pull down a
        // facet whose counted sales clear 155 PKN — nor the other way around.
        assert!(counts_as_sale(300.0, Some(2.0), Some(155.0)));
        assert!(counts_as_sale(300.0, Some(155.0), Some(2.0)));
        assert!(!counts_as_sale(1_900.0, Some(150.0), Some(160.0)));
    }

    #[test]
    fn a_facets_lone_live_ask_has_no_median_to_measure_by() {
        // A facet's ask reference is its median, and it needs two asks to exist.
        assert_eq!(ask_median(&[]), None);
        assert_eq!(ask_median(&[2.0]), None);
        assert_eq!(ask_median(&[22.0, 38.0, 40.0, 40.0, 48.0]), Some(40.0));
        assert_eq!(ask_median(&[22.0, 38.0, 40.0, 44.0]), Some(39.0));
    }

    #[test]
    fn a_recovered_level_needs_two_earlier_days_and_two_sellers() {
        let one_day = [Pending {
            day: 4,
            price: 300.0,
            seller: 7,
        }];
        // One pending observation is one event: it confirms nothing.
        assert!(!level_recovers(6, 300.0, 7, &one_day));
        let two_days = [
            Pending {
                day: 4,
                price: 300.0,
                seller: 7,
            },
            Pending {
                day: 5,
                price: 300.0,
                seller: 7,
            },
        ];
        // Two days of one seller is that seller's own listing pulled and relisted.
        assert!(!level_recovers(6, 300.0, 7, &two_days));
        // A second seller asking the same level is a market, not one shop.
        assert!(level_recovers(6, 300.0, 8, &two_days));
        // The day must be earlier: a rejection of the day under judgment says nothing.
        assert!(!level_recovers(4, 300.0, 8, &two_days));
        // Two rejections of one day are still one event.
        assert!(!level_recovers(
            6,
            300.0,
            8,
            &[
                Pending {
                    day: 4,
                    price: 300.0,
                    seller: 7,
                },
                Pending {
                    day: 4,
                    price: 300.0,
                    seller: 8,
                },
            ]
        ));
        // Where no listing carries a seller at all, nothing measures that, and the
        // day count alone decides.
        assert!(level_recovers(
            6,
            300.0,
            EMPTY,
            &[
                Pending {
                    day: 4,
                    price: 300.0,
                    seller: EMPTY,
                },
                Pending {
                    day: 5,
                    price: 300.0,
                    seller: EMPTY,
                },
            ]
        ));
    }

    #[test]
    fn a_recovered_level_holds_a_band_and_not_a_spike() {
        let two_days = [
            Pending {
                day: 4,
                price: 300.0,
                seller: 7,
            },
            Pending {
                day: 5,
                price: 300.0,
                seller: 8,
            },
        ];
        // The band is LEVEL_BAND wide in both directions of the candidate, and its
        // edges still count. It measured ten times until round four: a facet that
        // keeps pulling 30 PKN asks is not a facet that sells at 300 PKN.
        assert!(level_recovers(6, 150.0, 9, &two_days));
        assert!(!level_recovers(6, 149.9, 9, &two_days));
        assert!(level_recovers(6, 600.0, 9, &two_days));
        assert!(!level_recovers(6, 600.01, 9, &two_days));
        assert!(!level_recovers(6, 30.0, 9, &two_days));
        assert!(!level_recovers(6, 3_000.0, 9, &two_days));
        // A removal far above the level the facet keeps asking is a different event.
        assert!(!level_recovers(6, 9_000.0, 9, &two_days));
    }

    #[test]
    fn a_pending_level_has_to_be_the_same_level() {
        let pulled = [
            Pending {
                day: 1,
                price: 1_500.0,
                seller: 7,
            },
            Pending {
                day: 2,
                price: 3_000.0,
                seller: 8,
            },
        ];
        // Two pulls at two different prices are two pulls, not a market at a third.
        // Their mean was the reference until round four, so 20 000 PKN — two hundred
        // times a 100 PKN book — counted.
        assert!(!level_recovers(3, 20_000.0, 7, &pulled));
        // A price between them is still the same level in both directions.
        assert!(level_recovers(3, 2_250.0, 7, &pulled));
        // Only the observation inside the band vouches, and one of them confirms
        // nothing, so 3 100 PKN waits.
        assert!(!level_recovers(3, 3_100.0, 9, &pulled));
        // Add that waiting day and the same level has come back three times over two
        // sellers, which is a market.
        let three = [
            pulled[0],
            pulled[1],
            Pending {
                day: 3,
                price: 3_100.0,
                seller: 9,
            },
        ];
        assert!(level_recovers(4, 2_900.0, 7, &three));
    }

    #[test]
    fn an_inferred_sale_is_capped_by_the_cheapest_live_copy() {
        use SalePrice::{Capped, Own, Skipped};
        // Where a copy of the facet stayed on sale, the removal is recorded at
        // min(its own price, that copy) and counts: neither the 10x reference nor a
        // pending level is consulted, even though 1 500 PKN is far above both medians.
        assert_eq!(
            price_against_reference(
                true,
                1_500.0,
                Some(100.0),
                Some(900.0),
                Some(950.0),
                6,
                &[],
                7
            ),
            Capped(100.0)
        );
        // The pull that was itself the cheapest copy keeps its own price: the cap never
        // raises a sale to the ask.
        assert_eq!(
            price_against_reference(true, 100.0, Some(500.0), Some(20.0), None, 6, &[], 7),
            Own(100.0)
        );
        // With no live copy nothing measures the facet, so the merged rule stands: the
        // guard for a price far above its references, and the count for one inside them.
        assert_eq!(
            price_against_reference(true, 1_800.0, None, Some(40.0), Some(45.0), 6, &[], 7),
            Skipped
        );
        assert_eq!(
            price_against_reference(true, 400.0, None, Some(62.0), Some(20.0), 6, &[], 7),
            Own(400.0)
        );
        // A quantity drop is a sale the book still holds a part of: never capped.
        assert_eq!(
            price_against_reference(false, 1_500.0, Some(100.0), Some(20.0), None, 6, &[], 7),
            Own(1_500.0)
        );
    }

    #[test]
    fn a_floor_caps_only_the_night_that_book_measured() {
        let set = Reference {
            copies: vec![
                LiveCopy {
                    last_seen: 30,
                    price: 100.0,
                },
                LiveCopy {
                    last_seen: 20,
                    price: 200.0,
                },
            ],
            floors: [(14, 1.0), (15, 100.0), (19, 50.0)].into_iter().collect(),
        };
        // Each night is capped by the cheapest other copy of its own book, whatever the
        // facet looks like at the end of the replay.
        assert_eq!(set.cheapest_on(14), Some(1.0));
        assert_eq!(set.cheapest_on(15), Some(100.0));
        assert_eq!(set.cheapest_on(19), Some(50.0));
        // A night the replay had no book for, or one whose book held no other copy of
        // the facet, has no floor: the merged guard judges that sale instead.
        assert_eq!(set.cheapest_on(16), None);
        assert_eq!(set.cheapest_on(20), None);
        // The guard's median keeps the copies a dump saw within OUTLIER_ASK_DAYS, and a
        // lone copy is a price rather than a median.
        assert_eq!(set.ask_median(20), Some(150.0));
        assert_eq!(set.ask_median(30), None);
    }

    fn row(
        blueprint: i64,
        day: Day,
        condition: &str,
        language: &str,
        reverse: bool,
        first_edition: bool,
        graded: bool,
    ) -> SoldRow {
        SoldRow {
            key: SoldKey {
                blueprint,
                day,
                condition: condition.to_string(),
                language: language.to_string(),
                reverse,
                first_edition,
                graded,
            },
            median_pkn: 100.0,
            min_pkn: 100.0,
            max_pkn: 100.0,
            sold_qty: 1,
            listings: 1,
            sample_count: 1,
            graded_comments: Vec::new(),
        }
    }

    #[test]
    fn a_stored_row_keeps_the_day_s_own_cheapest_sale() {
        use serde_json::json;
        // `db::read_rows` selects the spread, and the compare floors a median at it rather
        // than at 1 PKN, so a stored row survives the write boundary the way the table holds
        // it — whole, and never under what someone actually paid that night.
        let stored = SoldRow::from_json(&json!({
            "blueprint": 4, "day": "2026-11-27", "condition": "NM", "language": "EN",
            "reverse": false, "firstEdition": false, "graded": false,
            "median": 1210.0, "min": 1000.0, "max": 1500.0,
            "qty": 3, "listings": 3, "samples": 3,
        }));
        assert_eq!(
            (stored.min_pkn, stored.median_pkn, stored.max_pkn),
            (1_000.0, 1_210.0, 1_500.0)
        );
        assert_eq!(stored.sample_count, 3);
        assert_eq!(
            (
                crate::db::stored_price(stored.min_pkn, 1),
                crate::db::stored_price(
                    stored.median_pkn,
                    crate::db::stored_price(stored.min_pkn, 1)
                ),
                crate::db::stored_price(stored.max_pkn, crate::db::stored_price(stored.min_pkn, 1)),
            ),
            (1_000, 1_210, 1_500)
        );
        // A stored row whose median sits under its own cheapest — the shape a cap could
        // leave if the cap ever touched a stored row — comes back up to the cheapest.
        assert_eq!(crate::db::stored_price(900.0, 1_000), 1_000);
    }

    #[test]
    fn the_key_diff_names_the_field_that_splits_a_row() {
        let ours = [
            row(1, 10, "NM", "en", false, false, false),
            row(2, 10, "NM", "en", true, false, false),
            row(3, 11, "NM", "en", false, false, false),
        ];
        let stored = [
            // Same blueprint, same day, the language spelled the other way.
            row(1, 10, "NM", "EN", false, false, false),
            // Same again, the foil judged the other way.
            row(2, 10, "NM", "en", false, false, false),
            // A facet the engine wrote no row for at all.
            row(4, 10, "LP", "it", false, false, false),
            // A night the replay has no book for, so this roll would not touch it.
            row(5, 12, "NM", "en", false, false, false),
        ];
        let rewritten: BTreeSet<Day> = [10, 11].into_iter().collect();
        let no_partial: BTreeSet<Day> = BTreeSet::new();
        let (only_stored, only_ours) = key_diff(&stored, &ours, &rewritten, &no_partial, 10);
        assert_eq!(only_stored["language"].count, 1);
        assert_eq!(only_stored["reverse"].count, 1);
        assert_eq!(only_stored["no_engine_row_for_blueprint_day"].count, 1);
        assert_eq!(only_stored["day_not_rewritten"].count, 1);
        assert_eq!(only_ours["language"].count, 1);
        assert_eq!(only_ours["reverse"].count, 1);
        assert_eq!(only_ours["no_stored_row_for_blueprint_day"].count, 1);
        // The example carries both keys, so the split is readable off the output.
        let example = &only_stored["language"].examples[0];
        assert!(example.contains("NM|EN"), "{example}");
        assert!(example.contains("(engine 1 "), "{example}");
        // A row the two sides agree on is in neither bucket.
        let agree = [row(1, 10, "NM", "en", false, false, false)];
        let (both, ours_only) = key_diff(&agree, &agree, &rewritten, &no_partial, 10);
        assert!(both.is_empty() && ours_only.is_empty());
    }

    /// The nights whose dump died part-way are counted apart from the ones the roll
    /// rewrites: a row missing there is an expansion the book never held, not a rule
    /// that lost a sale.
    #[test]
    fn a_partial_night_splits_its_rows_out_of_the_complete_ones() {
        let ours = [
            row(1, 10, "NM", "en", false, false, false),
            row(4, 11, "NM", "en", false, false, false),
        ];
        let stored = [
            row(1, 10, "NM", "en", false, false, false),
            // The expansion the killed dump never reached, on the night it died.
            row(2, 11, "NM", "en", false, false, false),
            // The same shape on a night the replay saw whole.
            row(3, 12, "NM", "en", false, false, false),
            // A facet split, which belongs to its night's kind as much as a missing row.
            row(4, 11, "NM", "EN", false, false, false),
        ];
        let rewritten: BTreeSet<Day> = [10, 12].into_iter().collect();
        let partial: BTreeSet<Day> = [11].into_iter().collect();
        let (only_stored, only_ours) = key_diff(&stored, &ours, &rewritten, &partial, 10);
        assert_eq!(
            only_stored["no_engine_row_for_blueprint_day_partial_night"].count,
            1
        );
        assert_eq!(only_stored["no_engine_row_for_blueprint_day"].count, 1);
        assert_eq!(only_stored["language_partial_night"].count, 1);
        assert_eq!(only_ours["language_partial_night"].count, 1);
        // A partial night is not rewritten, so it is not a `day_not_rewritten` row
        // either: the two reasons name different things about the same book.
        assert_eq!(only_stored.get("day_not_rewritten").map(|b| b.count), None);
    }

    #[test]
    fn a_row_that_differs_in_two_fields_names_both() {
        let ours = [row(1, 10, "NM", "en", false, false, false)];
        let stored = [row(1, 10, "MP", "en", true, false, false)];
        let rewritten: BTreeSet<Day> = [10].into_iter().collect();
        let no_partial: BTreeSet<Day> = BTreeSet::new();
        let (only_stored, only_ours) = key_diff(&stored, &ours, &rewritten, &no_partial, 10);
        assert_eq!(only_stored["condition+reverse"].count, 1);
        assert_eq!(only_ours["condition+reverse"].count, 1);
    }

    #[test]
    fn the_diff_keeps_only_the_examples_it_was_asked_for() {
        let ours: Vec<SoldRow> = (1..=12)
            .map(|bp| row(bp, 10, "NM", "en", false, false, false))
            .collect();
        let stored: Vec<SoldRow> = (1..=12)
            .map(|bp| row(bp, 10, "NM", "JP", false, false, false))
            .collect();
        let rewritten: BTreeSet<Day> = [10].into_iter().collect();
        let no_partial: BTreeSet<Day> = BTreeSet::new();
        let (only_stored, _) = key_diff(&stored, &ours, &rewritten, &no_partial, 3);
        assert_eq!(only_stored["language"].count, 12);
        assert_eq!(only_stored["language"].examples.len(), 3);
    }

    /// Pokémon's row rule is `cardtrader_listing_is_reverse` and nothing else; every other
    /// game keeps the facet-folded mapping its stored rows were written with.
    #[test]
    fn only_a_reverse_holo_is_reverse_on_pokemon() {
        for (facet, pokemon, wanted) in [
            ("", false, false),
            ("", true, false),
            ("reverse", true, true),
            ("reverse", false, true),
            // The production defect: these folded into the reverse row.
            ("foil", true, false),
            ("rainbow foil", true, false),
            ("cold foil", true, false),
            ("gold cold foil", true, false),
            // Unchanged for the other games.
            ("foil", false, true),
            ("rainbow foil", false, true),
            ("cold foil", false, true),
        ] {
            assert_eq!(
                row_reverse(pokemon, facet),
                wanted,
                "row_reverse({pokemon}, {facet:?})"
            );
        }
    }

    /// The `--compare` count of rows whose only difference from the stored row is `reverse`:
    /// one pair per row, and nothing that differs in another field.
    #[test]
    fn reverse_only_pairs_counts_the_rows_the_rule_moves() {
        let stored = [row(1, 10, "NM", "EN", true, false, false)];
        let ours = [row(1, 10, "NM", "EN", false, false, false)];
        let (pairs, examples) = reverse_only_pairs(&stored, &ours, 10);
        assert_eq!(pairs, 1);
        assert_eq!(examples.len(), 1);
        assert!(
            examples[0].contains("rev=true") && examples[0].contains("rev=false"),
            "{examples:?}"
        );
        // Another field apart is not this rule, and neither is a row with no partner.
        let apart = [row(1, 10, "MP", "EN", false, false, false)];
        assert_eq!(reverse_only_pairs(&stored, &apart, 10).0, 0);
        assert_eq!(reverse_only_pairs(&stored, &[], 10).0, 0);
        // One stored row pairs with one engine row: an extra on either side is not a pair.
        let stored_two = [
            row(2, 10, "NM", "EN", true, false, false),
            row(2, 10, "NM", "EN", true, false, true),
        ];
        let ours_two = [
            row(2, 10, "NM", "EN", false, false, false),
            row(2, 10, "NM", "EN", false, false, true),
        ];
        assert_eq!(reverse_only_pairs(&stored_two, &ours_two, 10).0, 2);
        assert_eq!(reverse_only_pairs(&stored_two, &ours_two[..1], 10).0, 1);
        // The example limit holds, as everywhere else in the diff.
        assert_eq!(reverse_only_pairs(&stored_two, &ours_two, 1).1.len(), 1);
    }
}
