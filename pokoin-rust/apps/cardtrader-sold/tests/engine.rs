//! The Pokémon sold rules, night by night, on tiny books.

use std::collections::HashMap;

use cardtrader_sold::engine::{Engine, Night, Reason, Status};
use cardtrader_sold::listing::{Listing, Shaper};
use cardtrader_sold::sold::sold_rows;
use serde_json::json;

const D0: i32 = 740_000;
const EXPANSION: i64 = 10;

struct Book {
    shaper: Shaper,
    engine: Engine,
}

fn product(id: u64, blueprint: i64, seller: u64, qty: i64, cents: i64) -> serde_json::Value {
    json!({"id": id, "blueprint_id": blueprint, "quantity": qty, "price_cents": cents,
        "properties_hash": {"condition": "Near Mint", "mtg_language": "en"},
        "user": {"id": seller, "username": format!("seller{seller}")}})
}

impl Book {
    fn new() -> Self {
        Self {
            shaper: Shaper::new(0.005, HashMap::new()),
            engine: Engine::default(),
        }
    }

    fn rows(&mut self, products: &[serde_json::Value]) -> Vec<Listing> {
        products
            .iter()
            .filter_map(|p| self.shaper.listing(p, None))
            .collect()
    }

    /// One night with one expansion book.
    fn night(&mut self, day: i32, products: &[serde_json::Value]) {
        let rows = self.rows(products);
        let night = Night::new(D0 + day);
        self.engine.expansion(night, EXPANSION, rows);
        self.engine.finalize(night);
    }

    fn episodes(&self, listing: u64) -> Vec<(i32, Reason, Status, i32, bool)> {
        self.engine
            .episodes
            .iter()
            .filter(|e| e.listing.id == listing)
            .map(|e| {
                (
                    e.removed_day - D0,
                    e.reason,
                    e.status,
                    e.listing.quantity,
                    e.observed,
                )
            })
            .collect()
    }
}

/// Keeps blueprint 1 non-empty so a vanish is not an "empty book" freeze.
fn keeper() -> serde_json::Value {
    product(900, 1, 99, 1, 500)
}

#[test]
fn a_vanished_stack_counts_after_three_complete_absences() {
    let mut b = Book::new();
    for day in 0..4 {
        b.night(day, &[product(1, 1, 7, 2, 1000), keeper()]);
    }
    b.night(4, &[keeper()]);
    assert_eq!(
        b.episodes(1),
        vec![(4, Reason::InferredSale, Status::Pending, 2, false)]
    );
    b.night(5, &[keeper()]);
    assert_eq!(b.episodes(1)[0].2, Status::Pending);
    b.night(6, &[keeper()]);
    assert_eq!(
        b.episodes(1),
        vec![(4, Reason::InferredSale, Status::Provisional, 2, true)]
    );
    let rows = sold_rows(&b.engine, &b.shaper.strings, D0, D0 + 6);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].key.day, D0 + 4);
    assert_eq!(rows[0].key.condition, "NM");
    assert_eq!(rows[0].key.language, "EN");
    assert_eq!(rows[0].sold_qty, 2);
    assert_eq!(rows[0].median_pkn, 2000.0);
}

#[test]
fn a_new_listing_id_for_the_same_stack_is_rotation_not_a_sale() {
    let mut b = Book::new();
    for day in 0..4 {
        b.night(day, &[product(1, 1, 7, 2, 1000), keeper()]);
    }
    b.night(4, &[product(2, 1, 7, 2, 900), keeper()]);
    assert_eq!(b.episodes(1)[0].1, Reason::ListingIdRotated);
    for day in 5..8 {
        b.night(day, &[product(2, 1, 7, 2, 900), keeper()]);
    }
    assert!(sold_rows(&b.engine, &b.shaper.strings, D0, D0 + 8).is_empty());
}

