//! The Pokémon sold rules, night by night, on tiny books.

use std::collections::HashMap;

use cardtrader_sold::engine::{Engine, Night, Reason, Status};
use cardtrader_sold::listing::{Listing, Shaper};
use cardtrader_sold::sold::sold_rows;
use serde_json::json;

const D0: i32 = 740_000;
const EXPANSION: i64 = 10;
/// A second expansion, so a night can have a book for one and not the other.
const OTHER: i64 = 20;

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

    /// The same replay with Pokémon's row rule: the sold `reverse` column is a reverse holo
    /// and no other foil (`game_id` 5, `sold::row_reverse`).
    fn pokemon() -> Self {
        let mut book = Self::new();
        book.engine.pokemon = true;
        book
    }

    fn rows(&mut self, products: &[serde_json::Value]) -> Vec<Listing> {
        products
            .iter()
            .filter_map(|p| self.shaper.listing(p, None))
            .collect()
    }

    /// One night with one expansion book.
    fn night(&mut self, day: i32, products: &[serde_json::Value]) {
        self.books(day, &[(EXPANSION, products)]);
    }

    /// One night with a book per expansion. An expansion left out is a book the dump
    /// never wrote — a partial night — so nothing about that expansion is known.
    fn books(&mut self, day: i32, books: &[(i64, &[serde_json::Value])]) {
        let night = Night::new(D0 + day);
        for (expansion, products) in books {
            let rows = self.rows(products);
            self.engine.expansion(night, *expansion, rows);
        }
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
    // The keeper is the same facet still on sale at 1 000 PKN, so it caps the
    // 2 000 PKN ask the vanished stack had.
    assert_eq!(rows[0].median_pkn, 1000.0);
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

/// The shape of a night whose dump died: books for the expansions it reached and none
/// for the rest. A listing in an expansion the night does not have is not observed, so
/// it carries over to the next night that has it instead of looking sold in between.
#[test]
fn an_expansion_missing_from_a_partial_night_carries_its_listings_over() {
    let mut b = Book::new();
    let one = [product(1, 1, 7, 1, 1000), keeper()];
    let two = [product(2, 2, 8, 1, 1000), product(3, 2, 42, 1, 1000)];
    for day in 0..3 {
        b.books(day, &[(EXPANSION, &one[..]), (OTHER, &two[..])]);
    }
    // The killed night: this game's second expansion has no book.
    b.books(3, &[(EXPANSION, &one[..])]);
    for day in 4..8 {
        b.books(day, &[(EXPANSION, &one[..]), (OTHER, &two[..])]);
    }
    assert!(b.episodes(2).is_empty(), "{:?}", b.episodes(2));
    assert!(b.episodes(3).is_empty(), "{:?}", b.episodes(3));
    let rows = sold_rows(&b.engine, &b.shaper.strings, D0, D0 + 8);
    assert!(rows.iter().all(|row| row.key.blueprint != 2), "{rows:?}");
}

/// The other half: a listing that is really gone is still judged, the way the engine
/// judges it without any gap — the night the book comes back cannot date the absence, so
/// it is a cutover, and one that leaves after the book has been whole again is a sale.
#[test]
fn a_listing_gone_around_a_partial_night_is_judged_as_ever() {
    let mut b = Book::new();
    let one = [product(1, 1, 7, 1, 1000), keeper()];
    let two = [
        product(2, 2, 8, 1, 1000),
        product(3, 2, 9, 1, 1000),
        product(4, 2, 42, 1, 1000),
    ];
    for day in 0..3 {
        b.books(day, &[(EXPANSION, &one[..]), (OTHER, &two[..])]);
    }
    b.books(3, &[(EXPANSION, &one[..])]);
    let back = [product(3, 2, 9, 1, 1000), product(4, 2, 42, 1, 1000)];
    b.books(4, &[(EXPANSION, &one[..]), (OTHER, &back[..])]);
    assert_eq!(b.episodes(2)[0].1, Reason::CompleteBookCutover);
    assert_eq!(b.episodes(2)[0].0, 4);
    // Listing 3 leaves a night later, with a whole book on the night before it.
    let later = [product(4, 2, 42, 1, 1000)];
    for day in 5..8 {
        b.books(day, &[(EXPANSION, &one[..]), (OTHER, &later[..])]);
    }
    assert_eq!(b.episodes(3)[0].1, Reason::InferredSale);
    assert_eq!(b.episodes(3)[0].0, 5);
    let sold: Vec<_> = sold_rows(&b.engine, &b.shaper.strings, D0, D0 + 8)
        .into_iter()
        .filter(|row| row.key.blueprint == 2)
        .map(|row| row.key.day)
        .collect();
    assert_eq!(sold, vec![D0 + 5]);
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
fn a_removed_listing_far_above_the_facet_live_ask_sells_at_the_cheapest_ask() {
    // Victini, Temporal Forces 030/162 IT: one seller pulls six listings of one
    // stack on one night, five priced 0.11-0.24 EUR and one 3.10 EUR, while the
    // printing's live asks are 0.11, 0.19, 0.20, 0.20 and 0.24 EUR. The owner's rule
    // of 2026-12-02 prices an inferred sale at the cheapest copy of its facet that was
    // still on sale, so all six enter the day at 22 PKN: the 3.10 EUR removal can no
    // longer set a price above the copies that stayed. The reverse facet has no live
    // copy at all, so nothing measures it and the 3.10 EUR removal keeps its price.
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
    // A 2 EUR removal against a 1 EUR live ask: it sells at the ask.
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
            (1, false, 6, 22.0, 22.0, 22.0),
            (1, true, 1, 620.0, 620.0, 620.0),
            (4, false, 1, 100.0, 100.0, 100.0),
        ]
    );
    assert_eq!(rows[0].listings, 6);
    assert_eq!(rows[0].sold_qty, 6);
}

