//! `pokoin-catalogue-fix` — apply a reviewed list of name and set corrections to one
//! other game's catalogue.
//!
//! Every game but Pokémon has its own database, and the nightly import only adds
//! cards: when CardTrader corrects a name or moves a card to another set, our row
//! keeps the old one. A person reviews the differences and keeps the lines to apply;
//! this tool applies that list, one card in one transaction, and writes the undo file
//! as it goes.
//!
//! The list is read in full before anything touches the database, so a wrong header, a
//! wrong number of columns or a doubled `(id, field)` stops the run before the first
//! row is read. Pokémon is not supported: `--database pokoin_marketplace` is refused.
//! The database address comes from the environment (`db::WRITER_URL_ENV`), never from
//! an argument, and is never printed.
//!
//! `cargo test -p catalogue-fix` runs the unit tests only;
//! `tests/catalogue_fix_flow.rs` needs `POKOIN_TEST_DATABASE_URL` and skips itself when
//! it is absent.

pub mod apply;
pub mod args;
pub mod db;
pub mod derive;
pub mod list;
pub mod report;
pub mod sql;
pub mod undo;

use args::Command;
use db::Db;
use list::{cards, parse_file};
use report::{self, Row};
use undo::Undo;

/// Run one parsed command. The number is the process exit status: 0 when nothing was
/// refused, 2 when at least one card was, 1 for every other failure.
pub async fn run(command: &Command) -> Result<i32, String> {
    let lines = parse_file(&command.list)?;
    let grouped = cards(&lines);
    let mut db = Db::open(&command.database).await?;
    let target = match command.apply {
        true => command.undo.as_deref(),
        false => None,
    };
    let mut undo = Undo::new(target);
    if !command.apply {
        db.begin_read_only().await?;
    }
    let mut rows: Vec<Row> = Vec::new();
    let mut sets: Vec<String> = Vec::new();
    for card in &grouped {
        let outcome = apply::card(&mut db, card, command.apply, &mut undo).await?;
        sets.extend(outcome.sets);
        println!("{}", outcome.row.line());
        rows.push(outcome.row);
    }
    if !command.apply {
        db.commit().await?;
    }
    if command.apply && !sets.is_empty() {
        refresh(&mut db, &sets).await?;
    }
    println!("{}", report::totals(&rows));
    Ok(report::exit_code(&rows))
}

/// After the last card: the set counts, then the set order for every set the run left
/// or took. A failure here is said plainly and the run exits 1; the cards stay
/// corrected. The live derivation of the whole catalogue is never called.
async fn refresh(db: &mut Db, sets: &[String]) -> Result<(), String> {
    let counts = "select public.refresh_marketplace_set_catalog_counts()";
    let outcome = sqlx::query(counts).execute(&mut db.conn).await;
    if let Err(error) = outcome {
        return Err(db.why("the set counts failed", error));
    }
    let order = "select public.marketplace_refresh_set_order($1::text)";
    for name in sets {
        let query = sqlx::query(order).bind(name);
        let outcome = query.execute(&mut db.conn).await;
        if let Err(error) = outcome {
            return Err(db.why("the set order failed", error));
        }
    }
    Ok(())
}