#[test]
fn a_partly_sold_stack_counts_only_the_missing_copies() {
    let mut b = Book::new();
    for day in 0..4 {
        b.night(day, &[product(1, 1, 7, 5, 1000), keeper()]);
    }
    // Same seller stack under a new id with 2 of the 5 copies.
    b.night(4, &[product(2, 1, 7, 2, 1000), keeper()]);
    assert_eq!(b.episodes(1)[0].1, Reason::InferredSale);
    // The stack delta attributes 5 - 2 = 3 copies, then 088 continuity credits
    // the 2 successor copies once more: the live writer keeps a residual of 1.
    assert_eq!(b.episodes(1)[0].3, 1);
}

#[test]
fn quantity_drips_count_and_are_retracted_when_the_listing_is_still_there() {
    let mut b = Book::new();
    for day in 0..4 {
        b.night(day, &[product(1, 1, 7, 5, 1000), keeper()]);
    }
    b.night(4, &[product(1, 1, 7, 3, 1000), keeper()]);
    assert_eq!(
        b.episodes(1),
        vec![(4, Reason::QuantityDecreased, Status::Provisional, 2, true)]
    );
    // The live writer's correction step retracts open episodes whose listing
    // id is back in the book, drips included (production parity).
    b.night(5, &[product(1, 1, 7, 3, 1000), keeper()]);
    assert_eq!(b.episodes(1)[0].2, Status::Retracted);
    // A drip followed by the listing vanishing keeps the drip.
    let mut b = Book::new();
    for day in 0..4 {
        b.night(day, &[product(1, 1, 7, 5, 1000), keeper()]);
    }
    b.night(4, &[product(1, 1, 7, 3, 1000), keeper()]);
    b.night(5, &[keeper()]);
    assert_eq!(
        b.episodes(1)[0],
        (4, Reason::QuantityDecreased, Status::Provisional, 2, true)
    );
}

#[test]
fn listings_under_three_days_old_never_sell() {
    let mut b = Book::new();
    b.night(0, &[keeper()]);
    b.night(1, &[product(1, 1, 7, 1, 1000), keeper()]);
    for day in 2..6 {
        b.night(day, &[keeper()]);
    }
    assert_eq!(b.episodes(1)[0].1, Reason::YoungListingRemoved);
    assert!(sold_rows(&b.engine, &b.shaper.strings, D0, D0 + 6).is_empty());
}

#[test]
fn an_emptied_blueprint_is_frozen_not_sold() {
    let mut b = Book::new();
    for day in 0..4 {
        b.night(day, &[product(1, 2, 7, 1, 1000), keeper()]);
    }
    for day in 4..8 {
        b.night(day, &[keeper()]);
    }
    // 093: an empty book with live listings is frozen. The vanish is recorded
    // with no complete absence and can never be confirmed while it stays empty.
    assert_eq!(
        b.episodes(1),
        vec![(4, Reason::InferredSale, Status::Pending, 1, false)]
    );
    assert!(b.engine.books[&2].contains_key(&1));
    assert!(sold_rows(&b.engine, &b.shaper.strings, D0, D0 + 8).is_empty());
}

#[test]
fn a_seller_on_vacation_sells_nothing() {
    let mut b = Book::new();
    for day in 0..4 {
        b.night(
            day,
            &[
                product(1, 1, 7, 1, 1000),
                product(3, 1, 7, 1, 1000),
                keeper(),
            ],
        );
    }
    let mut away = product(3, 1, 7, 1, 1000);
    away["on_vacation"] = json!(true);
    b.night(4, &[away, keeper()]);
    assert!(b.episodes(1).is_empty());
}

#[test]
fn a_missing_book_turns_the_next_vanishes_into_a_cutover() {
    let mut b = Book::new();
    for day in 0..4 {
        b.night(day, &[product(1, 1, 7, 1, 1000), keeper()]);
    }
    // Nights 4 and 5 have no book for this expansion.
    for day in 6..10 {
        b.night(day, &[keeper()]);
    }
    assert_eq!(b.episodes(1)[0].1, Reason::CompleteBookCutover);
    assert!(sold_rows(&b.engine, &b.shaper.strings, D0, D0 + 10).is_empty());
}

