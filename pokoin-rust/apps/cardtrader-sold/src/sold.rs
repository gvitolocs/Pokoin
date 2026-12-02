//! `refresh_cardtrader_sold_daily`: observations → one row per blueprint, day
//! and slice (condition × language × reverse/foil × 1st edition × graded). An
//! inferred sale is priced at the cheapest listing of its facet still on sale the
//! day it disappeared — see [`price_against_reference`].

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use crate::fx::{FxMap, FxSet};

use crate::engine::{Day, Engine, Episode, Reason, Status, MIN_AGE_DAYS};
use crate::listing::{sold_condition, Listing, Strings, EMPTY};

#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SoldKey {
    pub blueprint: i64,
    pub day: Day,
    pub condition: String,
    pub language: String,
    /// Pokémon reverse holo; the game's foil elsewhere.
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
    /// The stored lowest ask this day was capped by, when the run had no live copies
    /// for it (`--lowest-ask` of a deep replay). `None` when the replay's own book
    /// capped it or nothing measured the facet.
    pub ask_fallback: Option<f64>,
    pub graded_comments: Vec<String>,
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

/// Which listings of a facet form its reference set — the cheapest live copy an
/// inferred sale is capped to and the facet's ask median. `false` is every listing
/// of the facet; `true` is only the Zero (hub-eligible) ones, the sellers CardTrader
/// can move stock through, which is what `cardtrader_facet_prices` prices a set from.
pub const REFERENCE_ZERO_ONLY: bool = false;

/// The group a live ask is measured over: `pro_floor_all_sql`'s `group by`, plus
/// the `graded` column this roll already splits rows on, so a slab is never
/// priced against a raw ask.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
struct FacetKey {
    blueprint: i64,
    condition: u32,
    language: u32,
    foil: u32,
    first_edition: bool,
    graded: bool,
}

impl FacetKey {
    fn of(listing: &Listing) -> Self {
        Self {
            blueprint: listing.blueprint,
            condition: listing.condition_key,
            language: listing.language_key,
            foil: listing.foil,
            first_edition: listing.first_edition,
            graded: listing.graded,
        }
    }
}

/// One stored lowest ask of a sold-graph facet: a row of `cardtrader_facet_prices`,
/// whose `card_id / 2` is the blueprint and whose `refreshed_at` is the night the price
/// cache measured it. Graded slabs are not in that table, so no sale of one is capped
/// this way.
pub struct LowestAskRow {
    pub blueprint: i64,
    pub day: Day,
    pub condition: String,
    pub language: String,
    pub reverse: bool,
    pub first_edition: bool,
    pub pkn: f64,
}

/// The sold-graph facet a stored ask belongs to, day included: the columns
/// `cardtrader_sold_daily` is keyed on, which is how a replayed sale finds its cap.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct AskKey {
    blueprint: i64,
    day: Day,
    condition: Box<str>,
    language: Box<str>,
    reverse: bool,
    first_edition: bool,
}

/// Each facet's stored lowest ask by day, for the nights a replay has no listing book
/// for: such a day is capped by its stored ask the way a night the book covers is
/// capped by its cheapest live copy. The table holds one row per facet, so a day the
/// price cache did not measure has no stored ask and keeps the merged guard.
#[derive(Default)]
pub struct LowestAsks {
    asks: FxMap<AskKey, f64>,
}

impl LowestAsks {
    pub fn new(rows: impl IntoIterator<Item = LowestAskRow>) -> Self {
        Self {
            asks: rows
                .into_iter()
                .filter(|row| row.pkn > 0.0)
                .map(|row| {
                    let key = AskKey {
                        blueprint: row.blueprint,
                        day: row.day,
                        condition: row.condition.into_boxed_str(),
                        language: row.language.into_boxed_str(),
                        reverse: row.reverse,
                        first_edition: row.first_edition,
                    };
                    (key, row.pkn)
                })
                .collect(),
        }
    }

