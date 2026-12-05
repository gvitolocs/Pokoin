//! Nightly run folders (`/home/nez/data/pokoin-catalog-refresh/daily/<UTC date>/`)
//! and the game targets and books inside them.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use chrono::{Datelike, NaiveDate};
use serde_json::{json, Value};

use crate::engine::Day;

pub fn day_of(date: NaiveDate) -> Day {
    date.num_days_from_ce()
}

pub fn date_of(day: Day) -> NaiveDate {
    NaiveDate::from_num_days_from_ce_opt(day).unwrap_or(NaiveDate::MIN)
}

pub fn parse_date(text: &str) -> Result<NaiveDate, String> {
    NaiveDate::parse_from_str(text.trim(), "%Y-%m-%d")
        .map_err(|_| format!("{text:?} is not a YYYY-MM-DD date"))
}

/// One night's folder, and what the dump that wrote it said about itself.
#[derive(Clone, Debug)]
pub struct RunDir {
    pub day: Day,
    pub path: PathBuf,
    pub dump: DumpStatus,
    /// Expansions per game in this night's `_expansions-all.json`, the list the dump
    /// worked from. Empty when the folder has no such file.
    pub game_expansions: BTreeMap<i64, usize>,
}

/// `listing-dump-status.json`, written by both dumpers as they go. A dump killed
/// part-way — the nightly one runs out of memory — leaves the file without
/// `finishedAt`, which is the only trace it has of itself.
///
/// Every field but `errors` describes the whole run, all games together, so on a night
/// whose folder says how many expansions this game has (`RunDir::game_expansions`) the
/// file decides nothing: the game's own book is the better evidence. It is read where
/// that count is missing, and nowhere else.
#[derive(Clone, Debug, Default)]
pub struct DumpStatus {
    /// The file was there and named at least one of the fields below. An absent file, an
    /// empty one and an object with none of them say nothing about the night, which is
    /// then judged on its book count alone.
    pub known: bool,
    /// The file was there but did not parse: a dump rewrites it inside its own loop, so a
    /// truncated file is a crash of the writer, not a verdict on the night. One warning
    /// line per night says so, and the counts decide.
    pub unreadable: bool,
    /// `finishedAt`.
    pub finished: bool,
    /// `stoppedAtDeadline`, `abandonedExpansionId` or `blocked`.
    pub stopped: bool,
    /// `completed`: expansion books stored, every game.
    pub completed: u64,
    /// `totalExpansions`: the ones it meant to store.
    pub total: u64,
    /// `errors[]` grouped: the expansions each game's dump admits it failed.
    pub errors: BTreeMap<i64, BTreeSet<i64>>,
}

impl DumpStatus {
    /// The expansions this game's dump failed, which are the books to leave out. A
    /// failure the file does not attribute to a game counts here too: CardTrader game
    /// ids start at one, so bucket `0` could be this game's.
    pub fn failed(&self, game_id: i64) -> BTreeSet<i64> {
        let unattributed = self.errors.get(&0);
        match (self.errors.get(&game_id), unattributed) {
            (None, None) => BTreeSet::new(),
            (None, Some(odd)) => odd.clone(),
            (Some(own), None) => own.clone(),
            (Some(own), Some(odd)) => own.union(odd).copied().collect(),
        }
    }

    /// The dump did not finish the book it started. Only a status file that names one of
    /// the run-wide fields can say so: an old night dumped before the file was written, a
    /// file that did not parse, and an object that names none of them are all silent, and
    /// the night is judged on its book counts.
    pub fn interrupted(&self) -> bool {
        self.known && (!self.finished || self.stopped || self.completed < self.total)
    }
}

impl RunDir {
    pub fn books_dir(&self) -> PathBuf {
        self.path.join("listing-books")
    }

    /// Every book file in the folder as `(game id, expansion id, path)`, the books the dump
    /// admitted failing included. `<game>-<expansion>.ctb`, or `.json.gz` for a night whose
    /// book was never converted; a name whose expansion token is not a number is not a book.
    fn book_files(&self) -> Result<Vec<(i64, i64, PathBuf)>, String> {
        let dir = self.books_dir();
        let mut files = Vec::new();
        for entry in
            std::fs::read_dir(&dir).map_err(|error| format!("{}: {error}", dir.display()))?
        {
            let path = entry
                .map_err(|error| format!("{}: {error}", dir.display()))?
                .path();
            let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            let Some((game, rest)) = name.split_once('-') else {
                continue;
            };
            let Ok(game_id) = game.parse::<i64>() else {
                continue;
            };
            let stem = rest
                .strip_suffix(".ctb")
                .or_else(|| rest.strip_suffix(".json.gz"));
            let Some(expansion) = stem.and_then(|stem| stem.parse::<i64>().ok()) else {
                continue;
            };
            files.push((game_id, expansion, path));
        }
        files.sort();
        Ok(files)
    }