#[test]
fn a_whole_shop_gone_in_one_day_is_vacation() {
    let mut b = Book::new();
    let shop: Vec<_> = (0..6)
        .map(|i| product(100 + i, 1 + (i as i64 % 3), 7, 1, 1000))
        .collect();
    let keepers: Vec<_> = (1..4)
        .map(|bp| product(900 + bp as u64, bp, 99, 1, 500))
        .collect();
    for day in 0..4 {
        let mut all = shop.clone();
        all.extend(keepers.clone());
        b.night(day, &all);
    }
    b.night(4, &keepers);
    let reasons: Vec<_> = (100..106)
        .flat_map(|id| b.episodes(id))
        .map(|e| e.1)
        .collect();
    assert_eq!(reasons, vec![Reason::SellerOnVacation; 6]);
    assert_eq!(b.engine.vacation.values().filter(|v| **v).count(), 1);
}

#[test]
fn foil_stacks_are_separate_and_plot_as_reverse() {
    let mut b = Book::new();
    let mut foil = product(1, 1, 7, 1, 3000);
    foil["properties_hash"]["mtg_foil"] = json!(true);
    let plain = product(2, 1, 7, 1, 1000);
    for day in 0..4 {
        b.night(day, &[foil.clone(), plain.clone(), keeper()]);
    }
    // The foil copy sells; the same seller's non-foil stack stays.
    for day in 4..7 {
        b.night(day, &[plain.clone(), keeper()]);
    }
    let rows = sold_rows(&b.engine, &b.shaper.strings, D0, D0 + 7);
    assert_eq!(rows.len(), 1);
    assert!(rows[0].key.reverse);
    assert_eq!(rows[0].median_pkn, 6000.0);
}

/// A listing with the reverse facet of blueprint 3, priced in cents.
fn reverse(id: u64, seller: u64, cents: i64) -> serde_json::Value {
    let mut p = product(id, 3, seller, 1, cents);
    p["properties_hash"]["mtg_foil"] = json!(true);
    p
}

#[test]
fn a_removed_listing_far_above_the_facet_live_ask_is_not_a_sale() {
    // Victini, Temporal Forces 030/162 IT: one seller pulls six listings of one
    // stack on one night, five priced 0.11-0.24 EUR and one 3.10 EUR, while the
    // printing's live asks are 0.11, 0.19, 0.20, 0.20 and 0.24 EUR. Their median is
    // 0.20 EUR (40 PKN) and the 3.10 EUR removal is 620 PKN, so 15.5x the ask: not
    // a copy changing hands, and it never enters the median.
    let mut b = Book::new();
    let mut six: Vec<serde_json::Value> = [11, 11, 20, 22, 24, 310]
        .iter()
        .enumerate()
        .map(|(row, cents)| product(10 + row as u64, 1, 7, 1, *cents))
        .collect();
    // The same seller's reverse copy at the same 3.10 EUR: that facet has no live
    // ask and no sale before it, so nothing measures it and the row stays.
    let mut mirror = product(17, 1, 7, 1, 310);
    mirror["properties_hash"]["mtg_foil"] = json!(true);
    six.push(mirror);
    // Five sellers asking on the printing, live for the whole replay.
    let asks: Vec<serde_json::Value> = [11, 19, 20, 20, 24]
        .iter()
        .enumerate()
        .map(|(row, cents)| product(700 + row as u64, 1, 8 + row as u64, 1, *cents))
        .collect();
    // Two Played copies that never leave: another facet of the same printing, so
    // the book is not read as a halved dump when the six vanish.
    let mut played = product(80, 1, 24, 1, 50);
    played["properties_hash"]["condition"] = json!("Played");
    let mut played2 = product(81, 1, 25, 1, 60);
    played2["properties_hash"]["condition"] = json!("Played");
    // A 2 EUR removal against a 1 EUR live ask is 2x: a market day like any other.
    let mid = product(40, 4, 21, 1, 100);
    let mid_ask = product(41, 4, 22, 1, 50);
    for day in 0..4 {
        let mut all = six.clone();
        all.extend(asks.clone());
        all.extend([played.clone(), played2.clone()]);
        all.extend([mid.clone(), mid_ask.clone(), keeper()]);
        b.night(day, &all);
    }
    for day in 4..7 {
        let mut all = asks.clone();
        all.extend([played.clone(), played2.clone()]);
        all.extend([mid_ask.clone(), keeper()]);
        b.night(day, &all);
    }
    let rows = sold_rows(&b.engine, &b.shaper.strings, D0, D0 + 7);
    let facets: Vec<(i64, bool, i64, f64, f64, f64)> = rows
        .iter()
        .map(|row| {
            (
                row.key.blueprint,
                row.key.reverse,
                row.sample_count,
                row.min_pkn,
                row.median_pkn,
                row.max_pkn,
            )
        })
        .collect();
    assert_eq!(
        facets,
        vec![
            (1, false, 5, 22.0, 40.0, 48.0),
            (1, true, 1, 620.0, 620.0, 620.0),
            (4, false, 1, 200.0, 200.0, 200.0),
        ]
    );
    assert_eq!(rows[0].listings, 5);
    assert_eq!(rows[0].sold_qty, 5);
}