    /// The stored ask of a sale's facet and day, if the price cache measured that one.
    fn lowest_on(&self, key: &SoldKey) -> Option<f64> {
        if key.graded {
            return None;
        }
        self.asks
            .get(&AskKey {
                blueprint: key.blueprint,
                day: key.day,
                condition: key.condition.clone().into_boxed_str(),
                language: key.language.clone().into_boxed_str(),
                reverse: key.reverse,
                first_edition: key.first_edition,
            })
            .copied()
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

/// One live copy of a facet, with the days its book covered. A copy seen by the dump
/// imported on D was on sale on D-1, so it is on sale on `day` exactly when
/// `first_seen <= day + 1 <= last_seen`. A listing pulled on `day` has
/// `last_seen == day`, so pulls never cap each other.
struct LiveCopy {
    first_seen: Day,
    last_seen: Day,
    listing: u64,
    price: f64,
}

/// A facet's live listings over the whole replay: the cheapest copy on sale the day
/// an inferred sale vanished caps it, and the median of the copies a dump saw within
/// [`OUTLIER_ASK_DAYS`] of `to` is the guard's ask reference. Both read the same set.
pub struct Reference {
    copies: Vec<LiveCopy>,
}

impl Reference {
    /// The cheapest copy on sale on `day`, `except` being the listing under judgment:
    /// a pulled copy is not its own reference.
    pub fn cheapest_on(&self, day: Day, except: u64) -> Option<f64> {
        self.copies
            .iter()
            .filter(|copy| {
                copy.first_seen <= day + 1 && day < copy.last_seen && copy.listing != except
            })
            .map(|copy| copy.price)
            .min_by(f64::total_cmp)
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

/// Each facet's reference set, read the way `pro_floor_all_sql` reads the book: copies
/// left, not a seller on vacation, priced above zero, and (since it is a book of live
/// listings) seen by a dump. The in-memory listing carries no seller type and no signed
/// or altered flag, so those three SQL filters are not applied here.
fn reference_sets(engine: &Engine) -> FxMap<FacetKey, Reference> {
    let mut sets: FxMap<FacetKey, Vec<LiveCopy>> = FxMap::default();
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
            sets.entry(FacetKey::of(listing))
                .or_default()
                .push(LiveCopy {
                    first_seen: snap.first_seen,
                    last_seen: snap.last_seen,
                    listing: listing.id,
                    price,
                });
        }
    }
    sets.into_iter()
        .map(|(facet, copies)| (facet, Reference { copies }))
        .collect()
}

/// The owner's rule (2026-12-02), which replaces the guard wherever the facet has a
/// live listing: an inferred sale is recorded at `min(its own price, the cheapest copy
/// of the same facet that was still on sale the day it disappeared)`, and it counts.
/// A pulled listing above the cheapest copy can never set a price above that copy; a
/// pulled listing that WAS the cheapest keeps its own price. With no other live copy
/// nothing measures the facet, so the merged behaviour stands: the 10x guard against
/// the facet's references and the pending observation a repeated level recovers.
///
/// `cheapest` is [`Reference::cheapest_on`] (or the stored ask of a day whose book is
/// gone) and `ask_median` [`Reference::ask_median`], both `None` for a facet the replay
/// has no live copy of. A quantity drop is not priced this way: the book still holds
/// that stack, so its own ask is not a copy of it.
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
    listing: u64,
    price: f64,
    quantity: i64,
    seller: u32,
    /// A vanished stack, priced against the facet's live copies. A quantity drop is
    /// a sale the book still holds a part of, so its own ask is not a copy of itself.
    inferred: bool,
    /// The stored ask of this sale's facet and day, when the price cache measured one
    /// and this replay has no book for that night.
    ask: Option<f64>,
    comment: Option<Box<str>>,
}

/// The episode as the roll sees it: `None` for anything that never counted, both
/// before the guard decided and after it skipped.
fn sale_of(
    strings: &Strings,
    episode: &Episode,
    sale_days: &FxMap<u64, BTreeSet<Day>>,
    live: &FxSet<u64>,
    fallback: Option<&LowestAsks>,
) -> Option<Sale> {
    if !episode.observed
        || episode.status != Status::Provisional
        || !episode.reason.is_sale()
        || episode.first_seen > episode.removed_day - MIN_AGE_DAYS
    {
        return None;
    }
    let price = episode.listing.price_pkn.filter(|price| *price > 0.0)?;
    if episode.reason == Reason::InferredSale {
        let once = sale_days
            .get(&episode.listing.id)
            .is_some_and(|days| days.len() == 1);
        if !once || live.contains(&episode.listing.id) {
            return None;
        }
    }
    let facet = FacetKey::of(&episode.listing);
    let key = sold_key(strings, &episode.listing, episode.removed_day)?;
    // A night whose book the replay does not have is capped by the ask the price
    // cache stored for its facet.
    let ask = fallback.and_then(|asks| asks.lowest_on(&key));
    Some(Sale {
        facet,
        key,
        listing: episode.listing.id,
        price,
        quantity: i64::from(episode.listing.quantity),
        seller: episode.listing.seller,
        inferred: episode.reason == Reason::InferredSale,
        ask,
        comment: episode.listing.comment.clone(),
    })
}

/// The row's sold facet: the collapsed condition and the sold language, exactly
/// as the graph's slices read them.
fn sold_key(strings: &Strings, listing: &Listing, day: Day) -> Option<SoldKey> {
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
        reverse: listing.foil != EMPTY,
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

/// The same roll, reporting per removed day how many sale rows the outlier guard
/// skipped. A skipped sale is pending, not lost: a level its facet keeps returning
/// to counts, and the days that waited for it stay out of the series.
pub fn sold_rows_guarded(
    engine: &Engine,
    strings: &Strings,
    from: Day,
    to: Day,
) -> (Vec<SoldRow>, BTreeMap<Day, usize>) {
    sold_rows_capped(engine, strings, from, to, None)
}

/// What one facet's row accumulates: its priced sales, the units they moved, the
/// graded comments it collected and the stored ask that capped a night the replay
/// has no book for.
type Group = (Vec<f64>, i64, BTreeSet<String>, Option<f64>);

/// The roll of a replay that reaches nights whose listing books are gone: `asks` caps
/// such a night by the ask the price cache stored for its facet, the way the book caps
/// a night it covers by its cheapest live copy.
pub fn sold_rows_capped(
    engine: &Engine,
    strings: &Strings,
    from: Day,
    to: Day,
    asks: Option<&LowestAsks>,
) -> (Vec<SoldRow>, BTreeMap<Day, usize>) {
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
    // against the sales the nights before it already counted.
    let mut sales: Vec<Sale> = engine
        .episodes
        .iter()
        .filter_map(|episode| sale_of(strings, episode, &sale_days, &live, asks))
        .collect();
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
        // The replay's own cheapest copy caps the sale; a night whose book is gone takes
        // the ask the price cache stored, which caps but is no median to guard against.
        let cheapest = book
            .and_then(|set| set.cheapest_on(sale.key.day, sale.listing))
            .or(sale.ask);
        let price = match price_against_reference(
            sale.inferred,
            sale.price,
            cheapest,
            book.and_then(|set| set.ask_median(sale.key.day)),
            median_before(&counted, sale.key.day),
            sale.key.day,
            &pending,
            sale.seller,
        ) {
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
        counted.push_back((sale.key.day, price));
        if !in_window {
            continue;
        }
        let entry = groups
            .entry(sale.key.clone())
            .or_insert_with(|| (Vec::new(), 0, BTreeSet::new(), sale.ask));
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
        .map(|(key, (mut prices, quantity, comments, ask))| {
            prices.sort_by(f64::total_cmp);
            let count = prices.len() as i64;
            SoldRow {
                graded_comments: if key.graded {
                    comments.into_iter().collect()
                } else {
                    Vec::new()
                },
                ask_fallback: ask,
                key,
                median_pkn: percentile_cont(&prices, 0.5),
                min_pkn: prices[0],
                max_pkn: prices[prices.len() - 1],
                sold_qty: quantity,
                listings: count,
                sample_count: count,
            }
        })
        .collect();
    (rows, skipped)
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

    fn key(blueprint: i64, day: Day, condition: &str, reverse: bool, graded: bool) -> SoldKey {
        SoldKey {
            blueprint,
            day,
            condition: condition.to_string(),
            language: "EN".to_string(),
            reverse,
            first_edition: false,
            graded,
        }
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
    fn a_copy_caps_only_the_nights_its_book_covered() {
        let set = Reference {
            copies: vec![
                // Live for the whole replay.
                LiveCopy {
                    first_seen: 11,
                    last_seen: 30,
                    listing: 700,
                    price: 100.0,
                },
                // Last seen in the dump of day 15: on sale through day 14.
                LiveCopy {
                    first_seen: 11,
                    last_seen: 15,
                    listing: 701,
                    price: 1.0,
                },
                // Arrived with the dump of day 20: on sale from day 19.
                LiveCopy {
                    first_seen: 20,
                    last_seen: 30,
                    listing: 702,
                    price: 50.0,
                },
            ],
        };
        assert_eq!(set.cheapest_on(14, 10), Some(1.0));
        assert_eq!(set.cheapest_on(15, 10), Some(100.0));
        assert_eq!(set.cheapest_on(19, 10), Some(50.0));
        // `except` is the listing under judgment: a copy is never its own reference.
        assert_eq!(set.cheapest_on(15, 700), None);
        // The guard's median keeps the copies a dump saw within OUTLIER_ASK_DAYS.
        assert_eq!(set.ask_median(15), Some(50.0));
        assert_eq!(set.ask_median(20), Some(75.0));
    }

    #[test]
    fn a_stored_ask_caps_only_its_own_facet_and_day() {
        let row =
            |blueprint: i64, day: Day, condition: &str, reverse: bool, pkn: f64| LowestAskRow {
                blueprint,
                day,
                condition: condition.to_string(),
                language: "EN".to_string(),
                reverse,
                first_edition: false,
                pkn,
            };
        let asks = LowestAsks::new([
            row(7, 100, "NM", false, 120.0),
            row(7, 100, "NM", true, 900.0),
            // A facet that sold out has no ask: it measures nothing.
            row(8, 100, "NM", false, 0.0),
        ]);
        assert_eq!(
            asks.lowest_on(&key(7, 100, "NM", false, false)),
            Some(120.0)
        );
        assert_eq!(asks.lowest_on(&key(7, 100, "NM", true, false)), Some(900.0));
        // Another day, another blueprint, a sold-out facet or a slab: a stored ask
        // speaks for exactly the row it was measured for.
        assert_eq!(asks.lowest_on(&key(7, 101, "NM", false, false)), None);
        assert_eq!(asks.lowest_on(&key(7, 100, "SP", false, false)), None);
        assert_eq!(asks.lowest_on(&key(7, 100, "NM", false, true)), None);
        assert_eq!(asks.lowest_on(&key(8, 100, "NM", false, false)), None);
    }
}
