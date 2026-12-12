//! Command line: `pokoin-catalogue-fix --database pokoin_<game> --list FILE ...`,
//! hand-rolled like the other one-shot apps in this workspace.
//!
//! The database address is not one of these flags: it comes from the environment
//! and never from argv, so a token that reads like a connection string is refused.

use std::path::{Path, PathBuf};

pub const NAME: &str = "pokoin-catalogue-fix";

pub const USAGE: &str = concat!(
    "usage: pokoin-catalogue-fix --database pokoin_<game> --list FILE \
     [--undo FILE] [--apply]\n",
    "\n",
    "Applies a reviewed <database>-differences.tsv to one game catalogue database:\n",
    "the CardTrader source row, the marketplace_search_candidates row derived from\n",
    "it and the marketplace_card_urls row derived from that, in one transaction per\n",
    "card. A card the list no longer describes is refused and the run goes on.\n",
    "Without --apply nothing is written: the whole run is one read-only transaction.\n",
    "With --apply, --undo is required and its file must not exist yet. Every card's\n",
    "undo lines are on disk before that card is committed, so the file can be used\n",
    "as --list to take the corrections back.\n",
    "Pokémon is not corrected here: its database is the one the nightly owns, and a\n",
    "collector number is not corrected here either.\n",
    "\n",
    "The database address comes only from the environment\n",
    "(MARKETPLACE_WRITER_DATABASE_URL) and never from here.\n",
);

/// The database the nightly owns; `--database` must never name it.
pub const POKEMON_DATABASE: &str = "pokoin_marketplace";
/// What `--database` has to look like, spelled out for the refusal.
pub const DATABASE_SHAPE: &str = "^pokoin_[a-z_]+$";
const DATABASE_PREFIX: &str = "pokoin_";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Command {
    /// The game database to correct, `pokoin_<game>`.
    pub database: String,
    /// The reviewed `<database>-differences.tsv`.
    pub list: PathBuf,
    /// Where the undo lines go; required with `--apply`.
    pub undo: Option<PathBuf>,
    /// True when the run writes.
    pub apply: bool,
}

/// `^pokoin_[a-z_]+$`, checked by hand so the crate needs no regex.
fn database_shape(value: &str) -> bool {
    let Some(rest) = value.strip_prefix(DATABASE_PREFIX) else {
        return false;
    };
    !rest.is_empty() && rest.chars().all(|c| c.is_ascii_lowercase() || c == '_')
}

fn database(value: &str) -> Result<String, String> {
    if !database_shape(value) {
        return Err(format!(
            "--database must match {DATABASE_SHAPE}, not {value}"
        ));
    }
    if value == POKEMON_DATABASE {
        return Err("Pokémon corrections are not supported".to_string());
    }
    Ok(value.to_string())
}

/// `--undo` names a file that is not there yet: overwriting one would destroy the
/// only record of an earlier run.
pub fn undo_target_is_free(path: &Path) -> Result<(), String> {
    if path.exists() {
        return Err(format!(
            "the undo file {} already exists: name a file that is not there yet",
            path.display()
        ));
    }
    Ok(())
}

fn needed<'a>(flag: &str, next: Option<&'a String>) -> Result<&'a str, String> {
    let Some(value) = next.map(String::as_str) else {
        return Err(format!("{flag} needs a value"));
    };
    Ok(value)
}