#[test]
fn a_facets_single_live_ask_is_no_reference_at_all() {
    // One seller asking 0.01 EUR (2 PKN) on a printing that genuinely sells at
    // 0.25 EUR (50 PKN). Measuring the facet against that lone ask calls every real
    // sale 25x the market; one ask is a price, not a median, so nothing measures
    // this facet and the sale counts.
    let mut b = Book::new();
    let sold = product(10, 1, 7, 1, 25);
    let ask = product(700, 1, 8, 1, 1);
    for day in 0..4 {
        b.night(day, &[sold.clone(), ask.clone(), keeper()]);
    }
    for day in 4..7 {
        b.night(day, &[ask.clone(), keeper()]);
    }
    let rows = sold_rows(&b.engine, &b.shaper.strings, D0, D0 + 7);
    assert_eq!(rows.len(), 1);
    assert_eq!(
        (rows[0].sample_count, rows[0].min_pkn, rows[0].median_pkn),
        (1, 50.0, 50.0)
    );
}

#[test]
fn a_cheap_ask_among_real_asks_does_not_suppress_the_facet() {
    // The printing is asked at 0.01, 1.50, 1.60 and 1.70 EUR: the median is 310 PKN
    // and a 0.01 EUR copy is no evidence about what 1.50 EUR copies sell for. The
    // troll ask stays in the book; the three removals enter the day.
    let mut b = Book::new();
    let sold: Vec<serde_json::Value> = [10, 11, 12]
        .iter()
        .map(|id| product(*id, 1, 7, 1, 150))
        .collect();
    let asks: Vec<serde_json::Value> = [1, 150, 160, 170]
        .iter()
        .enumerate()
        .map(|(row, cents)| product(700 + row as u64, 1, 8 + row as u64, 1, *cents))
        .collect();
    for day in 0..4 {
        let mut all = sold.clone();
        all.extend(asks.clone());
        all.push(keeper());
        b.night(day, &all);
    }
    for day in 4..7 {
        let mut all = asks.clone();
        all.push(keeper());
        b.night(day, &all);
    }
    let rows = sold_rows(&b.engine, &b.shaper.strings, D0, D0 + 7);
    assert_eq!(rows.len(), 1);
    assert_eq!(
        (
            rows[0].sample_count,
            rows[0].min_pkn,
            rows[0].median_pkn,
            rows[0].max_pkn
        ),
        (3, 300.0, 300.0, 300.0)
    );
}