    /// `(expansion id, path)` of this game's books, expansion order.
    pub fn game_books(&self, game_id: i64) -> Result<Vec<(i64, PathBuf)>, String> {
        let skip = self.dump.failed(game_id);
        let mut books: Vec<(i64, PathBuf)> = self
            .book_files()?
            .into_iter()
            .filter(|(game, expansion, _)| *game == game_id && !skip.contains(expansion))
            .map(|(_, expansion, path)| (expansion, path))
            .collect();
        books.dedup_by_key(|(expansion, _)| *expansion);
        Ok(books)
    }

    /// The expansions this folder holds a book for, the ones whose dump failed and whose book
    /// will not decode included. `run_game` hands it to `NightBooks::book_expansions`, which is
    /// what a partial night's rewrite is scoped to and what the fallback denominator counts.
    pub fn game_book_expansions(&self, game_id: i64) -> BTreeSet<i64> {
        let Ok(files) = self.book_files() else {
            return BTreeSet::new();
        };
        files
            .into_iter()
            .filter(|(game, _, _)| *game == game_id)
            .map(|(_, expansion, _)| expansion)
            .collect()
    }
}

/// How much of a game's expansions a night has to have to be judged complete. A dump
/// that stopped early loses whole expansions, so a fifth of the book is unmistakable;
/// the margin is there for the nights a new expansion landed on.
pub const COMPLETE_SHARE: f64 = 0.9;

/// The count half of the rule, in one place: does `books` fall short of the denominator?
/// [`NightBooks::partial`] judges a night with it, and the replay asks it after every decoded
/// book to know whether that night still needs a blueprint list remembered for it.
pub fn book_is_short(books: usize, denominator: f64) -> bool {
    denominator > 0.0 && (books as f64) < COMPLETE_SHARE * denominator
}

/// One night's evidence for one game, as the replay of it left it.
#[derive(Clone, Debug)]
pub struct NightBooks {
    pub day: Day,
    pub game: i64,
    /// This game's expansion books that decoded, so the expansions the night observed.
    pub books: usize,
    /// This game's books that were there and did not decode.
    pub failed: usize,
    /// The game's expansion count in this night's `_expansions-all.json`, when the
    /// folder has one: the denominator the dump itself worked to.
    pub expansions: Option<usize>,
    /// The expansions this night's folder holds a book for, decoded or not — the ids of
    /// `RunDir::game_book_expansions`. A partial night rewrites every blueprint of each of
    /// them (`run::write_plan`), and they are what the fallback denominator counts. Empty in
    /// a fixture that names none, where the count stands in for the list.
    pub book_expansions: BTreeSet<i64>,
    pub dump: DumpStatus,
}

/// The ids of the expansions a night has books for, so a window can be measured by the
/// expansions it saw rather than by a count. A night that names none is measured by its own
/// `books`, which is the same set when nights differ only in size.
fn night_ids(night: &NightBooks) -> BTreeSet<i64> {
    if !night.book_expansions.is_empty() {
        return night.book_expansions.clone();
    }
    (1..=night.books as i64).collect()
}

impl NightBooks {
    /// Why this night cannot be judged whole, `None` when it can. `reference` is the
    /// window's own estimate of a complete night's book count, used only when the folder
    /// does not name this game's expansion count.
    fn partial(&self, reference: Option<f64>) -> Option<String> {
        if self.books == 0 {
            return Some("no book for this game".to_string());
        }
        // The game's own evidence wins. Completeness is per game: a book that covers this
        // game's expansions is a complete night for it whatever the rest of the run's dump
        // managed, and `completed`/`totalExpansions` count every game in the run. One
        // Bridge timeout on a Magic expansion, or a deadline stop after Pokémon finished,
        // cannot condemn a whole Pokémon book.
        if let Some(total) = self.expansions {
            return short_by(self.books, total as f64);
        }
        // Without that count the hole in a book is invisible to the arithmetic — the night
        // looks exactly as large as a night that simply has fewer expansions — so the
        // dump's own admission and the window's estimate are all there is to judge by.
        if self.failed > 0 {
            return Some(format!("{} books did not decode", self.failed));
        }
        if !self.dump.failed(self.game).is_empty() {
            return Some(format!(
                "the dump failed {} of this game's expansions",
                self.dump.failed(self.game).len()
            ));
        }
        if self.dump.interrupted() {
            return Some(if self.dump.stopped {
                "the dump stopped at its deadline".to_string()
            } else if !self.dump.finished {
                "the dump never reported finishing".to_string()
            } else {
                format!(
                    "the dump ended after {} of {} expansions",
                    self.dump.completed, self.dump.total
                )
            });
        }
        short_by(self.books, reference?)
    }
}