#[test]
fn a_facets_single_live_ask_caps_an_inferred_sale() {
    // One seller asking 0.01 EUR (2 PKN) on a printing that a seller pulls at
    // 0.25 EUR (50 PKN). One ask is still a price and not a median, so it measures
    // nothing for the guard — but it is a copy that stayed on sale, so the removal is
    // recorded at 2 PKN. The keeper's 1 EUR copy is dearer and cannot raise it.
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
        (1, 2.0, 2.0)
    );
}

#[test]
fn a_cheap_ask_among_real_asks_caps_the_facets_sales() {
    // The printing is asked at 0.01, 1.50, 1.60 and 1.70 EUR. The 0.01 EUR copy does
    // not pull the median down any more than it did — but it is a listing that stayed
    // on sale, so each of the three 1.50 EUR removals is recorded at 2 PKN.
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
        (3, 2.0, 2.0, 2.0)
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
    // Two sellers ask 0.01 EUR (2 PKN) on a printing that sells at 1.50 EUR (300 PKN)
    // every day for eight days. The guard used to spend the first two of them as
    // pending observations against that 2 PKN median; the copies that stayed on sale
    // now price the removals instead, so all eight days count — each at the 2 PKN that
    // was the cheapest copy still listed.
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
    let (rows, skipped, _) = sold_rows_guarded(&b.engine, &b.shaper.strings, D0, D0 + 14);
    let days: Vec<(i32, i64, f64)> = rows
        .iter()
        .map(|row| (row.key.day - D0, row.sample_count, row.median_pkn))
        .collect();
    assert_eq!(
        days,
        vec![
            (4, 1, 2.0),
            (5, 1, 2.0),
            (6, 1, 2.0),
            (7, 1, 2.0),
            (8, 1, 2.0),
            (9, 1, 2.0),
            (10, 1, 2.0),
            (11, 1, 2.0),
        ],
        "every day counts, at the cheapest copy that stayed"
    );
    let skips: Vec<(i32, usize)> = skipped
        .iter()
        .map(|(day, count)| (*day - D0, *count))
        .collect();
    assert_eq!(skips, Vec::new());
}

#[test]
fn a_pulled_stack_with_a_live_copy_counts_at_that_copy() {
    // One seller pulls a 1.50 EUR stack, relists it and pulls it again, on three
    // separate days, against the same two 0.01 EUR asks. The level rule used to keep
    // all three days out until a second seller stood at 1.50 EUR; a copy that stayed
    // on sale now prices the removals, so each of the three days counts at 2 PKN and
    // the seller count changes nothing.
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
        let (rows, skipped, _) = sold_rows_guarded(&b.engine, &b.shaper.strings, D0, D0 + 35);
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
    let counted = vec![(4, 2.0), (18, 2.0), (32, 2.0)];
    assert_eq!(replay(7).0, counted.clone(), "one seller sells at the ask");
    assert_eq!(replay(7).1, Vec::new());
    assert_eq!(replay(6).1, Vec::new());
    assert_eq!(replay(6).0, counted, "as with a second seller");
}

