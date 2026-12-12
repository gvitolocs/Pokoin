//! `pokoin-newset` — drive a newly imported set to a browsable card.
//!
//! A new set is a queue, not a bug report: it needs OCR, then the artists that
//! OCR implies, then the artwork layout, then a Cardmarket link. Each of those
//! steps is run by a different program, and until now the only record of which
//! card is waiting on which step was somebody's memory. This binary owns the
//! queue: it lists the work in the shape the workers already read
//! (`scripts/western-gpu-ocr.py --csv`), writes the names their OCR implies,
//! marks the cards it could not resolve in
//! `marketplace_card_pipeline_notes` (152), and reports what is still missing.
//!
//! Pokémon only, `item_kind = 'single'` and `product_type = 'card'`; blueprint
//! id = `ct_id`, public id = `card_id = ct_id * 2`. Every command reads, and
//! prints what it decided; only `--apply` writes. Nothing here updates or
//! deletes a row of `marketplace_blueprint_artists` — the table's own triggers
//! spread an artist over the same artwork and onto the search candidates, and
//! duplicating that from the client is how a pipeline gets two answers.
//!
//! The writer URL comes from the environment
//! (`db::WRITER_URL_ENV`), never from argv, and `--apply` refuses a database
//! that is not `pokoin_marketplace` (unless the URL in use came from the test
//! variable). `cargo test -p newset` runs the unit tests only; the integration
//! tests need `NEWSET_TEST_DATABASE_URL` and skip themselves when it is absent.

pub mod args;
pub mod artists;
pub mod csvout;
pub mod db;
pub mod illus;
pub mod nightly;
pub mod notes;
pub mod report;
pub mod worklist;

use std::collections::HashMap;

use args::{Command, Mode};
use db::{Db, NOTES_TABLE};
use notes::Note;

pub const NAME: &str = "pokoin-newset";
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Run one parsed command. The number is the process exit status: `report`
/// returns 1 when a single has neither an artist nor a reason for not having
/// one, every other command returns 0 or an error.
pub async fn run(command: &Command) -> Result<i32, String> {
    match command {
        Command::Help => {
            print!("{}", args::USAGE);
            Ok(0)
        }
        Command::Version => {
            println!("{NAME} {VERSION}");
            Ok(0)
        }
        Command::WorklistOcr {
            mode,
            out,
            sets,
            limit,
            apply,
        } => run_worklist_ocr(*mode, out, sets, *limit, *apply).await,
        Command::WorklistLayout { out, sets, limit } => {
            let mut db = Db::open().await?;
            let ids = worklist::layout(&mut db, sets, *limit).await?;
            let lines: Vec<String> = ids.iter().map(|id| format!("{id}\n")).collect();
            worklist::write_out(out, &lines)?;
            println!(
                "newset worklist-layout: cards={} mode=layout out={} apply=false",
                ids.len(),
                out.display()
            );
            Ok(0)
        }
        Command::Artists {
            jsonl,
            from_table,
            sets,
            limit,
            apply,
        } => run_artists(jsonl, *from_table, sets, *limit, *apply).await,
        Command::Report { sets, since, json } => run_report(sets, *since, *json).await,
        Command::Nightly {
            run_root,
            repo,
            python,
            device,
            limit,
            apply,
            skip_layout,
        } => {
            let options = nightly::Options {
                run_root: run_root.clone(),
                repo: repo.clone(),
                python: python.clone(),
                device: device.clone(),
                limit: *limit,
                apply: *apply,
                skip_layout: *skip_layout,
            };
            nightly::run(&options).await
        }
    }
}

async fn run_worklist_ocr(
    mode: Mode,
    out: &std::path::Path,
    sets: &[String],
    limit: Option<i64>,
    apply: bool,
) -> Result<i32, String> {
    let mut db = Db::open().await?;
    if apply {
        db.require_writable().await?;
        db.require_notes_table()?;
    }
    let list = worklist::ocr(&mut db, mode, sets, limit).await?;
    let lines: Vec<String> = list.rows.iter().map(worklist::csv_line).collect();
    worklist::write_out(out, &lines)?;
    let pending: Vec<Note> = list
        .no_picture
        .iter()
        .map(|card| Note {
            blueprint_id: card.ct_id,
            facet: notes::FACET_OCR,
            reason: notes::REASON_NO_PICTURE,
            detail: format!("{} {}", card.name, card.num).trim().to_string(),
        })
        .collect();
    for note in &pending {
        println!(
            "{} {} {}/{} {}",
            if apply { "note" } else { "would note" },
            note.blueprint_id,
            note.facet,
            note.reason,
            notes::detail(&note.detail)
        );
    }
    let table = db.t(NOTES_TABLE);
    let written = if apply && !pending.is_empty() {
        notes::write(&mut db, &table, &pending).await?
    } else {
        0
    };
    // A `no_picture` note is only true while the blueprint has no scan.
    let obsolete = if apply {
        worklist::clear_obsolete_notes(&mut db).await?
    } else {
        0
    };
    println!(
        "newset worklist-ocr: mode={} singles={} written_file={} no_picture={} notes={} picture_notes_cleared={} out={} apply={}",
        mode.name(),
        list.rows.len(),
        lines.len(),
        pending.len(),
        written,
        obsolete,
        out.display(),
        apply
    );
    Ok(0)
}

async fn run_artists(
    files: &[std::path::PathBuf],
    from_table: bool,
    sets: &[String],
    limit: Option<i64>,
    apply: bool,
) -> Result<i32, String> {
    let mut texts: HashMap<i64, artists::OcrText> = HashMap::new();
    for path in files {
        for (ct_id, text) in artists::jsonl_records(path)? {
            artists::merge(&mut texts, ct_id, text);
        }
    }
    let mut db = Db::open().await?;
    if apply {
        db.require_writable().await?;
        db.require_notes_table()?;
    }
    let plan = artists::plan(&mut db, &mut texts, sets, None, limit, from_table).await?;
    let mut refreshed = 0u8;
    if apply {
        let mut echo = artists::Echo::default();
        let inserted = artists::apply(&mut db, &plan, &mut echo).await?;
        refreshed = artists::refresh_counts(&mut db, inserted, &mut echo).await?;
    } else {
        plan.print_would_write();
    }
    println!(
        "newset artists: {} refresh={refreshed}",
        plan.summary(apply)
    );
    Ok(0)
}

async fn run_report(sets: &[String], since: chrono::NaiveDate, json: bool) -> Result<i32, String> {
    let mut db = Db::open().await?;
    let rows = report::run(&mut db, sets, since).await?;
    let blocking = report::blocking_total(&rows);
    let code = report::exit_code(blocking);
    if json {
        print!("{}", report::json(&rows, since));
    } else {
        print!("{}", report::table(&rows));
        println!(
            "newset report: since={since} sets={} singles={} without_artist={} unnoted={} blocking={} exit={code}",
            rows.len(),
            rows.iter().map(|row| row.singles).sum::<i64>(),
            rows.iter().map(|row| row.without_artist).sum::<i64>(),
            rows.iter().map(|row| row.unnoted).sum::<i64>(),
            blocking
        );
    }
    Ok(code)
}