#[test]
fn a_facet_with_no_live_ask_falls_back_to_its_own_median() {
    // Nothing is live in these facets, so the reference is the facet's trailing
    // median of counted sales — and one sample is not a median.
    let mut b = Book::new();
    // A near-mint copy that never leaves keeps blueprints 3 and 6 populated.
    let plain = product(30, 3, 5, 1, 50);
    let plain6 = product(60, 6, 51, 1, 50);
    let mut played = product(61, 6, 52, 1, 10);
    played["properties_hash"]["condition"] = json!("Played");
    let mut dear_played = product(62, 6, 53, 1, 600);
    dear_played["properties_hash"]["condition"] = json!("Played");
    let cheap = reverse(31, 11, 10);
    let second = reverse(32, 12, 11);
    let outlier = reverse(33, 13, 900);
    for day in 0..4 {
        b.night(
            day,
            &[plain.clone(), cheap.clone(), played.clone(), plain6.clone()],
        );
    }
    for day in 4..8 {
        b.night(
            day,
            &[
                plain.clone(),
                second.clone(),
                dear_played.clone(),
                plain6.clone(),
                keeper(),
            ],
        );
    }
    for day in 8..12 {
        b.night(
            day,
            &[plain.clone(), outlier.clone(), plain6.clone(), keeper()],
        );
    }
    for day in 12..15 {
        b.night(day, &[plain.clone(), plain6.clone(), keeper()]);
    }
    let rows = sold_rows(&b.engine, &b.shaper.strings, D0, D0 + 15);
    // The reverse facet sells at 20 PKN with no history, then at 22 PKN against
    // that one sample; the 1800 PKN removal is 85x the 20-22 PKN median and goes.
    let facets: Vec<(i64, bool, i32, f64)> = rows
        .iter()
        .map(|row| {
            (
                row.key.blueprint,
                row.key.reverse,
                row.key.day - D0,
                row.median_pkn,
            )
        })
        .collect();
    assert_eq!(
        facets,
        vec![
            (3, true, 4, 20.0),
            (3, true, 8, 22.0),
            (6, false, 4, 20.0),
            (6, false, 8, 1200.0),
        ]
    );
    assert!(rows.iter().all(|row| row.key.day != D0 + 12));
}

#[test]
fn eight_days_of_real_sales_under_a_two_pkn_ask_floor_still_sell() {
    // Two sellers ask 0.01 EUR (2 PKN) on a printing that genuinely sells at 1.50
    // EUR (300 PKN) every day. The ask median is the only reference, so it calls
    // every one of those sales 150x the market and the facet sells nothing at all.
    // A level eight sellers keep leaving is real: its first two days wait as
    // pending observations, and from the third day the facet sells again.
    use cardtrader_sold::sold::sold_rows_guarded;
    let mut b = Book::new();
    let sales: Vec<serde_json::Value> = (0..8)
        .map(|row| product(10 + row, 1, 7 + row, 1, 150))
        .collect();
    let asks: Vec<serde_json::Value> = (0..2)
        .map(|row| product(700 + row, 1, 20 + row, 1, 1))
        .collect();
    for day in 0..15i32 {
        let mut all: Vec<serde_json::Value> = sales
            .iter()
            .enumerate()
            .filter(|(row, _)| day < (*row as i32) + 4)
            .map(|(_, listing)| listing.clone())
            .collect();
        all.extend(asks.iter().cloned());
        all.push(keeper());
        b.night(day, &all);
    }
    let (rows, skipped) = sold_rows_guarded(&b.engine, &b.shaper.strings, D0, D0 + 14);
    let days: Vec<(i32, i64, f64)> = rows
        .iter()
        .map(|row| (row.key.day - D0, row.sample_count, row.median_pkn))
        .collect();
    assert_eq!(
        days,
        vec![
            (6, 1, 300.0),
            (7, 1, 300.0),
            (8, 1, 300.0),
            (9, 1, 300.0),
            (10, 1, 300.0),
            (11, 1, 300.0),
        ],
        "the first two days wait, the third onward counts"
    );
    let skips: Vec<(i32, usize)> = skipped
        .iter()
        .map(|(day, count)| (*day - D0, *count))
        .collect();
    assert_eq!(skips, vec![(4, 1), (5, 1)]);
}