/// The reason a book of `books` is short of a denominator, `None` when it is not.
fn short_by(books: usize, denominator: f64) -> Option<String> {
    book_is_short(books, denominator).then(|| {
        format!(
            "{books} of {denominator:.0} expansions, below {:.0}% of it",
            COMPLETE_SHARE * 100.0
        )
    })
}

/// The nights whose book covers the game's expansions: `books >= COMPLETE_SHARE *
/// expansions`, `expansions` being this game's count in the night's own folder, or the
/// window's [`book_reference`] where the folder does not name it. An expansion missing
/// from the book — one the dump failed, or one whose file did not decode — is simply not
/// observed there, so its listings carry over to the next night that has it rather than
/// condemning this one.
///
/// A night left out of the result is not left unwritten: the replay replaces the rows of
/// the expansions it did hold and touches nothing else, which is what keeps a fifth of a
/// catalog from being read as a sell-out. See `run::write_plan`.
pub fn complete_nights(nights: &[NightBooks]) -> BTreeSet<Day> {
    let reference = book_reference(nights);
    nights
        .iter()
        .filter(|night| night.partial(reference).is_none())
        .map(|night| night.day)
        .collect()
}

/// The nights that are not complete, with what each held and why, so the report before a
/// write can list them per database. `observed` is the expansions whose book the night
/// fed the engine, `missing` the ones its own denominator counts that it did not.
pub fn partial_nights(nights: &[NightBooks]) -> Vec<Value> {
    let reference = book_reference(nights);
    nights
        .iter()
        .filter_map(|night| {
            night.partial(reference).map(|why| {
                json!({
                    "day": date_of(night.day).to_string(),
                    "books": night.books,
                    "expansions": night.expansions,
                    "observed": night.books,
                    "missing": night
                        .expansions
                        .map(|total| total.saturating_sub(night.books)),
                    "why": why,
                })
            })
        })
        .collect()
}

/// The window's estimate of a complete night's book count: see [`complete_nights`]. Only
/// used when no night in it names this game's expansion count, so nothing outside the window
/// itself says how big the catalog is.
///
/// It is the number of *distinct* expansions the window holds a book for on any night. A
/// measure taken from the counts instead — the fullest night, the median, the counts that agree
/// — cannot tell a dump that died from a catalog that is simply smaller, and every candidate
/// that fixes one of those breaks the other: the fullest night condemns a window whose catalog
/// grew mid-window, the median condemns a window that has been dying longer than it is long.
/// Ids can: an expansion no night of the window ever had a book for is not a hole in any of
/// them, and one that some nights have is measured where it is missing.
///
/// One night that holds books the rest never had therefore raises the bar for all of them, and
/// fifteen nights of 863 beside one night of 963 are fifteen partial nights. That is intended.
/// Calling a night partial costs it the reach of its write, not the write: it is still rewritten
/// for every expansion it observed (`run::write_plan`), while calling a short night complete
/// deletes a whole day and prices it from a part of the catalog.
pub fn book_reference(nights: &[NightBooks]) -> Option<f64> {
    let ids: BTreeSet<i64> = nights
        .iter()
        .filter(|night| night.books > 0)
        .flat_map(night_ids)
        .collect();
    (!ids.is_empty()).then_some(ids.len() as f64)
}

/// Run folders between `from` and `to` (inclusive) that hold listing books.
pub fn discover(root: &Path, from: Option<Day>, to: Option<Day>) -> Result<Vec<RunDir>, String> {
    let mut runs = Vec::new();
    for entry in std::fs::read_dir(root).map_err(|error| format!("{}: {error}", root.display()))? {
        let path = entry
            .map_err(|error| format!("{}: {error}", root.display()))?
            .path();
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        let Ok(date) = parse_date(name) else { continue };
        let day = day_of(date);
        if from.is_some_and(|from| day < from) || to.is_some_and(|to| day > to) {
            continue;
        }
        if !path.join("listing-books").is_dir() {
            continue;
        }
        let dump = read_dump_status(&path.join("listing-dump-status.json"));
        let game_expansions = read_expansion_counts(&path.join("_expansions-all.json"));
        runs.push(RunDir {
            day,
            path,
            dump,
            game_expansions,
        });
    }
    runs.sort_by_key(|run| run.day);
    Ok(runs)
}

