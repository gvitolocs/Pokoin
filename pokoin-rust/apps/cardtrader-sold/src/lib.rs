//! Nightly CardTrader sold graph for every game, from the stored listing books.
//!
//! The job replays the nights already on disk — Pokémon's included, where the
//! Oracle SQL rebuild used to own the graph and now defers to this engine through
//! `cardtrader_sold_daily_owner` (migration 153) — over the same rules (seller-stack
//! identity, 3-day minimum age, 3 complete absences, continuity, vacation, store
//! withdrawal) and writes only `cardtrader_sold_daily` into each game database, so the
//! per-listing history never reaches the Pi replica. An inferred sale is capped by the
//! cheapest other copy of its facet in the book of the night it vanished, and a night
//! with no book is not rewritten at all. See `docs/CARDTRADER_DAILY_DUMP.md`.

pub mod db;
pub mod engine;
pub mod fx;
pub mod listing;
pub mod nights;
pub mod run;
pub mod sold;

pub use run::run;