#[test]
fn a_pulled_stack_counts_as_a_level_only_with_a_second_seller() {
    // One seller pulls a 1.50 EUR stack, relists it and pulls it again, on three
    // separate days, against the same two 0.01 EUR asks. That is one shop leaving
    // and coming back, not a market: all three days stay out of the series. When
    // the third removal belongs to another seller, two sellers stand at 1.50 EUR
    // and the level counts.
    use cardtrader_sold::sold::sold_rows_guarded;
    let replay = |third: u64| {
        let mut b = Book::new();
        let asks: Vec<serde_json::Value> = (0..2)
            .map(|row| product(700 + row, 1, 20 + row, 1, 1))
            .collect();
        // Relisted beyond the engine's ten-night continuity window, so each
        // pulling is read as a sale of a stack rather than a rotation.
        let first = product(10, 1, 7, 1, 150);
        let second = product(11, 1, 7, 1, 150);
        let third = product(12, 1, third, 1, 150);
        for day in 0..36i32 {
            let mut all = asks.clone();
            all.push(keeper());
            if day < 4 {
                all.push(first.clone());
            }
            if (14..18).contains(&day) {
                all.push(second.clone());
            }
            if (28..32).contains(&day) {
                all.push(third.clone());
            }
            b.night(day, &all);
        }
        let (rows, skipped) = sold_rows_guarded(&b.engine, &b.shaper.strings, D0, D0 + 35);
        (
            rows.iter()
                .map(|row| (row.key.day - D0, row.median_pkn))
                .collect::<Vec<_>>(),
            skipped
                .iter()
                .map(|(day, count)| (*day - D0, *count))
                .collect::<Vec<_>>(),
        )
    };
    assert_eq!(replay(7).0, Vec::new(), "one seller confirms nothing");
    assert_eq!(replay(7).1, vec![(4, 1), (18, 1), (32, 1)]);
    assert_eq!(replay(6).1, vec![(4, 1), (18, 1)]);
    assert_eq!(replay(6).0, vec![(32, 300.0)], "two sellers make a level");
}

#[test]
fn a_price_that_moves_and_stays_counts_from_the_third_day_at_it() {
    // The printing sells at 100 PKN on two days, then the market moves and three
    // days sell at 1500 PKN. The kept series still measures the jump against its
    // own 100 PKN median, so the first two 1500 PKN days wait; the third repeats a
    // level two sellers already left at, and the facet follows the new price.
    use cardtrader_sold::sold::sold_rows_guarded;
    let mut b = Book::new();
    // One copy that never leaves: a facet's lone ask is no reference at all.
    let anchor = product(500, 5, 60, 1, 50);
    let cheap: Vec<serde_json::Value> = (0..2)
        .map(|row| product(10 + row, 5, 7 + row, 1, 50))
        .collect();
    let dear: Vec<serde_json::Value> = (0..3)
        .map(|row| product(20 + row, 5, 9 + row, 1, 750))
        .collect();
    for day in 0..12i32 {
        let mut all: Vec<serde_json::Value> = vec![anchor.clone()];
        all.extend(
            cheap
                .iter()
                .enumerate()
                .filter(|(row, _)| day < (*row as i32) + 4)
                .map(|(_, listing)| listing.clone()),
        );
        all.extend(
            dear.iter()
                .enumerate()
                .filter(|(row, _)| day < (*row as i32) + 6)
                .map(|(_, listing)| listing.clone()),
        );
        b.night(day, &all);
    }
    let (rows, skipped) = sold_rows_guarded(&b.engine, &b.shaper.strings, D0, D0 + 11);
    let days: Vec<(i32, f64)> = rows
        .iter()
        .map(|row| (row.key.day - D0, row.median_pkn))
        .collect();
    assert_eq!(days, vec![(4, 100.0), (5, 100.0), (8, 1_500.0)]);
    let skips: Vec<(i32, usize)> = skipped
        .iter()
        .map(|(day, count)| (*day - D0, *count))
        .collect();
    assert_eq!(skips, vec![(6, 1), (7, 1)]);
}