#[test]
fn a_moving_price_counts_at_the_copy_that_stays() {
    // The printing sells at 100 PKN on two days, then the market moves and three days
    // sell at 1500 PKN. The guard measured the jump against the kept series and made
    // the first two 1500 PKN days wait as pending observations; the 100 PKN copy that
    // never left prices them now, so all five days count at that copy.
    use cardtrader_sold::sold::sold_rows_guarded;
    let mut b = Book::new();
    // One copy that never leaves: it is the facet's reference.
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
    let (rows, skipped, _) = sold_rows_guarded(&b.engine, &b.shaper.strings, D0, D0 + 11);
    let days: Vec<(i32, f64)> = rows
        .iter()
        .map(|row| (row.key.day - D0, row.median_pkn))
        .collect();
    assert_eq!(
        days,
        vec![(4, 100.0), (5, 100.0), (6, 100.0), (7, 100.0), (8, 100.0)]
    );
    let skips: Vec<(i32, usize)> = skipped
        .iter()
        .map(|(day, count)| (*day - D0, *count))
        .collect();
    assert_eq!(skips, Vec::new());
}

#[test]
fn a_pull_at_two_hundred_times_the_book_sells_at_the_book() {
    // Two 100 PKN asks hold the book. Three sellers pull 1 500, 3 000 and then
    // 20 000 PKN stacks on three days: the guard used to spend two days building a
    // reference and then call the third a hundred times the book, keeping nothing.
    // Each pull is now recorded at the 100 PKN that was still listed under it.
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
    let (rows, skipped, _) = sold_rows_guarded(&b.engine, &b.shaper.strings, D0, D0 + 11);
    let days: Vec<(i32, f64)> = rows
        .iter()
        .map(|row| (row.key.day - D0, row.median_pkn))
        .collect();
    assert_eq!(days, vec![(4, 100.0), (5, 100.0), (6, 100.0)]);
    let skips: Vec<(i32, usize)> = skipped
        .iter()
        .map(|(day, count)| (*day - D0, *count))
        .collect();
    assert_eq!(skips, Vec::new());
}

#[test]
fn a_level_the_book_keeps_returning_to_sells_at_the_book() {
    // One facet pulls 1 500, 1 600 and 1 550 PKN on three days; another pulls
    // 1 500, 3 000, 3 100 and 2 900 PKN on four. Two 100 PKN asks per facet stay in
    // the book the whole time, so every one of those seven removals is recorded at
    // the ask that outlived it.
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
    let (rows, skipped, _) = sold_rows_guarded(&b.engine, &b.shaper.strings, D0, D0 + 11);
    let days: Vec<(i64, i32, f64)> = rows
        .iter()
        .map(|row| (row.key.blueprint, row.key.day - D0, row.median_pkn))
        .collect();
    assert_eq!(
        days,
        vec![
            (3, 4, 100.0),
            (3, 5, 100.0),
            (3, 6, 100.0),
            (4, 4, 100.0),
            (4, 5, 100.0),
            (4, 6, 100.0),
            (4, 7, 100.0),
        ]
    );
    let skips: Vec<(i32, usize)> = skipped
        .iter()
        .map(|(day, count)| (*day - D0, *count))
        .collect();
    assert_eq!(skips, Vec::new());
}

#[test]
fn a_pull_at_fifteen_times_the_cheapest_live_copy_sells_at_that_copy() {
    // The printing is asked at 0.50 and 2.50 EUR (100 and 500 PKN) while one seller
    // asks 7.50 EUR (1 500 PKN) for a stack of three copies and pulls it on night four.
    // 1 500 PKN is fifteen times the copy that stayed, so the day is written at 100 PKN
    // — the median, the minimum and the maximum alike — with the three copies still
    // counted as sold.
    let mut b = Book::new();
    let pull = product(1, 2, 7, 3, 750);
    let dear = product(2, 2, 20, 1, 250);
    let cheap = product(3, 2, 21, 1, 50);
    for day in 0..4 {
        b.night(day, &[pull.clone(), dear.clone(), cheap.clone()]);
    }
    for day in 4..7 {
        b.night(day, &[dear.clone(), cheap.clone()]);
    }
    let rows = sold_rows(&b.engine, &b.shaper.strings, D0, D0 + 7);
    assert_eq!(rows.len(), 1);
    let row = &rows[0];
    assert_eq!(
        (
            row.key.blueprint,
            row.key.day - D0,
            row.sample_count,
            row.min_pkn,
            row.median_pkn,
            row.max_pkn,
            row.sold_qty,
            row.listings
        ),
        (2, 4, 1, 100.0, 100.0, 100.0, 3, 1)
    );
}