/// `listing-dump-status.json`. A file that is not there, and one that names none of the
/// fields the reader knows, say nothing: `known` stays false and the night is judged on
/// its book count. A file that is there and does not parse is the writer's crash, not the
/// book's — the dumpers rewrite the file inside their own loop, so a truncated one is a
/// real shape — and it says so once per night before leaving the counts to decide.
fn read_dump_status(path: &Path) -> DumpStatus {
    let Ok(text) = std::fs::read_to_string(path) else {
        return DumpStatus::default();
    };
    let status = decode_dump_status(&text);
    if status.unreadable {
        eprintln!(
            "pokoin-cardtrader-sold: {} is present but unreadable: the night is judged on its book counts",
            path.display()
        );
    }
    status
}

/// The keys [`read_dump_status`] reads, so an object with none of them can be told from one
/// that says the dump did not finish.
const STATUS_KEYS: [&str; 7] = [
    "finishedAt",
    "stoppedAtDeadline",
    "abandonedExpansionId",
    "blocked",
    "completed",
    "totalExpansions",
    "errors",
];

/// The same file from its text: unparsable, or not an object, is `unreadable`; an object
/// naming none of [`STATUS_KEYS`] is no verdict; anything else is read.
fn decode_dump_status(text: &str) -> DumpStatus {
    let Ok(Value::Object(status)) = serde_json::from_str::<Value>(text) else {
        return DumpStatus {
            unreadable: true,
            ..DumpStatus::default()
        };
    };
    let num = |key: &str| status.get(key).and_then(json_u64).unwrap_or(0);
    let mut errors: BTreeMap<i64, BTreeSet<i64>> = BTreeMap::new();
    for error in status
        .get("errors")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let (Some(expansion), game) = (
            error.get("expansionId").and_then(json_i64),
            error.get("gameId").and_then(json_i64).unwrap_or(0),
        ) else {
            continue;
        };
        errors.entry(game).or_default().insert(expansion);
    }
    DumpStatus {
        known: STATUS_KEYS.iter().any(|key| status.contains_key(*key)),
        unreadable: false,
        finished: status.contains_key("finishedAt"),
        stopped: status.contains_key("stoppedAtDeadline")
            || status.contains_key("abandonedExpansionId")
            || status.contains_key("blocked"),
        completed: num("completed"),
        total: num("totalExpansions"),
        errors,
    }
}

/// Expansions per game in `_expansions-all.json`, the list the dump built its books
/// from. An empty map when the folder has no such file: the night is then judged
/// against the window instead.
fn read_expansion_counts(path: &Path) -> BTreeMap<i64, usize> {
    let mut counts = BTreeMap::new();
    let Value::Array(expansions) = read_json(path).unwrap_or(Value::Null) else {
        return counts;
    };
    for expansion in expansions {
        if let Some(game) = expansion.get("game_id").and_then(json_i64) {
            *counts.entry(game).or_default() += 1;
        }
    }
    counts
}

fn json_u64(value: &Value) -> Option<u64> {
    json_i64(value).and_then(|value| u64::try_from(value).ok())
}

/// A decoded book (`.ctb` with the night's `sellers.jsonl`, or `.json.gz`).
pub fn read_book(path: &Path, sellers: Option<&ctbook::Sellers>) -> Result<Value, String> {
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("");
    if name.ends_with(".json.gz") || name.ends_with(".json") {
        return ctbook::read_json_book(path).map_err(|error| error.to_string());
    }
    let bytes = std::fs::read(path).map_err(|error| format!("{}: {error}", path.display()))?;
    let header = ctbook::read_header(&bytes).map_err(|error| error.to_string())?;
    if header.needs_sellers {
        let sellers =
            sellers.ok_or_else(|| format!("{} needs {}", path.display(), ctbook::SELLERS_FILE))?;
        ctbook::read_with_sellers(&bytes, sellers).map_err(|error| error.to_string())
    } else {
        ctbook::read(&bytes).map_err(|error| error.to_string())
    }
}

/// CardTrader's game id for Pokémon: the one database whose sold graph the Oracle SQL job
/// also writes, whose listings name their printing by expansion nationality, and whose
/// `reverse` column means a reverse holo only.
pub const POKEMON_GAME_ID: i64 = 5;

/// A game the daily job dumps (`<db>-target.json`).
#[derive(Clone, Debug)]
pub struct Game {
    pub slug: String,
    pub game_id: i64,
    pub database: String,
}

impl Game {
    pub fn is_pokemon(&self) -> bool {
        self.game_id == POKEMON_GAME_ID
    }
}

