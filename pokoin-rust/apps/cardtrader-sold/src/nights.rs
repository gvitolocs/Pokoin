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
#[derive(Clone, Debug, Default)]
pub struct DumpStatus {
    /// The file was there. An absent one says nothing about the night.
    pub known: bool,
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

    /// The dump did not finish the book it started. Only a file that exists can say
    /// so: an old night dumped before the status file was written is not condemned
    /// for it, and its book count is judged on its own.
    pub fn interrupted(&self) -> bool {
        self.known && (!self.finished || self.stopped || self.completed < self.total)
    }
}

impl RunDir {
    pub fn books_dir(&self) -> PathBuf {
        self.path.join("listing-books")
    }

    /// `(expansion id, path)` of this game's books, expansion order.
    pub fn game_books(&self, game_id: i64) -> Result<Vec<(i64, PathBuf)>, String> {
        let dir = self.books_dir();
        let prefix = format!("{game_id}-");
        let skip = self.dump.failed(game_id);
        let mut books = Vec::new();
        for entry in
            std::fs::read_dir(&dir).map_err(|error| format!("{}: {error}", dir.display()))?
        {
            let path = entry
                .map_err(|error| format!("{}: {error}", dir.display()))?
                .path();
            let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            let Some(rest) = name.strip_prefix(&prefix) else {
                continue;
            };
            let stem = rest
                .strip_suffix(".ctb")
                .or_else(|| rest.strip_suffix(".json.gz"));
            let Some(expansion) = stem.and_then(|stem| stem.parse::<i64>().ok()) else {
                continue;
            };
            if !skip.contains(&expansion) {
                books.push((expansion, path));
            }
        }
        books.sort();
        books.dedup_by_key(|(expansion, _)| *expansion);
        Ok(books)
    }
}

/// How much of a game's expansions a night has to have to be judged complete. A dump
/// that stopped early loses whole expansions, so a fifth of the book is unmistakable;
/// the margin is there for the nights a new expansion landed on.
pub const COMPLETE_SHARE: f64 = 0.9;

/// One night's evidence for one game, as the replay of it left it.
#[derive(Clone, Debug)]
pub struct NightBooks {
    pub day: Day,
    pub game: i64,
    /// This game's expansion books that decoded.
    pub books: usize,
    /// This game's books that were there and did not decode.
    pub failed: usize,
    /// The game's expansion count in this night's `_expansions-all.json`, when the
    /// folder has one: the denominator the dump itself worked to.
    pub expansions: Option<usize>,
    pub dump: DumpStatus,
}

impl NightBooks {
    /// Why this night cannot be judged whole, `None` when it can. `reference` is the
    /// window's own estimate of a complete night's book count.
    fn partial(&self, reference: Option<f64>) -> Option<String> {
        if self.books == 0 {
            return Some("no book for this game".to_string());
        }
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
        // The night's own catalog listing is the better denominator when it has one;
        // the window's is the only estimate when the folder does not.
        let denominator = self.expansions.map(|total| total as f64).or(reference)?;
        if denominator <= 0.0 {
            return None;
        }
        if (self.books as f64) >= COMPLETE_SHARE * denominator {
            return None;
        }
        Some(format!(
            "{} of {:.0} expansions, below {:.0}% of it",
            self.books,
            denominator,
            COMPLETE_SHARE * 100.0
        ))
    }
}

/// The nights whose book covers the game's expansions. A night is complete when its
/// dump finished, none of this game's expansions failed or went undecoded and the
/// book reaches [`COMPLETE_SHARE`] of the game's expansion count — the night's own
/// `_expansions-all.json` where the folder has one, else the window's estimate from
/// [`book_reference`]. A partial night is not in the result: its stored rows stay
/// where they are, because rewriting it would delete the sales of every expansion the
/// dump never reached.
pub fn complete_nights(nights: &[NightBooks]) -> BTreeSet<Day> {
    let reference = book_reference(nights);
    nights
        .iter()
        .filter(|night| night.partial(reference).is_none())
        .map(|night| night.day)
        .collect()
}

/// The nights that are not complete, with the count and the reason for each, so the
/// report before a write can list them per database.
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
                    "why": why,
                })
            })
        })
        .collect()
}

/// The window's estimate of a complete night's book count: see [`complete_nights`].
/// Anchored at the fullest night, then walked down to the median of the nights that
/// reach it. The window's plain median will not do: on the nights the dump is killed
/// the partial nights are the majority, so 863, 129, 234, 234, 212, 864 medians to 234
/// and passes every partial night in it. The fullest dump is the size of a complete
/// one, so this settles on 863.5 and the four short nights fall below 90% of it.
pub fn book_reference(nights: &[NightBooks]) -> Option<f64> {
    let counts: Vec<f64> = nights
        .iter()
        .filter(|night| night.books > 0)
        .map(|night| night.books as f64)
        .collect();
    let mut reference = *counts.iter().max_by(|a, b| a.total_cmp(b))?;
    for _ in 0..=counts.len() {
        let top: Vec<f64> = counts
            .iter()
            .copied()
            .filter(|&books| books >= COMPLETE_SHARE * reference)
            .collect();
        let next = median(&top);
        let settled = (next - reference).abs() < 0.5;
        reference = next;
        if settled {
            break;
        }
    }
    Some(reference)
}

fn median(values: &[f64]) -> f64 {
    let mut sorted = values.to_vec();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    match sorted.len() {
        0 => 0.0,
        odd if odd % 2 == 1 => sorted[odd / 2],
        even => (sorted[even / 2 - 1] + sorted[even / 2]) / 2.0,
    }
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

/// `listing-dump-status.json`: `known` stays false when the file is not there, which
/// is the state of every night dumped before either dumper wrote one.
fn read_dump_status(path: &Path) -> DumpStatus {
    let Ok(status) = read_json(path) else {
        return DumpStatus::default();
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
        known: true,
        finished: status.get("finishedAt").is_some(),
        stopped: status.get("stoppedAtDeadline").is_some()
            || status.get("abandonedExpansionId").is_some()
            || status.get("blocked").is_some(),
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
            dump: DumpStatus::default(),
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
    /// November, so four of the six nights hold a fifth of the catalog. The window's
    /// plain median (234) is inside that fifth, so it is not the measure.
    #[test]
    fn only_the_nights_with_a_whole_book_are_complete() {
        let nights: Vec<NightBooks> = [863usize, 129, 234, 234, 212, 864]
            .iter()
            .enumerate()
            .map(|(index, &books)| night(index as Day + 1, books))
            .collect();
        assert_eq!(book_reference(&nights), Some(863.5));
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
    /// something, or the graph stops entirely.
    #[test]
    fn a_window_of_equal_nights_is_judged_by_its_own_size() {
        let nights = vec![night(1, 129), night(2, 130), night(3, 128)];
        assert_eq!(book_reference(&nights), Some(129.0));
        assert_eq!(complete_nights(&nights), days(&[1, 2, 3]));
    }

    /// A night with no book for this game at all is not a partial book; it is nothing, and
    /// `rewrite_days` already keeps it out of the roll.
    #[test]
    fn a_night_without_a_book_is_not_complete() {
        let nights = vec![night(1, 863), night(2, 0), night(3, 863)];
        assert_eq!(complete_nights(&nights), days(&[1, 3]));
        assert_eq!(
            partial_nights(&nights)[0]["why"].as_str(),
            Some("no book for this game")
        );
    }
}