#[test]
fn the_cheapest_copy_pulls_at_its_own_price() {
    // The pulled listing IS the facet's cheapest copy: the cap is min(its own price,
    // the cheapest copy that stayed), so nothing raises it to the 500 PKN ask and the
    // 100 PKN sale is written as it stood.
    let mut b = Book::new();
    let pull = product(1, 2, 7, 1, 50);
    let dear = product(2, 2, 20, 1, 250);
    for day in 0..4 {
        b.night(day, &[pull.clone(), dear.clone()]);
    }
    for day in 4..7 {
        b.night(day, std::slice::from_ref(&dear));
    }
    let rows = sold_rows(&b.engine, &b.shaper.strings, D0, D0 + 7);
    assert_eq!(rows.len(), 1);
    assert_eq!(
        (
            rows[0].min_pkn,
            rows[0].median_pkn,
            rows[0].max_pkn,
            rows[0].sold_qty
        ),
        (100.0, 100.0, 100.0, 1)
    );
}

#[test]
fn two_pulls_on_one_day_are_capped_by_the_cheapest_remaining_copy() {
    // Two sellers pull 1 500 and 3 000 PKN stacks on the same night. Blueprint 2 keeps
    // only a 5 000 PKN copy, so neither pull is capped by the other — one night's two
    // removals are not each other's still-listed copy — and the day is written between
    // them. Blueprint 3 keeps that same dear copy plus a 100 PKN one, so there both
    // removals are recorded at 100 PKN.
    let mut b = Book::new();
    let pull_a = product(1, 2, 7, 1, 750);
    let pull_b = product(2, 2, 8, 1, 1_500);
    let dear2 = product(3, 2, 20, 1, 2_500);
    let pull_c = product(4, 3, 9, 1, 750);
    let pull_d = product(5, 3, 10, 1, 1_500);
    let dear3 = product(6, 3, 21, 1, 2_500);
    let cheap3 = product(7, 3, 22, 1, 50);
    for day in 0..4 {
        b.night(
            day,
            &[
                pull_a.clone(),
                pull_b.clone(),
                dear2.clone(),
                pull_c.clone(),
                pull_d.clone(),
                dear3.clone(),
                cheap3.clone(),
            ],
        );
    }
    for day in 4..7 {
        b.night(day, &[dear2.clone(), dear3.clone(), cheap3.clone()]);
    }
    let rows = sold_rows(&b.engine, &b.shaper.strings, D0, D0 + 7);
    let facets: Vec<(i64, i64, f64, f64, f64, i64)> = rows
        .iter()
        .map(|row| {
            (
                row.key.blueprint,
                row.sample_count,
                row.min_pkn,
                row.median_pkn,
                row.max_pkn,
                row.sold_qty,
            )
        })
        .collect();
    assert_eq!(
        facets,
        vec![
            (2, 2, 1_500.0, 2_250.0, 3_000.0, 2),
            (3, 2, 100.0, 100.0, 100.0, 2),
        ]
    );
}

#[test]
fn the_zero_switch_picks_which_copies_measure_the_facet() {
    // CardTrader marks the sellers that can move stock through its hub on the listing's
    // `user` object (`can_sell_via_hub`, with `can_sell_sealed_with_ct_zero` beside it),
    // which is what `cardtrader_facet_prices` prices a set from. The shaper reads both
    // onto `Listing::zero` and one constant decides the reference set: the run keeps
    // every copy of the facet, the switch keeps only the hub ones.
    use cardtrader_sold::listing::ZERO_FLAGS;
    use cardtrader_sold::sold::{is_reference, REFERENCE_ZERO_ONLY};
    assert_eq!(
        ZERO_FLAGS,
        ["can_sell_via_hub", "can_sell_sealed_with_ct_zero"]
    );
    const { assert!(!REFERENCE_ZERO_ONLY, "the run measures every copy") };
    let mut hub = product(2, 2, 20, 1, 250);
    hub["user"]["can_sell_via_hub"] = json!(true);
    let mut sealed = product(4, 2, 22, 1, 250);
    sealed["can_sell_sealed_with_ct_zero"] = json!(true);
    let plain = product(3, 2, 21, 1, 50);
    let mut shaper = Shaper::new(0.005, HashMap::new());
    let hub_listing = shaper.listing(&hub, None).unwrap();
    let sealed_listing = shaper.listing(&sealed, None).unwrap();
    let plain_listing = shaper.listing(&plain, None).unwrap();
    assert!(hub_listing.zero && sealed_listing.zero && !plain_listing.zero);
    assert!(is_reference(&hub_listing, true) && is_reference(&sealed_listing, true));
    assert!(!is_reference(&plain_listing, true) && is_reference(&plain_listing, false));
    // The book the run reads caps the pull by the cheapest copy of its facet, hub or not.
    let mut b = Book::new();
    let pull = product(1, 2, 7, 1, 750);
    for day in 0..4 {
        b.night(day, &[pull.clone(), hub.clone(), plain.clone()]);
    }
    for day in 4..7 {
        b.night(day, &[hub.clone(), plain.clone()]);
    }
    let rows = sold_rows(&b.engine, &b.shaper.strings, D0, D0 + 7);
    assert_eq!(rows[0].median_pkn, 100.0);
}