pub fn load_targets(run: &Path) -> Result<Vec<Game>, String> {
    let mut games = Vec::new();
    for entry in std::fs::read_dir(run).map_err(|error| format!("{}: {error}", run.display()))? {
        let path = entry
            .map_err(|error| format!("{}: {error}", run.display()))?
            .path();
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        if !name.ends_with("-target.json") {
            continue;
        }
        let value = read_json(&path)?;
        let game_id = value
            .get("cardtraderGameId")
            .and_then(json_i64)
            .ok_or_else(|| format!("{name}: missing cardtraderGameId"))?;
        let schema = value.get("schema").and_then(Value::as_str).unwrap_or("");
        let (slug, database) = if game_id == POKEMON_GAME_ID {
            ("pokemon".to_string(), "pokoin_marketplace".to_string())
        } else {
            let slug = value
                .get("game")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            (
                slug,
                format!(
                    "pokoin_{}",
                    schema.strip_prefix("marketplace_").unwrap_or(schema)
                ),
            )
        };
        if slug.is_empty() || !is_ident(&database) {
            return Err(format!("{name}: bad game slug or database"));
        }
        games.push(Game {
            slug,
            game_id,
            database,
        });
    }
    games.sort_by_key(|game| game.game_id);
    Ok(games)
}

pub fn is_ident(value: &str) -> bool {
    let mut chars = value.chars();
    matches!(chars.next(), Some(first) if first.is_ascii_alphabetic() || first == '_')
        && chars.all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
}

pub fn read_json(path: &Path) -> Result<Value, String> {
    let text =
        std::fs::read_to_string(path).map_err(|error| format!("{}: {error}", path.display()))?;
    serde_json::from_str(&text).map_err(|error| format!("{}: {error}", path.display()))
}

