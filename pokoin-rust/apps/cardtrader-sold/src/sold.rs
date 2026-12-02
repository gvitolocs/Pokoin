//! `refresh_cardtrader_sold_daily`: observations → one row per blueprint, day
//! and slice (condition × language × reverse/foil × 1st edition × graded).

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

/// Each facet's live asks, read the way `pro_floor_all_sql` reads the book: copies
/// left, seen by a recent dump, priced above zero, and not a seller on vacation.
/// The in-memory listing carries no seller type and no signed or altered flag, so
/// those three SQL filters are not applied here.
fn ask_medians(engine: &Engine, as_of: Day) -> FxMap<FacetKey, f64> {
    let mut asks: FxMap<FacetKey, Vec<f64>> = FxMap::default();
    for book in engine.books.values() {
        for snap in book.values() {
            let listing = &snap.listing;
            if listing.quantity <= 0
                || listing.on_vacation
                || engine.seller_on_vacation(listing.seller)
                || snap.last_seen < as_of - OUTLIER_ASK_DAYS
            {
                continue;
            }
            let Some(price) = listing.price_pkn.filter(|price| *price > 0.0) else {
                continue;
            };
            asks.entry(FacetKey::of(listing)).or_default().push(price);
        }
    }
    asks.into_iter()
        .filter_map(|(facet, prices)| ask_median(&prices).map(|ask| (facet, ask)))
        .collect()
}

/// A sale the guard rejected, kept for the rest of the run as its facet's own
/// pending observation. Nothing is stored: the next night's replay starts from the
/// book again, and a level that is real shows up in the book every time.
#[derive(Clone, Copy, Debug)]
struct Pending {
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
    comment: Option<Box<str>>,
}

/// The episode as the roll sees it: `None` for anything that never counted, both
/// before the guard decided and after it skipped.
fn sale_of(
    strings: &Strings,
    episode: &Episode,
    sale_days: &FxMap<u64, BTreeSet<Day>>,
    live: &FxSet<u64>,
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
    let key = sold_key(strings, &episode.listing, episode.removed_day)?;
    Some(Sale {
        facet: FacetKey::of(&episode.listing),
        key,
        price,
        quantity: i64::from(episode.listing.quantity),
        seller: episode.listing.seller,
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
/// last night's full rebuild).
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
    let asks = ask_medians(engine, to);
    // Every sale of the replay, by facet and then by day, so each day is measured
    // against the sales the nights before it already counted.
    let mut sales: Vec<Sale> = engine
        .episodes
        .iter()
        .filter_map(|episode| sale_of(strings, episode, &sale_days, &live))
        .collect();
    sales.sort_unstable_by_key(|sale| (sale.facet, sale.key.day));

    let mut groups: BTreeMap<SoldKey, (Vec<f64>, i64, BTreeSet<String>)> = BTreeMap::new();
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
        let ask = asks.get(&sale.facet).copied();
        if !counts_as_sale(sale.price, ask, median_before(&counted, sale.key.day))
            && !level_recovers(sale.key.day, sale.price, sale.seller, &pending)
        {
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
        counted.push_back((sale.key.day, sale.price));
        if !in_window {
            continue;
        }
        let entry = groups.entry(sale.key.clone()).or_default();
        entry.0.push(sale.price);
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
}