#[test]
fn a_copy_that_leaves_later_still_prices_the_night_it_was_on() {
    // A 1 000 PKN stack vanishes while a 100 PKN copy of the same facet is on sale, and
    // that copy leaves the book before the replay ends. The day is stored at 100 PKN:
    // what the night's own book said, not what survived to the end of the replay.
    let mut b = Book::new();
    let stack = product(1, 2, 7, 1, 500);
    let cheap = product(2, 2, 20, 1, 50);
    let dear = product(3, 2, 21, 1, 1_000);
    for day in 0..4 {
        b.night(day, &[stack.clone(), cheap.clone(), dear.clone(), keeper()]);
    }
    for day in 4..6 {
        b.night(day, &[cheap.clone(), dear.clone(), keeper()]);
    }
    for day in 6..9 {
        b.night(day, &[dear.clone(), keeper()]);
    }
    let rows = sold_rows(&b.engine, &b.shaper.strings, D0, D0 + 9);
    let days: Vec<(i32, f64)> = rows
        .iter()
        .map(|row| (row.key.day - D0, row.median_pkn))
        .collect();
    assert_eq!(days, vec![(4, 100.0), (6, 100.0)]);
}

#[test]
fn a_copy_that_arrives_later_prices_no_night_before_it() {
    // The same 1 000 PKN stack vanishes on night 4, and a 100 PKN copy first appears on
    // night 6: it was not on that night's book, so it prices nothing and the stack keeps
    // its own ask. The other copy that arrived before the vanish caps it.
    let mut b = Book::new();
    let stack = product(1, 2, 7, 1, 500);
    let later = product(2, 2, 20, 1, 50);
    let mut played = product(3, 2, 21, 1, 100);
    played["properties_hash"]["condition"] = json!("Played");
    for day in 0..4 {
        b.night(day, &[stack.clone(), played.clone(), keeper()]);
    }
    // 2's book stays non-empty through a different condition: an emptied printing is
    // frozen rather than sold.
    for day in 4..6 {
        b.night(day, &[played.clone(), keeper()]);
    }
    for day in 6..9 {
        b.night(day, &[played.clone(), later.clone(), keeper()]);
    }
    let rows = sold_rows(&b.engine, &b.shaper.strings, D0, D0 + 9);
    let days: Vec<(i32, f64)> = rows
        .iter()
        .map(|row| (row.key.day - D0, row.median_pkn))
        .collect();
    assert_eq!(days, vec![(4, 1_000.0)]);
}

