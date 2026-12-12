//! `pokoin-tcgplayer-conditions` — TCGplayer's market price per condition for
//! the daily watchlist: `map` turns the Cardmarket watchlist into the
//! TCGplayer products to open, `walk` reads those product pages into a raw
//! day file, `load` puts that file into `tcg_condition_daily`.
//!
//!   TCGPRICES_DATABASE_URL=… pokoin-tcgplayer-conditions map \
//!     --cm-watchlist watchlist.jsonl --out products.jsonl
//!   pokoin-tcgplayer-conditions walk [args]
//!   TCGPRICES_DATABASE_URL=… pokoin-tcgplayer-conditions load \
//!     --file products-2026-12-05.jsonl [--apply]

use std::process::ExitCode;

mod load;
mod map;
mod walk;

/// What the binary does with no argument, `--help` or an unknown command: exit
/// code 2, the same answer for all three, because none of them named a command.
const USAGE: &str = concat!(
    "usage: pokoin-tcgplayer-conditions <command> [args]\n",
    "\n",
    "  map   --cm-watchlist <file> --out <file>\n",
    "          watchlist cards -> the TCGplayer products the walk opens\n",
    "  walk  [args]\n",
    "          those product pages -> one raw JSONL file per UTC day\n",
    "  load  --file <raw.jsonl> [--apply]\n",
    "          a raw day file -> public.tcg_condition_daily\n",
    "\n",
    "  env TCGPRICES_DATABASE_URL   map, and load with --apply\n",
);

#[tokio::main]
async fn main() -> ExitCode {
    let mut argv = std::env::args().skip(1);
    let command = argv.next();
    let rest = argv.collect();
    match command.as_deref() {
        Some("map") => map::main(rest).await,
        Some("load") => load::main(rest).await,
        Some("walk") => walk::main(rest).await,
        Some(other) if !matches!(other, "-h" | "--help") => {
            eprintln!("pokoin-tcgplayer-conditions: unknown command {other}");
            usage()
        }
        _ => usage(),
    }
}

/// The usage text belongs on stderr here: it comes with a failing exit code.
fn usage() -> ExitCode {
    eprint!("{USAGE}");
    ExitCode::from(2)
}