pub fn parse(argv: Vec<String>) -> Result<Command, String> {
    let (mut database_name, mut list, mut undo, mut apply) = (None, None, None, false);
    let mut words = argv.iter();
    while let Some(word) = words.next() {
        match word.as_str() {
            "--database" => database_name = Some(database(needed(word, words.next())?)?),
            "--list" => list = Some(PathBuf::from(needed(word, words.next())?)),
            "--undo" => undo = Some(PathBuf::from(needed(word, words.next())?)),
            "--apply" => apply = true,
            other => return Err(format!("unknown flag: {other}")),
        }
    }
    let database = database_name.ok_or("--database needs pokoin_<game>")?;
    let list = list.ok_or("--list needs FILE")?;
    if apply {
        let undo = undo.ok_or("--apply needs --undo FILE")?;
        undo_target_is_free(&undo)?;
        return Ok(Command {
            database,
            list,
            undo: Some(undo),
            apply,
        });
    }
    Ok(Command {
        database,
        list,
        undo,
        apply,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A file in the process temp dir, removed when the test ends — also when it
    /// fails, which is what `Drop` is for.
    struct Temporary(PathBuf);

    impl Temporary {
        fn named(suffix: &str) -> Temporary {
            let stamp = format!("{}-{suffix}", std::process::id());
            let name = format!("catalogue-fix-args-{stamp}");
            Temporary(std::env::temp_dir().join(name))
        }

        fn create(&self) -> &Path {
            let written = std::fs::write(&self.0, "");
            written.expect("the temp dir is writable");
            &self.0
        }
    }

    impl Drop for Temporary {
        fn drop(&mut self) {
            std::fs::remove_file(&self.0).ok();
        }
    }

    fn game() -> Vec<String> {
        vec![
            "--database".to_string(),
            "pokoin_one_piece".to_string(),
            "--list".to_string(),
            "pokoin_one_piece-differences.tsv".to_string(),
        ]
    }

    #[test]
    fn a_dry_run_needs_a_database_and_a_list() {
        let command = parse(game()).expect("the command parses");
        assert_eq!(command.database, "pokoin_one_piece");
        assert_eq!(
            command.list,
            PathBuf::from("pokoin_one_piece-differences.tsv")
        );
        assert_eq!(command.undo, None);
        assert!(!command.apply);
        assert!(parse(Vec::new()).is_err(), "no flags at all");
        let mut no_database = game();
        no_database.remove(0);
        no_database.remove(0);
        assert!(parse(no_database).is_err(), "no --database");
        let mut no_list = game();
        no_list.remove(2);
        no_list.remove(2);
        assert!(parse(no_list).is_err(), "no --list");
    }

    #[test]
    fn a_flag_needs_a_value_and_an_unknown_flag_is_refused() {
        let mut bare = vec!["--database".to_string()];
        assert!(parse(bare.clone()).is_err(), "no value");
        bare = game();
        bare.push("--limit".to_string());
        assert!(parse(bare).is_err(), "a flag that is not here");
        let mut trailing = game();
        trailing.push("--undo".to_string());
        assert!(parse(trailing).is_err(), "a flag with no value");
    }

    #[test]
    fn apply_needs_an_undo_file_that_is_not_there_yet() {
        let mut argv = game();
        argv.push("--apply".to_string());
        let error = parse(argv.clone()).expect_err("--apply without --undo");
        assert!(error.contains("--undo"), "{error}");
        let free = Temporary::named("free.tsv");
        argv.push("--undo".to_string());
        argv.push(free.0.to_string_lossy().to_string());
        let command = parse(argv).expect("a file that is not there yet");
        assert!(command.apply);
        assert_eq!(command.undo.as_deref(), Some(free.0.as_path()));
    }

    #[test]
    fn an_undo_file_that_exists_stops_the_run() {
        let taken = Temporary::named("taken.tsv");
        let path = taken.create().to_path_buf();
        let mut argv = game();
        argv.push("--apply".to_string());
        argv.push("--undo".to_string());
        argv.push(path.to_string_lossy().to_string());
        let error = parse(argv).expect_err("the undo file is taken");
        assert!(error.contains("already exists"), "{error}");
    }

    #[test]
    fn the_pokemon_database_is_refused_by_name() {
        let mut argv = game();
        argv[1] = POKEMON_DATABASE.to_string();
        let error = parse(argv).expect_err("pokoin_marketplace");
        assert_eq!(error, "Pokémon corrections are not supported");
    }

    #[test]
    fn a_database_that_is_not_a_game_database_is_refused() {
        for value in [
            "",
            "marketplace",
            "pokoin_",
            "Pokoin_magic",
            "pokoin_magic-shop",
            "pokoin one piece",
            "postgres://user@host/pokoin_one_piece",
        ] {
            let mut argv = game();
            argv[1] = value.to_string();
            assert!(parse(argv).is_err(), "{value} is not a game database");
        }
    }
}