#[test]
fn the_no_reference_sale_is_judged_by_asking_prices_not_capped_ones() {
    // A 2 PKN copy caps three 300 PKN sales; after it is gone a 50 PKN sale has no copy
    // of its own night. Fed the capped prices, the guard sees a 25x jump over a 2 PKN
    // series and drops that day; fed the prices the sellers actually held, 50 PKN sits
    // under the series and counts. The cap may not starve the guard it feeds.
    use cardtrader_sold::sold::sold_rows_guarded;
    let mut b = Book::new();
    let floor = product(500, 2, 60, 1, 1);
    let mut played = product(501, 2, 61, 1, 100);
    played["properties_hash"]["condition"] = json!("Played");
    let sales: Vec<serde_json::Value> = [150i64, 150, 150]
        .iter()
        .enumerate()
        .map(|(row, cents)| product(10 + row as u64, 2, 7 + row as u64, 1, *cents))
        .collect();
    let late = product(20, 2, 30, 1, 25);
    for day in 0..12i32 {
        let mut all: Vec<serde_json::Value> = sales
            .iter()
            .enumerate()
            .filter(|(row, _)| day < (*row as i32) + 4)
            .map(|(_, listing)| listing.clone())
            .collect();
        if day < 7 {
            all.push(floor.clone());
        }
        if day < 9 {
            all.push(late.clone());
        }
        all.push(played.clone());
        b.night(day, &all);
    }
    let (rows, skipped, _) = sold_rows_guarded(&b.engine, &b.shaper.strings, D0, D0 + 11);
    let days: Vec<(i32, f64)> = rows
        .iter()
        .map(|row| (row.key.day - D0, row.median_pkn))
        .collect();
    assert_eq!(
        days,
        vec![(4, 2.0), (5, 2.0), (6, 2.0), (7, 2.0), (9, 50.0)],
        "the capped series is what the row stores"
    );
    let skips: Vec<(i32, usize)> = skipped
        .iter()
        .map(|(day, count)| (*day - D0, *count))
        .collect();
    assert_eq!(skips, Vec::new(), "the 50 PKN ask is not an outlier");
}

#[test]
fn a_signed_copy_prices_only_signed_sales() {
    // A 10 PKN signed copy outlives a 1 000 PKN unsigned stack and a 10 PKN unsigned copy
    // outlives a 1 500 PKN signed one. Neither sale is capped by the other flag: a signed
    // copy is not the same thing on the market as an unsigned one.
    let mut b = Book::new();
    let unsigned = product(1, 2, 7, 1, 500);
    let mut signed_ask = product(2, 2, 20, 1, 5);
    signed_ask["properties_hash"]["signed"] = json!(true);
    let mut signed_stack = product(3, 3, 8, 1, 750);
    signed_stack["properties_hash"]["signed"] = json!(true);
    let unsigned_ask = product(4, 3, 22, 1, 5);
    for day in 0..4 {
        b.night(
            day,
            &[
                unsigned.clone(),
                signed_ask.clone(),
                signed_stack.clone(),
                unsigned_ask.clone(),
                keeper(),
            ],
        );
    }
    for day in 4..7 {
        b.night(day, &[signed_ask.clone(), unsigned_ask.clone(), keeper()]);
    }
    let rows = sold_rows(&b.engine, &b.shaper.strings, D0, D0 + 7);
    let facets: Vec<(i64, f64)> = rows
        .iter()
        .map(|row| (row.key.blueprint, row.median_pkn))
        .collect();
    assert_eq!(facets, vec![(2, 1_000.0), (3, 1_500.0)]);
}

#[test]
fn a_cent_price_stores_a_whole_pkn() {
    // 4.60 EUR / 0.005 comes out 919.9999999999999 in binary — one of the exact values a
    // production `--compare` printed. `cardtrader_sold_daily` holds scale 0, and the report
    // prints PKN as digits, so 22 copies of that listing store 920.
    let mut b = Book::new();
    let copies: Vec<serde_json::Value> = (0..22)
        .map(|i| product(10 + i, 2, 100 + i, 1, 460))
        .collect();
    let mut nights: Vec<serde_json::Value> = copies.clone();
    nights.push(product(7, 2, 97, 1, 5_000));
    nights.push(keeper());
    for day in 0..4 {
        b.night(day, &nights);
    }
    let rest = [product(7, 2, 97, 1, 5_000), keeper()];
    for day in 4..9 {
        b.night(day, &rest);
    }
    let rows = sold_rows(&b.engine, &b.shaper.strings, D0, D0 + 8);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].listings, 22);
    assert_eq!(rows[0].sold_qty, 22);
    assert_eq!(
        (rows[0].median_pkn, rows[0].min_pkn, rows[0].max_pkn),
        (920.0, 920.0, 920.0)
    );
    // What the report prints, not what the float happens to be near.
    assert_eq!(rows[0].median_pkn.to_string(), "920");
    // The write boundary holds the same line for a number that never went through the
    // conversion: whole, at least one PKN, and never below the day's own cheapest.
    use cardtrader_sold::db::stored_price;
    assert_eq!(stored_price(4.6_f64 / 0.005, 1), 920);
    assert_eq!(stored_price(0.14_f64 / 0.005, 1), 28);
    assert_eq!(stored_price(0.4, 1), 1);
    assert_eq!(stored_price(900.0, 1_000), 1_000);
}