pub fn json_i64(value: &Value) -> Option<i64> {
    value
        .as_i64()
        .or_else(|| value.as_str().and_then(|text| text.trim().parse().ok()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn night(day: Day, books: usize) -> NightBooks {
        NightBooks {
            day,
            game: POKEMON_GAME_ID,
            books,
            failed: 0,
            expansions: None,
            // The fixture counts without naming ids, so the nights of a window nest: the
            // smaller night is always a subset of the bigger one, which is what the fallback
            // measures.
            book_expansions: (1..=books as i64).collect(),
            dump: DumpStatus::default(),
        }
    }

    /// A night whose books are these exact expansion ids, so a window can be measured against
    /// ids that overlap without nesting.
    fn night_at(day: Day, ids: &[i64]) -> NightBooks {
        NightBooks {
            book_expansions: ids.iter().copied().collect(),
            books: ids.len(),
            ..night(day, ids.len())
        }
    }

    fn dump(day: Day, books: usize, status: DumpStatus) -> NightBooks {
        NightBooks {
            dump: status,
            ..night(day, books)
        }
    }

    fn finished() -> DumpStatus {
        DumpStatus {
            known: true,
            finished: true,
            completed: 900,
            total: 900,
            ..DumpStatus::default()
        }
    }

    fn days(values: &[Day]) -> BTreeSet<Day> {
        values.iter().copied().collect()
    }

    /// The nightly run the lead read off production: the dump was killed on 27-30
    /// November, so four of the six nights hold a fifth of the catalog. The window holds books
    /// for 864 expansions, so that is the bar, and only the two whole nights reach it.
    #[test]
    fn only_the_nights_with_a_whole_book_are_complete() {
        let nights: Vec<NightBooks> = [863usize, 129, 234, 234, 212, 864]
            .iter()
            .enumerate()
            .map(|(index, &books)| night(index as Day + 1, books))
            .collect();
        assert_eq!(book_reference(&nights), Some(864.0));
        assert_eq!(complete_nights(&nights), days(&[1, 6]));
        let partial = partial_nights(&nights);
        assert_eq!(partial.len(), 4);
        assert_eq!(
            partial
                .iter()
                .map(|row| row["books"].as_i64().unwrap_or(0))
                .collect::<Vec<_>>(),
            vec![129, 234, 234, 212]
        );
        for row in &partial {
            let why = row["why"].as_str().unwrap_or("");
            assert!(why.contains("below 90%"), "{why}");
        }
    }

    /// A dump killed part-way leaves its status file without `finishedAt`, which condemns
    /// the night whatever its book looks like: the count alone cannot see which
    /// expansions it never asked for.
    #[test]
    fn a_dump_that_never_reported_finishing_is_not_a_complete_night() {
        let killed = DumpStatus {
            known: true,
            finished: false,
            completed: 612,
            total: 900,
            ..DumpStatus::default()
        };
        let nights = vec![
            night(1, 863),
            dump(2, 860, killed),
            dump(3, 862, finished()),
            night(4, 129),
        ];
        assert_eq!(complete_nights(&nights), days(&[1, 3]));
        let why = partial_nights(&nights)
            .into_iter()
            .find(|row| row["day"] == json!(date_of(2).to_string()))
            .expect("the killed night is reported")["why"]
            .as_str()
            .unwrap_or("")
            .to_string();
        assert_eq!(why, "the dump never reported finishing");
    }

    /// The other two things the status file can say: it stopped at its deadline, or it
    /// admits failing expansions of this game. A failure it cannot attribute to a game
    /// counts against every game, because it might be this one.
    #[test]
    fn a_stopped_or_failing_dump_is_not_a_complete_night() {
        let stopped = DumpStatus {
            stopped: true,
            ..finished()
        };
        let mut pokemon_errors = finished();
        pokemon_errors
            .errors
            .insert(POKEMON_GAME_ID, [70u64 as i64].into_iter().collect());
        let mut mystery_errors = finished();
        mystery_errors
            .errors
            .insert(0, [71i64].into_iter().collect());
        let nights = vec![
            night(1, 863),
            dump(2, 863, stopped),
            dump(3, 863, pokemon_errors),
            dump(4, 863, mystery_errors),
            dump(5, 863, finished()),
        ];
        assert_eq!(complete_nights(&nights), days(&[1, 5]));
    }

    /// A book that was there and did not decode is a hole in the night too.
    #[test]
    fn a_book_that_did_not_decode_is_a_partial_night() {
        let nights = vec![
            night(1, 863),
            NightBooks {
                failed: 4,
                ..night(2, 859)
            },
            night(3, 863),
        ];
        assert_eq!(complete_nights(&nights), days(&[1, 3]));
        assert_eq!(
            partial_nights(&nights)[0]["why"].as_str(),
            Some("4 books did not decode")
        );
    }

    /// The night's own catalog listing is the denominator when the folder has one: a game
    /// with 863 expansions cannot be covered by a 129-book night, even in a window whose
    /// fullest night is also 129.
    #[test]
    fn the_night_expansion_count_wins_over_the_window_estimate() {
        let nights = vec![
            NightBooks {
                expansions: Some(863),
                ..night(1, 129)
            },
            NightBooks {
                expansions: Some(863),
                ..night(2, 800)
            },
            NightBooks {
                expansions: Some(863),
                ..night(3, 777)
            },
        ];
        assert_eq!(complete_nights(&nights), days(&[2, 3]));
        let partials = partial_nights(&nights);
        let why = partials[0]["why"].as_str().unwrap_or("");
        assert!(why.contains("below 90%"), "{why}");
    }

    /// A catalog that grows night after night is not a run of partial nights: 864 against
    /// 820 is 4%, inside the margin the rule gives a new expansion.
    #[test]
    fn a_growing_catalog_stays_complete_night_after_night() {
        let nights: Vec<NightBooks> = [820usize, 830, 840, 850, 860, 864]
            .iter()
            .enumerate()
            .map(|(index, &books)| night(index as Day + 1, books))
            .collect();
        assert_eq!(complete_nights(&nights), days(&[1, 2, 3, 4, 5, 6]));
    }

    /// A window nothing can be judged against — every night as short as the next, because
    /// the dump has been dying for longer than the window — still has to be able to write
    /// something, or the graph stops entirely. The nights nest, so the bar is the widest of
    /// them; each of the others is 98% or more of it, which is inside the margin.
    #[test]
    fn a_window_of_equal_nights_is_judged_by_its_own_size() {
        let nights = vec![night(1, 129), night(2, 130), night(3, 128)];
        assert_eq!(book_reference(&nights), Some(130.0));
        assert_eq!(complete_nights(&nights), days(&[1, 2, 3]));
    }

    /// A night with no book for this game at all is not a partial book; it is nothing, and
    /// `write_plan` already keeps it out of the roll.
    #[test]
    fn a_night_without_a_book_is_not_complete() {
        let nights = vec![night(1, 863), night(2, 0), night(3, 863)];
        assert_eq!(complete_nights(&nights), days(&[1, 3]));
        assert_eq!(
            partial_nights(&nights)[0]["why"].as_str(),
            Some("no book for this game")
        );
    }

    /// A night whose folder names the game's expansion count is judged by that count and
    /// nothing else: `completed`/`totalExpansions` are the whole run, all games together, and
    /// one Bridge timeout or a deadline stop after Pokémon finished says nothing about whether
    /// this game's book is there.
    #[test]
    fn the_game_s_own_book_beats_the_run_wide_status() {
        let other_game = DumpStatus {
            known: true,
            finished: true,
            completed: 899,
            total: 900,
            errors: [(7i64, [41i64].into_iter().collect())]
                .into_iter()
                .collect(),
            ..DumpStatus::default()
        };
        // The run did not finish, and it admits failing an expansion of another game.
        assert!(other_game.interrupted(), "the status says the run stopped");
        let nights = vec![NightBooks {
            expansions: Some(863),
            dump: other_game,
            ..night(1, 863)
        }];
        assert_eq!(complete_nights(&nights), days(&[1]));
        assert!(partial_nights(&nights).is_empty());
        // A status file that names a stop does the same: the folder is the better evidence.
        let stopped = DumpStatus {
            known: true,
            finished: true,
            stopped: true,
            completed: 900,
            total: 900,
            ..DumpStatus::default()
        };
        let nights = vec![NightBooks {
            expansions: Some(863),
            dump: stopped,
            ..night(1, 863)
        }];
        assert_eq!(complete_nights(&nights), days(&[1]));
    }

    /// An expansion whose book did not decode is not observed on that night. It is not a
    /// verdict on the night either, so long as the rest of the book is there: 862 of 863 is
    /// 99.9% of the game, and the listings of the one expansion that did not decode carry
    /// over to the next night that has them.
    #[test]
    fn an_expansion_that_did_not_decode_is_simply_not_observed() {
        let nights = vec![NightBooks {
            failed: 1,
            expansions: Some(863),
            ..night(1, 862)
        }];
        assert_eq!(complete_nights(&nights), days(&[1]));
        assert!(partial_nights(&nights).is_empty());
        // The same night when the dump admitted failing that expansion instead: it is not in
        // the book either, and the book is still 99.9% of the game.
        let admitted = DumpStatus {
            known: true,
            finished: true,
            completed: 863,
            total: 863,
            errors: [(POKEMON_GAME_ID, [777i64].into_iter().collect())]
                .into_iter()
                .collect(),
            ..DumpStatus::default()
        };
        assert!(!admitted.interrupted());
        let nights = vec![NightBooks {
            expansions: Some(863),
            dump: admitted.clone(),
            ..night(1, 862)
        }];
        assert_eq!(complete_nights(&nights), days(&[1]));
        // Without the folder to count against, that admitted failure is the only trace the
        // hole has, and it is the night that is judged — which is what rule 1 takes away.
        let nights = vec![dump(1, 862, admitted)];
        assert!(complete_nights(&nights).is_empty());
        assert!(partial_nights(&nights)[0]["why"]
            .as_str()
            .unwrap_or("")
            .contains("the dump failed"));
    }

    /// The same count the folder cannot see: a fifth of the game is not a night to price the
    /// whole catalog with, and the row says how far it went.
    #[test]
    fn a_short_book_is_partial_against_its_own_folder() {
        let nights = vec![NightBooks {
            expansions: Some(863),
            ..night(1, 129)
        }];
        assert!(complete_nights(&nights).is_empty());
        let partial = partial_nights(&nights);
        assert_eq!(partial.len(), 1);
        assert_eq!(partial[0]["observed"].as_i64(), Some(129));
        assert_eq!(partial[0]["missing"].as_i64(), Some(734));
        assert_eq!(partial[0]["expansions"].as_i64(), Some(863));
        assert!(partial[0]["why"]
            .as_str()
            .unwrap_or("")
            .contains("below 90%"));
        // The line is the share of the folder's own count, not of the window's: 777 of 863
        // reaches 90.03%, 776 does not.
        let reaches = |books| {
            complete_nights(&[NightBooks {
                expansions: Some(863),
                ..night(1, books)
            }])
            .contains(&1)
        };
        assert!(reaches(777));
        assert!(!reaches(776));
    }

    /// The bar is every expansion the window has a book for, so one night that dumped more
    /// than the rest does raise it for all of them: fifteen nights of the same 863 expansions
    /// beside a 963rd night that holds those and 100 more are one complete night and fifteen
    /// partial ones. That is the intended reading — a partial night is still written for every
    /// expansion it observed (`run::write_plan`), so the fifteen lose reach, not their nights,
    /// while a 963 night called partial would be written scoped instead of whole.
    #[test]
    fn a_night_that_outgrows_the_window_judges_the_smaller_nights_partial() {
        let mut nights: Vec<NightBooks> =
            (1..=15).map(|index| night(index, 863)).collect::<Vec<_>>();
        nights.push(night(16, 963));
        assert_eq!(book_reference(&nights), Some(963.0));
        assert_eq!(complete_nights(&nights), days(&[16]));
        let partial = partial_nights(&nights);
        assert_eq!(partial.len(), 15);
        for row in &partial {
            assert_eq!(row["books"].as_i64(), Some(863));
            assert!(
                row["why"].as_str().unwrap_or("").contains("below 90%"),
                "{}",
                row["why"]
            );
        }
    }

    /// Its mirror, and the reason the measure is not a median: four nights agreeing on 234
    /// expansions do not make 234 the size of a catalog the window also has 863 of.
    #[test]
    fn a_count_the_nights_agree_on_is_still_short_of_the_expansions_they_miss() {
        let nights: Vec<NightBooks> = [863usize, 234, 234, 234, 234]
            .iter()
            .enumerate()
            .map(|(index, &books)| night(index as Day + 1, books))
            .collect();
        assert_eq!(book_reference(&nights), Some(863.0));
        assert_eq!(complete_nights(&nights), days(&[1]));
        assert_eq!(partial_nights(&nights).len(), 4);
    }

    /// Distinct ids, not counts: two nights of three books each, holding different expansions,
    /// are a window of six. Neither covers the other's book, so neither is whole, and the same
    /// window measured by count (3 and 3) would call both complete.
    #[test]
    fn a_window_of_different_expansions_is_measured_by_all_of_them() {
        let nights = vec![
            night_at(1, &[1, 2, 3]),
            night_at(2, &[4, 5, 6]),
            night_at(3, &[1, 2, 3, 4, 5, 6]),
        ];
        assert_eq!(book_reference(&nights), Some(6.0));
        assert_eq!(complete_nights(&nights), days(&[3]));
    }

    /// A status file the writer was cut inside of is the writer's crash, not the book's: one
    /// warning line, and the counts decide. Same for an object that names nothing the reader
    /// knows — a `{}` from an aborted run is not an admission of an interrupted dump.
    #[test]
    fn a_status_file_that_does_not_parse_or_names_nothing_says_nothing() {
        let truncated = decode_dump_status("{\"completed\": 612, \"totalExpansions\": 9");
        assert!(truncated.unreadable);
        assert!(!truncated.known);
        assert!(!truncated.interrupted());
        for empty in ["{}", "{\"note\": \"the dumper started\"}"] {
            let status = decode_dump_status(empty);
            assert!(!status.unreadable, "{empty} parsed");
            assert!(!status.known, "{empty} named a known field");
            assert!(!status.interrupted());
        }
        // And a file that does name the run is read, truncated or not.
        let read = decode_dump_status(
            "{\"finishedAt\": \"x\", \"completed\": 900, \"totalExpansions\": 900}",
        );
        assert!(read.known && read.finished && !read.unreadable && !read.interrupted());
    }

    /// The folder is where a per-game denominator comes from, and the status file where the
    /// run-wide fields come from: a night whose file was cut off still names its expansions,
    /// so its book is judged whole if it covers them.
    #[test]
    fn a_folder_names_the_expansions_per_game_and_its_own_broken_status() {
        let root = std::env::temp_dir().join(format!(
            "pokoin-cardtrader-sold-nights-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |since| since.subsec_nanos())
        ));
        let run = root.join("2000-01-02");
        let books = run.join("listing-books");
        if std::fs::create_dir_all(&books).is_err() {
            return; // no writable temp dir to test against
        }
        let write = |path: std::path::PathBuf, text: &str| {
            let _ = std::fs::write(path, text);
        };
        // `discover` only asks that the book directory be there.
        write(books.join("5-sv1.ctb"), "");
        write(
            run.join("_expansions-all.json"),
            "[{\"id\":1,\"game_id\":5},{\"id\":2,\"game_id\":5},{\"id\":3,\"game_id\":7}]",
        );
        write(
            run.join("listing-dump-status.json"),
            "{\"completed\": 400, \"tot",
        );
        let runs = discover(&root, None, None).unwrap_or_default();
        let found = runs
            .first()
            .unwrap_or_else(|| panic!("{} was not discovered", run.display()));
        let opened = NaiveDate::from_ymd_opt(2000, 1, 2).expect("the epoch day");
        assert_eq!(found.day, day_of(opened));
        assert_eq!(found.game_expansions.get(&5).copied(), Some(2));
        assert_eq!(found.game_expansions.get(&7).copied(), Some(1));
        assert!(found.dump.unreadable);
        assert!(!found.dump.interrupted());
        let _ = std::fs::remove_dir_all(&root);
    }
}