#[test]
fn a_pull_at_two_hundred_times_the_book_is_not_a_repeated_level() {
    // Two 100 PKN asks hold the reference, so the cap is 1 000 PKN. Three sellers
    // pull 1 500, 3 000 and then 20 000 PKN stacks on three days: two pulls at two
    // prices are two events, and the third is a hundred times the book. The mean of
    // the first two was the reference until round four, so 20 000 PKN counted.
    use cardtrader_sold::sold::sold_rows_guarded;
    let mut b = Book::new();
    let asks: Vec<serde_json::Value> = (0..2)
        .map(|row| product(700 + row, 3, 20 + row, 1, 50))
        .collect();
    let pulls: Vec<serde_json::Value> = [750i64, 1_500, 10_000]
        .iter()
        .enumerate()
        .map(|(row, cents)| product(30 + row as u64, 3, 7 + row as u64, 1, *cents))
        .collect();
    for day in 0..12i32 {
        let mut all: Vec<serde_json::Value> = asks.clone();
        all.push(keeper());
        all.extend(
            pulls
                .iter()
                .enumerate()
                .filter(|(row, _)| day < (*row as i32) + 4)
                .map(|(_, listing)| listing.clone()),
        );
        b.night(day, &all);
    }
    let (rows, skipped) = sold_rows_guarded(&b.engine, &b.shaper.strings, D0, D0 + 11);
    let days: Vec<(i32, f64)> = rows
        .iter()
        .map(|row| (row.key.day - D0, row.median_pkn))
        .collect();
    assert_eq!(days, Vec::new(), "three pulls are not a level");
    let skips: Vec<(i32, usize)> = skipped
        .iter()
        .map(|(day, count)| (*day - D0, *count))
        .collect();
    assert_eq!(skips, vec![(4, 1), (5, 1), (6, 1)]);
}

#[test]
fn a_level_the_book_keeps_returning_to_counts_and_a_far_one_waits() {
    // One facet returns to about 1 550 PKN on three days, so its third day sells.
    // Another pulls 1 500, 3 000, 3 100: 1 500 PKN is not the 3 100 PKN the facet is
    // at now, so one in-band day confirms nothing and 3 100 waits. Two 100 PKN asks
    // per facet hold the 1 000 PKN cap.
    use cardtrader_sold::sold::sold_rows_guarded;
    let mut b = Book::new();
    let asks: Vec<serde_json::Value> = (0..2)
        .map(|row| product(700 + row, 3, 20 + row, 1, 50))
        .collect();
    let near: Vec<serde_json::Value> = [750i64, 800, 775]
        .iter()
        .enumerate()
        .map(|(row, cents)| product(30 + row as u64, 3, 7 + row as u64, 1, *cents))
        .collect();
    let wide: Vec<serde_json::Value> = [750i64, 1_500, 1_550, 1_450]
        .iter()
        .enumerate()
        .map(|(row, cents)| product(40 + row as u64, 4, 10 + row as u64, 1, *cents))
        .collect();
    for day in 0..12i32 {
        let mut all: Vec<serde_json::Value> = asks.clone();
        all.push(product(710, 4, 22, 1, 50));
        all.push(product(711, 4, 23, 1, 50));
        all.push(keeper());
        for (listings, span) in [(&near, 4i32), (&wide, 4)] {
            all.extend(
                listings
                    .iter()
                    .enumerate()
                    .filter(|(row, _)| day < (*row as i32) + span)
                    .map(|(_, listing)| listing.clone()),
            );
        }
        b.night(day, &all);
    }
    let (rows, skipped) = sold_rows_guarded(&b.engine, &b.shaper.strings, D0, D0 + 11);
    let days: Vec<(i64, i32, f64)> = rows
        .iter()
        .map(|row| (row.key.blueprint, row.key.day - D0, row.median_pkn))
        .collect();
    assert_eq!(days, vec![(3, 6, 1_550.0), (4, 7, 2_900.0)]);
    let skips: Vec<(i32, usize)> = skipped
        .iter()
        .map(|(day, count)| (*day - D0, *count))
        .collect();
    assert_eq!(skips, vec![(4, 2), (5, 2), (6, 1)]);
}