#[test]
fn the_compare_counts_the_removals_that_never_became_a_row() {
    use cardtrader_sold::sold::{sold_rows_guarded, Drop};
    let mut b = Book::new();
    let sale = product(1, 2, 7, 2, 1_000);
    let young = product(2, 3, 8, 1, 1_000);
    let old_id = product(3, 4, 9, 1, 1_000);
    let new_id = product(4, 4, 9, 1, 900);
    // Each blueprint keeps one copy on sale throughout, so no vanish here is the whole
    // book leaving (075) rather than one stack.
    let stay = [
        product(7, 2, 97, 1, 5_000),
        product(8, 3, 96, 1, 5_000),
        product(9, 4, 95, 1, 5_000),
        keeper(),
    ];
    let mut before: Vec<serde_json::Value> = vec![sale.clone(), old_id.clone()];
    before.extend(stay.iter().cloned());
    for day in 0..4 {
        b.night(day, &before);
    }
    let mut middle: Vec<serde_json::Value> = vec![young, new_id.clone()];
    middle.extend(stay.iter().cloned());
    b.night(4, &middle);
    // The young stack leaves again the very next night: seen one day, gone.
    let mut after: Vec<serde_json::Value> = vec![new_id];
    after.extend(stay.iter().cloned());
    for day in 5..9 {
        b.night(day, &after);
    }
    let (rows, _skipped, drops) = sold_rows_guarded(&b.engine, &b.shaper.strings, D0, D0 + 8);
    assert_eq!(rows.len(), 1, "only the stack that really sold");
    assert_eq!(rows[0].key.blueprint, 2);
    assert_eq!(drops.get(&Drop::TooYoung), Some(&1), "{drops:?}");
    assert_eq!(drops.get(&Drop::NotSale), Some(&1), "{drops:?}");
    // The names are what the report prints, so they stay readable.
    assert_eq!(Drop::TooYoung.name(), "listed_under_three_days");
    assert_eq!(Drop::NotSale.name(), "not_a_sale_reason");
}

/// A Pokémon listing of blueprint `blueprint`, priced in cents: `facet` is the finish
/// property CardTrader names it with (`pokemon_reverse`, `pokemon_cold_foil`, …), and
/// `None` is a plain copy.
fn pokemon(
    id: u64,
    blueprint: i64,
    seller: u64,
    cents: i64,
    facet: Option<(&str, &str)>,
) -> serde_json::Value {
    let mut p = product(id, blueprint, seller, 1, cents);
    p["properties_hash"] = json!({"condition": "Near Mint", "pokemon_language": "en"});
    if let Some((key, value)) = facet {
        p["properties_hash"][key] = json!(value);
    }
    p
}

/// `cardtrader_listing_is_reverse` is the whole of Pokémon's `reverse` column: a cold foil
/// is an ordinary copy of its printing, so its sale lands in the `reverse = false` row and
/// the reverse holo's in its own. Folded together, as this engine used to fold them, the
/// two would be one row with one median.
#[test]
fn a_pokemon_cold_foil_is_not_a_reverse_holo() {
    let mut b = Book::pokemon();
    let cold = pokemon(1, 7, 7, 3_000, Some(("pokemon_cold_foil", "Cold Foil")));
    let rainbow = pokemon(
        2,
        7,
        8,
        3_000,
        Some(("pokemon_rainbow_foil", "Rainbow Foil")),
    );
    let holo = pokemon(3, 7, 9, 3_100, Some(("pokemon_reverse", "true")));
    let plain = pokemon(4, 7, 10, 5_000, None);
    let plain2 = pokemon(5, 7, 11, 5_200, None);
    for day in 0..4 {
        b.night(
            day,
            &[
                cold.clone(),
                rainbow.clone(),
                holo.clone(),
                plain.clone(),
                plain2.clone(),
            ],
        );
    }
    for day in 4..10 {
        b.night(day, &[plain.clone(), plain2.clone()]);
    }
    let rows = sold_rows(&b.engine, &b.shaper.strings, D0, D0 + 9);
    let facets: Vec<(bool, i32, f64)> = rows
        .iter()
        .map(|row| (row.key.reverse, row.key.day - D0, row.median_pkn))
        .collect();
    // The two non-reverse foils share the ordinary row (6000, 6000); the holo is its own.
    assert_eq!(facets, vec![(false, 4, 6_000.0), (true, 4, 6_200.0)]);
    assert_eq!(
        rows[0].sold_qty, 2,
        "cold foil and rainbow foil sold together"
    );
}

/// A reverse holo is `reverse`, and only that: the same book with no reverse listing has no
/// `reverse` row at all, however many foil copies it sold.
#[test]
fn a_pokemon_reverse_holo_is_reverse() {
    let mut b = Book::pokemon();
    let holo = pokemon(1, 7, 7, 3_000, Some(("pokemon_reverse", "true")));
    let plain = pokemon(2, 7, 8, 5_000, None);
    let plain2 = pokemon(3, 7, 9, 5_200, None);
    for day in 0..4 {
        b.night(day, &[holo.clone(), plain.clone(), plain2.clone()]);
    }
    for day in 4..10 {
        b.night(day, &[plain.clone(), plain2.clone()]);
    }
    let rows = sold_rows(&b.engine, &b.shaper.strings, D0, D0 + 9);
    assert_eq!(
        rows.len(),
        1,
        "{:?}",
        rows.iter().map(|row| &row.key).collect::<Vec<_>>()
    );
    assert!(rows[0].key.reverse, "a reverse holo is the reverse row");
    assert_eq!(rows[0].median_pkn, 6_000.0);
}

/// The other 15 databases were filled with any foil facet folded into `reverse`, and the
/// readers still read it that way (`crates/external/src/price_sources.rs:98`-`101`), so a
/// Magic book is untouched: its foil copies keep plotting as `reverse`.
#[test]
fn a_magic_foil_still_plots_as_reverse() {
    let mut b = Book::new();
    assert!(!b.engine.pokemon, "Magic is not the Pokémon database");
    let mut foil = product(51, 5, 7, 1, 3_000);
    foil["properties_hash"]["mtg_foil"] = json!(true);
    let mut second = product(52, 5, 8, 1, 3_200);
    second["properties_hash"]["mtg_foil"] = json!(true);
    let plain = product(53, 5, 9, 1, 9_000);
    for day in 0..4 {
        b.night(day, &[foil.clone(), second.clone(), plain.clone()]);
    }
    for day in 4..10 {
        b.night(day, std::slice::from_ref(&plain));
    }
    let rows = sold_rows(&b.engine, &b.shaper.strings, D0, D0 + 9);
    assert_eq!(rows.len(), 1);
    assert!(rows[0].key.reverse, "a Magic foil is still the reverse row");
    assert_eq!(rows[0].median_pkn, 6_200.0);
}

/// A cap is the cheapest *other* copy of the same facet, and the facet the cap groups by is
/// the listing's whole foil value, not the row's collapsed `reverse` column. So a 0.10 EUR
/// cold foil never prices a reverse holo's sale, and a 0.10 EUR reverse holo never prices a
/// cold foil's — even though on Pokémon both now share one row with the plain copies.
#[test]
fn the_cap_never_crosses_a_reverse_holo_and_a_foil() {
    let mut b = Book::pokemon();
    // Blueprint 7: the reverse holo leaves at 30 EUR while a cold foil asks 0.10 EUR.
    let holo = pokemon(71, 7, 7, 3_000, Some(("pokemon_reverse", "true")));
    let cheap_cold = pokemon(72, 7, 8, 10, Some(("pokemon_cold_foil", "Cold Foil")));
    // Blueprint 8: the same pair the other way round.
    let cold = pokemon(81, 8, 7, 3_000, Some(("pokemon_cold_foil", "Cold Foil")));
    let cheap_holo = pokemon(82, 8, 8, 10, Some(("pokemon_reverse", "true")));
    let plain = pokemon(90, 7, 9, 9_000, None);
    let plain8 = pokemon(91, 8, 10, 9_000, None);
    for day in 0..4 {
        b.night(
            day,
            &[
                holo.clone(),
                cold.clone(),
                cheap_cold.clone(),
                cheap_holo.clone(),
                plain.clone(),
                plain8.clone(),
            ],
        );
    }
    for day in 4..10 {
        b.night(
            day,
            &[
                cheap_cold.clone(),
                cheap_holo.clone(),
                plain.clone(),
                plain8.clone(),
            ],
        );
    }
    let rows = sold_rows(&b.engine, &b.shaper.strings, D0, D0 + 9);
    let facets: Vec<(i64, bool, f64)> = rows
        .iter()
        .map(|row| (row.key.blueprint, row.key.reverse, row.median_pkn))
        .collect();
    assert_eq!(facets, vec![(7, true, 6_000.0), (8, false, 6_000.0)]);
}
