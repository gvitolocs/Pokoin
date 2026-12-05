//! `pokoin-newset artists`: the OCR half of
//! `scripts/fill-missing-artists-from-ocr-io.js`, with the pokemontcg.io lookup
//! replaced by the rule the brief of change SP-C003 sets — a cleaned credit is
//! accepted when the artist book already trusts that name.
//!
//! Real OCR puts the set code on the line after the credit, so a candidate reads
//! `Kouki Saitou G PARD`, not `Kouki Saitou`. A candidate is therefore matched by
//! its longest token prefix (`match_credit`) against the names the book agrees on
//! [`Known`], and what is written is the KNOWN spelling, not the OCR text.
//!
//! The insert is the JS one: `artist` and `illustrator` both get the name,
//! `normalized_artist` gets the folded form, `source='ocr_illus'`,
//! `source_card_id` is the ct_id (not the public card id), `confidence=0.9`,
//! `match_reason='ocr_illus_3plus'`, and `on conflict (blueprint_id) do nothing`;
//! `raw_metadata` carries the credit that was read and how many tokens of it the
//! match needed.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;

use serde_json::Value;
use sqlx::Row;

use crate::db::Db;
use crate::illus;
use crate::notes::{self, Note};

/// How many rows NOT written by this pipeline a name needs before the tool trusts
/// it: `marketplace_blueprint_artists` rows whose `source` is neither `ocr_illus`
/// (this tool's own output) nor `same_artwork` (CLIP copying a neighbour), so the
/// vote comes from a real credit — CardTrader, OCR of a western scan, pkmncards.
pub const ACCEPT_VOTES: i64 = 3;
/// A one-token prefix — `PLANETA`, `Kouki` — is a whole word of nothing else, so
/// it needs many more votes before it is trusted, and never wins on three.
pub const SOLO_VOTES: i64 = 10;
/// How many leading tokens of a credit a match may consume at most: a name is
/// two or three words, and the fourth is where set codes live.
pub const CREDIT_TOKENS: usize = 4;
/// Rows per transaction, as the JS script chunked them.
pub const CHUNK: usize = 400;
/// `fill-missing-artists-from-ocr-io.js` wrote `0.9` for every OCR fill.
pub const CONFIDENCE: &str = "0.9";
pub const SOURCE: &str = "ocr_illus";
pub const MATCH_REASON: &str = "ocr_illus_3plus";
/// `scripts/fill-missing-artists-from-ocr-io.js:227-231`: the SQL function that
/// denormalizes the artist book onto the card rows. Called once after `--apply`
/// wrote something, never when nothing was written.
pub const REFRESH_FN: &str = "refresh_marketplace_artist_card_counts()";

#[derive(Clone, Debug, Default)]
pub struct OcrText {
    pub text: String,
    pub ok: bool,
}

/// One `ct_id` record as `scripts/western-gpu-ocr.py` writes it. `crop` is read
/// and ignored: a `footer` strip is a normal record here, and the retry pass
/// concatenates the previous text into it, so the longer record is the better
/// one either way.
pub fn jsonl_records(path: &Path) -> Result<Vec<(i64, OcrText)>, String> {
    let raw = std::fs::read_to_string(path)
        .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
    Ok(jsonl_text(&raw))
}

/// One record per line. A blank or broken line is skipped rather than fatal: an
/// OCR run that died mid-file still contributes every row it flushed.
pub fn jsonl_text(raw: &str) -> Vec<(i64, OcrText)> {
    let mut records = Vec::new();
    for line in raw.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let Some(ct_id) = value.get("ct_id").and_then(as_i64) else {
            continue;
        };
        records.push((
            ct_id,
            OcrText {
                text: value
                    .get("text")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                ok: value.get("ok").and_then(Value::as_bool).unwrap_or(false),
            },
        ));
    }
    records
}

/// `Number(row.ct_id)` in the JS reader: a quoted number is still a number.
fn as_i64(value: &Value) -> Option<i64> {
    match value {
        Value::Number(number) => number.as_i64().or_else(|| {
            number
                .as_f64()
                .filter(|value| value.fract() == 0.0)
                .map(|value| value as i64)
        }),
        Value::String(text) => text.trim().parse::<i64>().ok(),
        _ => None,
    }
}

/// Merge one record: `ok` beats not-ok, then the richer text wins, and a tie
/// goes to the newer record (the JS script kept the older one on an exact tie).
pub fn merge(map: &mut HashMap<i64, OcrText>, ct_id: i64, record: OcrText) {
    match map.get(&ct_id) {
        None => {
            map.insert(ct_id, record);
        }
        Some(prev) => {
            let better = (record.ok && !prev.ok)
                || (record.ok == prev.ok
                    && record.text.chars().count() >= prev.text.chars().count());
            if better {
                map.insert(ct_id, record);
            }
        }
    }
}

/// An accepted card: the name to write plus the credit it was read from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Accepted {
    /// The spelling from the artist book, never the OCR text.
    pub artist: String,
    /// The whole cleaned candidate, for `raw_metadata.ocr_credit`.
    pub credit: String,
    /// How many leading tokens of that credit the match consumed.
    pub tokens: usize,
}

/// What the artist step decided for one card.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    Accept(Accepted),
    Note {
        reason: &'static str,
        detail: String,
    },
}

/// The names the artist book already agrees on, keyed by `foldArtistKey`
/// (`market/src/ocr-artists.js:232-239`, ported as [`illus::fold_artist_key`]).
///
/// One key holds the TOTAL votes of every spelling that folds to it — `Kouki
/// Saitou` twice and `Kouki  Saitou` twice is one known name with four votes, not
/// two unknown ones — and the display form is the most frequent spelling, the
/// shorter one on a tie. The vote count decides whether a prefix is trusted at
/// all, and is what keeps a one-token prefix like `Kouki` — the given name of a
/// two-word artist — out.
#[derive(Clone, Debug, Default)]
pub struct Known {
    by_key: HashMap<String, KnownName>,
}

/// Votes for one folded key: the total, and the spelling they came mostly from.
#[derive(Clone, Debug, Default)]
struct KnownName {
    display: String,
    votes: i64,
    top: i64,
}

impl Known {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.by_key.len()
    }

    /// The book is allowed to be empty — a fresh test schema has no votes at all
    /// — and an empty book means every credit is `unknown_name`.
    pub fn is_empty(&self) -> bool {
        self.by_key.is_empty()
    }

    /// Add one spelling and its vote count. A name that folds to nothing (a bare
    /// collector number) is not a name and is not recorded.
    pub fn record(&mut self, display: &str, votes: i64) {
        let display = display.trim();
        let key = illus::fold_artist_key(display);
        if key.is_empty() || display.is_empty() || votes <= 0 {
            return;
        }
        let entry = self.by_key.entry(key).or_default();
        entry.votes += votes;
        if votes > entry.top || (votes == entry.top && display.len() < entry.display.len()) {
            entry.display = display.to_string();
            entry.top = votes;
        }
    }

    /// Total votes behind the key this name folds to.
    pub fn votes(&self, display: &str) -> Option<i64> {
        self.by_key
            .get(&illus::fold_artist_key(display))
            .map(|name| name.votes)
    }
}

/// The accepted rule: `credit` names a known artist when one of its leading token
/// prefixes — the longest first, at most [`CREDIT_TOKENS`] tokens — folds to a
/// known key whose total votes reach [`ACCEPT_VOTES`]; a single-token prefix folds
/// to a word that has to be a name on its own, so it needs [`SOLO_VOTES`].
///
/// The real sample `Kouki Saitou G PARD` is the case the whole-string comparison
/// lost: `G PARD` is the next line of the scan — the expansion code and the
/// collector number — that the credit regex swallowed because it runs to the
/// following blank line. The 2-token prefix is the artist, so the trailing junk
/// costs nothing.
pub fn match_credit(credit: &str, known: &Known) -> Option<(String, usize)> {
    let tokens: Vec<&str> = credit.split_whitespace().collect();
    let take = tokens.len().min(CREDIT_TOKENS);
    for count in (1..=take).rev() {
        let joined = tokens[..count].join(" ");
        let key = illus::fold_artist_key(&joined);
        if key.is_empty() {
            continue;
        }
        let need = if count == 1 { SOLO_VOTES } else { ACCEPT_VOTES };
        if let Some(name) = known.by_key.get(&key).filter(|name| name.votes >= need) {
            return Some((name.display.clone(), count));
        }
    }
    None
}

/// The decision for one card, as a pure function of its OCR text, whether a
/// picture is stored, and the names the artist book agrees on.
///
/// Text wins over the picture: a card that has usable OCR but no stored picture
/// now still gets its artist, and `no_picture` is left for the cards that can
/// never be read at all.
pub fn decide(record: Option<&OcrText>, has_picture: bool, known: &Known) -> Outcome {
    let text = record.map(|record| record.text.trim()).unwrap_or("");
    if !text.is_empty() {
        let names = illus::parse_ocr_artists(text);
        for name in &names {
            if let Some((artist, tokens)) = match_credit(name, known) {
                return Outcome::Accept(Accepted {
                    artist,
                    credit: name.clone(),
                    tokens,
                });
            }
        }
        if names.is_empty() {
            // No credit token, or one whose every part cleaned away: the JS
            // script counted both as `ocrNoIllus`.
            return Outcome::Note {
                reason: notes::REASON_NO_ILLUS_LINE,
                detail: notes::detail(text),
            };
        }
        return Outcome::Note {
            reason: notes::REASON_UNKNOWN_NAME,
            detail: notes::detail(&names[0]),
        };
    }
    if has_picture {
        return Outcome::Note {
            reason: notes::REASON_NO_OCR,
            detail: if record.is_some() {
                "empty text".to_string()
            } else {
                "no record".to_string()
            },
        };
    }
    Outcome::Note {
        reason: notes::REASON_NO_PICTURE,
        detail: String::new(),
    }
}

/// `merged` names for the tests: the credits a card offered, as one line.
pub fn offered_names(record: Option<&OcrText>) -> Vec<String> {
    let text = record.map(|record| record.text.as_str()).unwrap_or("");
    illus::parse_ocr_artists(text)
}

#[derive(Debug, Default)]
pub struct Plan {
    pub candidates: usize,
    pub accepted: Vec<(i64, Accepted)>,
    pub notes: Vec<Note>,
    pub by_reason: BTreeMap<&'static str, usize>,
    pub stale_notes: i64,
}

impl Plan {
    /// The rows `--apply` would put in the database, one line each: an insert,
    /// a note, or a note that the next run removes. Lines rather than prints, so a
    /// caller that keeps a log of its own can file the same text it shows the terminal.
    pub fn would_write_lines(&self) -> Vec<String> {
        let mut lines = Vec::with_capacity(self.accepted.len() + self.notes.len() + 1);
        for (ct_id, hit) in &self.accepted {
            lines.push(format!(
                "would insert {ct_id} artist={} tokens={} credit={}",
                hit.artist, hit.tokens, hit.credit
            ));
        }
        for note in &self.notes {
            lines.push(format!(
                "would note {} {}/{} {}",
                note.blueprint_id, note.facet, note.reason, note.detail
            ));
        }
        if self.stale_notes > 0 {
            lines.push(format!("would clear {} artist notes", self.stale_notes));
        }
        lines
    }

    pub fn print_would_write(&self) {
        for line in self.would_write_lines() {
            println!("{line}");
        }
    }

    pub fn summary(&self, apply: bool) -> String {
        let mut keys = vec![
            format!("candidates={}", self.candidates),
            format!("accepted={}", self.accepted.len()),
            format!("noted={}", self.notes.len()),
            format!("stale_notes={}", self.stale_notes),
        ];
        for (reason, count) in &self.by_reason {
            keys.push(format!("note_{reason}={count}"));
        }
        keys.push(format!("apply={apply}"));
        keys.join(" ")
    }
}

/// The names the artist book agrees on, with the display spelling of each. Only
/// rows this tool did not write count as a vote: `ocr_illus` is this command's own
/// output and `same_artwork` is CLIP copying a neighbour, so including them would
/// let one credit confirm itself and reach three votes on its own printings.
///
/// No threshold is applied here: the votes of every spelling that folds to the
/// same key are summed in [`Known`], and three rows split across two spellings is
/// still a name the book agrees on.
pub async fn known_names(db: &mut Db) -> Result<Known, String> {
    let sql = format!(
        r#"select coalesce(nullif(a.artist, ''), nullif(a.illustrator, '')) as display,
                  count(*) as votes
             from {} a
            where a.source is null or a.source not in ('{SOURCE}', 'same_artwork')
            group by 1
            order by 2 desc, 1"#,
        db.t("marketplace_blueprint_artists")
    );
    let rows = sqlx::query(&sql)
        .fetch_all(&mut db.conn)
        .await
        .map_err(|error| db.why("the artist name vote failed", error))?;
    let mut known = Known::new();
    for row in rows {
        let display: String = row.try_get("display").unwrap_or_default();
        let votes: i64 = row.try_get("votes").unwrap_or(0);
        known.record(&display, votes);
    }
    Ok(known)
}

/// Singles with no artist row. A row whose artist is empty is NOT a candidate:
/// this tool never updates an existing row, so it would note a card it can never
/// fill. Those rows belong to the hand-run scripts.
async fn candidates(
    db: &mut Db,
    sets: &[String],
    limit: Option<i64>,
) -> Result<Vec<crate::worklist::Candidate>, String> {
    let set_filter = if sets.is_empty() {
        String::new()
    } else {
        "and c.set_name = any($1::text[])".to_string()
    };
    let sql = format!(
        r#"select c.ct_id,
                  coalesce(c.card_id, c.ct_id * 2) as card_id,
                  coalesce(nullif(c.name, ''), nullif(b.name, ''), '') as name,
                  coalesce(c.set_name, '') as set_name,
                  coalesce(nullif(c.card_number, ''), '') as num,
                  0 as expansion_id,
                  '' as code,
                  coalesce(e.nationality, '') as nationality,
                  nullif(b.cdn_object_key, '') as object_key
             from {} c
             left join {} e on e.name = c.set_name
             left join {} b on b.id = c.ct_id
             left join {} a on a.blueprint_id = c.ct_id
            where c.ct_id is not null
              and a.blueprint_id is null
              and coalesce(nullif(c.item_kind, ''), 'single') = 'single'
              and coalesce(nullif(c.product_type, ''), 'card') = 'card'
              {set_filter}
            order by c.imported_at desc nulls last, c.ct_id"#,
        db.t("marketplace_cards"),
        db.t("pokoin_pokemon_expansions"),
        db.t("pokoin_pokemon_blueprints"),
        db.t("marketplace_blueprint_artists"),
    );
    let mut query = sqlx::query(&sql);
    if !sets.is_empty() {
        query = query.bind(sets);
    }
    let rows = query
        .fetch_all(&mut db.conn)
        .await
        .map_err(|error| db.why("the artist candidate list failed", error))?;
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        out.push(crate::worklist::Candidate {
            ct_id: row
                .try_get::<i64, _>("ct_id")
                .map_err(|error| db.why("ct_id", error))?,
            card_id: row.try_get::<i64, _>("card_id").unwrap_or_default(),
            name: row.try_get("name").unwrap_or_default(),
            set_name: row.try_get("set_name").unwrap_or_default(),
            num: row.try_get("num").unwrap_or_default(),
            expansion_id: 0,
            code: String::new(),
            nationality: row.try_get("nationality").unwrap_or_default(),
            object_key: row.try_get("object_key").unwrap_or(None),
        });
    }
    if let Some(n) = limit {
        out.truncate(n as usize);
    }
    Ok(out)
}

/// OCR rows stored by `scripts/import-marketplace-card-ocr.py`, for the
/// candidates only: the whole book is 100k rows of text and there is no reason
/// to read the ones nobody asked about.
pub async fn table_texts(
    db: &mut Db,
    ct_ids: &[i64],
    map: &mut HashMap<i64, OcrText>,
) -> Result<usize, String> {
    let table = db.t("marketplace_card_ocr");
    let sql = format!(
        "select leftover_id as ct_id, coalesce(text, '') as text, coalesce(ok, false) as ok \
           from {table} where leftover_id = any($1::bigint[])"
    );
    let mut read = 0usize;
    for chunk in ct_ids.chunks(2000) {
        let rows = sqlx::query(&sql)
            .bind(chunk)
            .fetch_all(&mut db.conn)
            .await
            .map_err(|error| db.why("the OCR table read failed", error))?;
        for row in rows {
            let Ok(ct_id) = row.try_get::<i64, _>("ct_id") else {
                continue;
            };
            merge(
                map,
                ct_id,
                OcrText {
                    text: row.try_get("text").unwrap_or_default(),
                    ok: row.try_get("ok").unwrap_or(false),
                },
            );
            read += 1;
        }
    }
    Ok(read)
}

/// The candidates a call is allowed to decide on. `only` names the ct_ids the
/// caller actually read: a card that is artist-less but is not in that list has no
/// OCR record behind it, and deciding on it would write a `no_ocr` note about a
/// card this run never looked at. `None` is every candidate of the sets, which is
/// what the standalone `artists` subcommand plans over.
pub fn keep_only(
    rows: Vec<crate::worklist::Candidate>,
    only: Option<&[i64]>,
) -> Vec<crate::worklist::Candidate> {
    let Some(ids) = only else {
        return rows;
    };
    let allowed: BTreeSet<i64> = ids.iter().copied().collect();
    rows.into_iter()
        .filter(|card| allowed.contains(&card.ct_id))
        .collect()
}

/// One decision per candidate row, from the OCR text the caller actually read: an
/// accept when the credit names someone the book agrees on, a note otherwise. A row
/// that is not in `rows` cannot be decided on at all, which is why the nightly hands
/// [`keep_only`] its own list before calling this.
pub fn decide_all(
    rows: Vec<crate::worklist::Candidate>,
    texts: &HashMap<i64, OcrText>,
    known: &Known,
) -> Plan {
    let mut out = Plan {
        candidates: rows.len(),
        ..Plan::default()
    };
    for card in rows {
        let record = texts.get(&card.ct_id);
        let outcome = decide(record, card.object_key.is_some(), known);
        match outcome {
            Outcome::Accept(hit) => out.accepted.push((card.ct_id, hit)),
            Outcome::Note { reason, detail } => {
                *out.by_reason.entry(reason).or_insert(0) += 1;
                out.notes.push(Note {
                    blueprint_id: card.ct_id,
                    facet: notes::FACET_ARTIST,
                    reason,
                    detail,
                });
            }
        }
    }
    out
}

pub async fn plan(
    db: &mut Db,
    texts: &mut HashMap<i64, OcrText>,
    sets: &[String],
    only: Option<&[i64]>,
    limit: Option<i64>,
    from_table: bool,
) -> Result<Plan, String> {
    let known = known_names(db).await?;
    let rows = keep_only(candidates(db, sets, limit).await?, only);
    if from_table {
        let ids: Vec<i64> = rows.iter().map(|card| card.ct_id).collect();
        table_texts(db, &ids, texts).await?;
    }
    let mut out = decide_all(rows, texts, &known);
    if db.notes_exist {
        out.stale_notes = notes::count_stale_artist(
            db,
            &db.t(crate::db::NOTES_TABLE),
            &db.t("marketplace_blueprint_artists"),
        )
        .await?;
    }
    Ok(out)
}

/// The credit that produced a match and how much of it the match needed.
pub fn raw_metadata(credit: &str, tokens: usize) -> Value {
    serde_json::json!({ "ocr_credit": credit, "tokens_used": tokens })
}

/// One artist row, exactly eleven columns and eleven values in the order
/// [`insert_sql`] lists them: the ct_id in both id columns, the same name in both
/// spelling columns, `source='ocr_illus'`, `source_card_id` the ct_id as text, no
/// source url, `confidence` 0.9, `match_reason` naming the rule that fired and the
/// credit as `raw_metadata`. `on conflict do nothing`, so an artist a human wrote
/// first is never overwritten.
pub fn insert_sql(table: &str) -> String {
    format!(
        "insert into {table}
   (blueprint_id, ct_id, artist, illustrator, normalized_artist, source, source_card_id,
    source_url, confidence, match_reason, raw_metadata)
 values ($1, $1, $2, $2, $3, '{SOURCE}', cast($1 as text), '', cast({CONFIDENCE} as numeric),
         '{MATCH_REASON}', $4::jsonb)
on conflict (blueprint_id) do nothing"
    )
}

/// What the writer said while it wrote. Every line goes to stdout, because the
/// standalone subcommand is read there, and the same lines are kept so a caller that
/// files a log can put down what actually happened rather than a summary of it.
#[derive(Debug, Default)]
pub struct Echo {
    lines: Vec<String>,
}

impl Echo {
    pub fn say(&mut self, line: impl Into<String>) {
        let line = line.into();
        println!("{line}");
        self.lines.push(line);
    }

    pub fn lines(&self) -> &[String] {
        &self.lines
    }
}

/// The inserts, chunked like the JS script. Returns how many rows went in.
pub async fn apply(db: &mut Db, plan: &Plan, echo: &mut Echo) -> Result<usize, String> {
    let artists = db.t("marketplace_blueprint_artists");
    let notes_table = db.t(crate::db::NOTES_TABLE);
    let sql = insert_sql(&artists);
    let mut inserted = 0usize;
    for chunk in plan.accepted.chunks(CHUNK) {
        sqlx::query("begin")
            .execute(&mut db.conn)
            .await
            .map_err(|error| db.why("begin failed", error))?;
        let mut mine = 0usize;
        let mut failed: Option<String> = None;
        for (ct_id, hit) in chunk {
            let normalized = illus::normalized_artist_key(&hit.artist);
            let raw = raw_metadata(&hit.credit, hit.tokens);
            let result = sqlx::query(&sql)
                .bind(ct_id)
                .bind(&hit.artist)
                .bind(normalized)
                .bind(raw)
                .execute(&mut db.conn)
                .await;
            match result {
                Ok(written) => mine += written.rows_affected() as usize,
                Err(error) => {
                    failed = Some(db.why("the artist insert failed", error));
                    break;
                }
            }
        }
        if let Some(error) = failed {
            let _ = sqlx::query("rollback").execute(&mut db.conn).await;
            return Err(error);
        }
        sqlx::query("commit")
            .execute(&mut db.conn)
            .await
            .map_err(|error| db.why("commit failed", error))?;
        inserted += mine;
        echo.say(format!(
            "newset artists: inserted {inserted}/{}",
            plan.accepted.len()
        ));
    }
    let noted = notes::write(db, &notes_table, &plan.notes).await?;
    let cleared = notes::clear_stale_artist(db, &notes_table, &artists).await?;
    echo.say(format!(
        "newset artists: notes_written={noted} notes_cleared={cleared}"
    ));
    Ok(inserted)
}

/// `scripts/fill-missing-artists-from-ocr-io.js:227-231`: the card rows carry a
/// denormalized artist count and the JS script refreshed it after every write.
/// Called once, after the inserts, and only when something went in; no trigger is
/// disabled to make the refresh cheap. Returns 1 when the function ran, 0 when it
/// is not in this schema — the summary line's `refresh=` key.
pub async fn refresh_counts(db: &mut Db, inserted: usize, echo: &mut Echo) -> Result<u8, String> {
    if inserted == 0 {
        return Ok(0);
    }
    let call = format!("\"{}\".{REFRESH_FN}", db.schema.name());
    let exists: Option<String> = sqlx::query_scalar("select to_regprocedure($1::text)::text")
        .bind(&call)
        .fetch_optional(&mut db.conn)
        .await
        .map_err(|error| db.why("cannot look for the artist count refresh", error))?;
    if exists.is_none() {
        echo.say("artist counts: function absent, not refreshed");
        return Ok(0);
    }
    sqlx::query(&format!("select {call}"))
        .execute(&mut db.conn)
        .await
        .map_err(|error| db.why("the artist count refresh failed", error))?;
    echo.say("artist counts: refreshed");
    Ok(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The book as `known_names` builds it: every name with exactly the minimum
    /// number of votes, so a match is the rule and not a coincidence.
    fn known(names: &[&str]) -> Known {
        let mut out = Known::new();
        for name in names {
            out.record(name, ACCEPT_VOTES);
        }
        out
    }

    fn known_votes(named: &[(&str, i64)]) -> Known {
        let mut out = Known::new();
        for (name, votes) in named {
            out.record(name, *votes);
        }
        out
    }

    fn hit(artist: &str, credit: &str, tokens: usize) -> Outcome {
        Outcome::Accept(Accepted {
            artist: artist.to_string(),
            credit: credit.to_string(),
            tokens,
        })
    }

    fn record(text: &str) -> OcrText {
        OcrText {
            text: text.to_string(),
            ok: true,
        }
    }

    #[test]
    fn a_name_the_book_already_agrees_on_is_accepted() {
        let book = known(&["Kouki Saitou", "Atsuko Nishida"]);
        let got = decide(
            Some(&record("attack 60\nIllus. Kouki Saitou\nweakness 2")),
            true,
            &book,
        );
        assert_eq!(got, hit("Kouki Saitou", "Kouki Saitou", 2));
    }

    #[test]
    fn the_fold_matches_the_spelling_not_the_characters() {
        // The book holds the display name; the OCR credit has the accents, and
        // `foldArtistKey` folds them away. The name written is the book's.
        let book = known(&["Éléonore Guillaume"]);
        let got = decide(
            Some(&record(
                "attack 60\nIllus. Eleonore Guillaume\nweakness 2\n112/185",
            )),
            true,
            &book,
        );
        assert_eq!(got, hit("Éléonore Guillaume", "Eleonore Guillaume", 2));
    }

    #[test]
    fn the_set_code_after_the_credit_does_not_stop_the_match() {
        // What real OCR yields: the expansion code sits on the next line and the
        // credit regex runs to the blank line, so the candidate is the name plus
        // junk. The longest token prefix that is known wins.
        let book = known(&[
            "Kouki Saitou",
            "Anesaki Dynamic",
            "Yukiko Baba",
            "Mitsuhiro Arita",
            "5ban Graphics",
        ]);
        for (credit, artist, tokens) in [
            ("Kouki Saitou G PARD", "Kouki Saitou", 2),
            ("Anesaki Dynamic PAR EN", "Anesaki Dynamic", 2),
            ("Yukiko Baba SVI EN", "Yukiko Baba", 2),
            ("Mitsuhiro Arita PAR EN", "Mitsuhiro Arita", 2),
            ("5ban Graphics PAR EN", "5ban Graphics", 2),
        ] {
            let got = decide(Some(&record(&format!("Illus. {credit}\n"))), true, &book);
            assert_eq!(got, hit(artist, credit, tokens), "{credit} -> {got:?}");
        }
    }

    #[test]
    fn a_folded_misspelling_of_a_studio_is_the_studio() {
        // `sbon grophics` folds to `bangraphics` exactly like `5ban Graphics`,
        // because the fold repairs the two known misspellings and then drops the
        // digits — no fuzzy scoring involved.
        let book = known(&["5ban Graphics"]);
        for credit in ["sbon grophics", "5ban grophics", "5ban Graphics PAR EN"] {
            let got = decide(Some(&record(&format!("Illus. {credit}\n"))), true, &book);
            assert_eq!(got, hit("5ban Graphics", credit, 2), "{credit} -> {got:?}");
        }
    }

    #[test]
    fn a_one_token_prefix_needs_ten_votes_not_three() {
        // `PLANETA` alone is a studio; `Yukiko` alone is half of a person.
        let book = known_votes(&[
            ("PLANETA", 12),
            ("Kouki Saitou", ACCEPT_VOTES),
            ("Yukiko Baba", ACCEPT_VOTES),
        ]);
        let got = decide(Some(&record("Illus. PLANETA SVI EN\n")), true, &book);
        assert_eq!(got, hit("PLANETA", "PLANETA SVI EN", 1));
        let got = decide(Some(&record("Illus. PLANETA\n")), true, &book);
        assert_eq!(got, hit("PLANETA", "PLANETA", 1));
        // Three votes are not enough for a single word.
        let weak = known_votes(&[("PLANETA", SOLO_VOTES - 1)]);
        let got = decide(Some(&record("Illus. PLANETA SVI EN\n")), true, &weak);
        assert_eq!(
            got,
            Outcome::Note {
                reason: notes::REASON_UNKNOWN_NAME,
                detail: "PLANETA SVI EN".to_string()
            }
        );
        // A first name is never an artist on its own.
        let got = decide(Some(&record("Illus. Yukiko SVI EN\n")), true, &book);
        assert_eq!(
            got,
            Outcome::Note {
                reason: notes::REASON_UNKNOWN_NAME,
                detail: "Yukiko SVI EN".to_string()
            }
        );
        let got = decide(Some(&record("Illus. Kouki\n")), true, &book);
        assert_eq!(
            got,
            Outcome::Note {
                reason: notes::REASON_UNKNOWN_NAME,
                detail: "Kouki".to_string()
            }
        );
    }

    #[test]
    fn two_spellings_of_one_name_are_one_known_name() {
        // The book's votes are per folded key, not per spelling: `Kouki Saitou`
        // twice and `Kouki  Saitou` once is one name with three votes, and the
        // display written is the spelling the book uses most.
        let mut book = Known::new();
        book.record("Kouki Saitou", 2);
        book.record("Kouki  Saitou", 1);
        assert_eq!(book.len(), 1);
        assert_eq!(book.votes("Kouki Saitou"), Some(3));
        let got = decide(Some(&record("Illus. Kouki Saitou G PARD\n")), true, &book);
        assert_eq!(got, hit("Kouki Saitou", "Kouki Saitou G PARD", 2));
        // Two votes is not a name yet, and a bare number never becomes one.
        let mut weak = Known::new();
        weak.record("Kouki Saitou", 2);
        weak.record("028/182", 30);
        assert_eq!(weak.votes("Kouki  Saitou"), Some(2));
        assert_eq!(weak.votes("028/182"), None);
        assert_eq!(
            weak.len(),
            1,
            "the number folds to nothing and is not stored"
        );
        assert!(match_credit("Kouki Saitou G PARD", &weak).is_none());
    }

    #[test]
    fn a_junk_credit_stays_unknown_and_says_what_was_read() {
        let book = known(&["Atsuko Nishida"]);
        // `G PARD` is a code and a rarity, not a name: no prefix of it is known.
        for credit in ["G PARD", "Zbiorek Qwertyuiop", "028"] {
            let got = decide(Some(&record(&format!("Illus. {credit}\n"))), true, &book);
            assert_eq!(
                got,
                Outcome::Note {
                    reason: notes::REASON_UNKNOWN_NAME,
                    detail: credit.to_string()
                },
                "{credit} -> {got:?}"
            );
        }
    }

    #[test]
    fn at_most_four_tokens_of_a_credit_are_tried() {
        let book = known(&["Janwil John van de Laar"]);
        let got = match_credit("Janwil John van de Laar SVI EN", &book);
        assert!(got.is_none(), "four tokens are not a whole name");
        let got = match_credit("Janwil John van SVI", &book);
        assert!(got.is_none(), "the known name needs five tokens");
    }

    #[test]
    fn the_first_credit_that_passes_wins_as_the_js_took_hits_zero() {
        let book = known(&["Hitoshi Arita"]);
        let got = decide(
            Some(&record("Illus. Kouki Saitou & Hitoshi Arita")),
            true,
            &book,
        );
        assert_eq!(got, hit("Hitoshi Arita", "Hitoshi Arita", 2));
    }

    #[test]
    fn a_name_nobody_agrees_with_waits_for_a_human() {
        let book = known(&["Atsuko Nishida"]);
        let got = decide(
            Some(&record("attack 60\nIllus. Zbiorek Qwertyuiop\nweakness 2")),
            true,
            &book,
        );
        assert_eq!(
            got,
            Outcome::Note {
                reason: notes::REASON_UNKNOWN_NAME,
                detail: "Zbiorek Qwertyuiop".to_string()
            }
        );
    }

    #[test]
    fn text_without_a_credit_line_is_a_different_answer() {
        let book = known(&["Kouki Saitou"]);
        let got = decide(
            Some(&record(
                "Pikachu 60\nThunder Shock 30\nweakness 2\nretreat 1",
            )),
            true,
            &book,
        );
        assert_eq!(
            got,
            Outcome::Note {
                reason: notes::REASON_NO_ILLUS_LINE,
                detail: "Pikachu 60 Thunder Shock 30 weakness 2 retreat 1".to_string()
            }
        );
        // The three OCR-noise spellings are in this bucket too: the JS script
        // finds no token, so there is no name to review.
        for noise in [
            "lllus. Kouki Saitou",
            "Illus: Kouki Saitou",
            "IIlus. Kouki Saitou",
        ] {
            let got = decide(Some(&record(noise)), true, &book);
            assert!(
                matches!(&got, Outcome::Note { reason, .. } if *reason == notes::REASON_NO_ILLUS_LINE),
                "{noise} -> {got:?}"
            );
        }
    }

    #[test]
    fn no_text_is_no_ocr_when_a_picture_exists_and_no_picture_otherwise() {
        let book = Known::new();
        let got = decide(None, true, &book);
        assert_eq!(
            got,
            Outcome::Note {
                reason: notes::REASON_NO_OCR,
                detail: "no record".to_string()
            }
        );
        let got = decide(Some(&record("   ")), true, &book);
        assert_eq!(
            got,
            Outcome::Note {
                reason: notes::REASON_NO_OCR,
                detail: "empty text".to_string()
            }
        );
        let got = decide(None, false, &book);
        assert_eq!(
            got,
            Outcome::Note {
                reason: notes::REASON_NO_PICTURE,
                detail: String::new()
            }
        );
        // An empty book is not a crash: it simply accepts nothing.
        assert!(book.is_empty());
        let got = decide(Some(&record("Illus. Kouki Saitou\n")), true, &book);
        assert_eq!(
            got,
            Outcome::Note {
                reason: notes::REASON_UNKNOWN_NAME,
                detail: "Kouki Saitou".to_string()
            }
        );
    }

    #[test]
    fn merge_prefers_a_good_run_then_the_richer_text_then_the_newer() {
        let mut map = HashMap::new();
        merge(&mut map, 5, record("short"));
        merge(
            &mut map,
            5,
            OcrText {
                text: "longer text".into(),
                ok: false,
            },
        );
        assert_eq!(
            map[&5].text, "short",
            "an ok record is not replaced by a failed one"
        );
        merge(&mut map, 5, record("even longer text here"));
        assert_eq!(map[&5].text, "even longer text here");
        merge(
            &mut map,
            5,
            OcrText {
                text: "even longer text here".into(),
                ok: false,
            },
        );
        // Same text from a failed run: the ok record stays.
        assert_eq!(map[&5].text, "even longer text here");
        assert!(map[&5].ok, "ok is not downgraded by a failed run");
        merge(&mut map, 6, record("footer strip"));
        assert_eq!(
            map[&6].text, "footer strip",
            "a footer record is valid input"
        );
    }

    #[test]
    fn a_jsonl_line_is_read_as_the_gpu_script_writes_it() {
        // Exactly one JSON object per line, as western-gpu-ocr.py flushes it.
        let line = r#"{"expansion_id": 12, "expansion": "Set", "code": "SVI", "card_id": 812346, "ct_id": 406173, "name": "Pikachu", "num": "071/086", "engine": "ppocrv5-onnx-rocm", "crop": "footer", "ok": true, "junk": false, "text": "Illus. Hitoshi Arita", "lines": 1}"#;
        let records = jsonl_text(&format!(
            "{line}\n\nnot json\n{{\"ct_id\": \"99\", \"text\": \"Illus. X\"}}\n"
        ));
        assert_eq!(records.len(), 2, "a blank and a broken line are skipped");
        assert_eq!(records[0].0, 406173);
        assert_eq!(records[0].1.text, "Illus. Hitoshi Arita");
        assert!(records[0].1.ok);
        assert_eq!(records[1].0, 99, "a quoted ct_id is still a number");
    }

    #[test]
    fn a_number_ct_id_may_arrive_as_a_float() {
        let value: serde_json::Value = serde_json::from_str(r#"{"ct_id": 406173.0}"#).unwrap();
        assert_eq!(as_i64(&value["ct_id"]), Some(406173));
        let text: serde_json::Value = serde_json::from_str(r#"{"ct_id": "nope"}"#).unwrap();
        assert_eq!(as_i64(&text["ct_id"]), None);
    }

    #[test]
    fn the_insert_mirrors_the_js_row_and_never_touches_an_existing_one() {
        // A literal, not a rebuilt copy: rename a column, swap a value, drop the
        // conflict clause and this fails.
        let sql = insert_sql("\"newset_t\".marketplace_blueprint_artists");
        assert_eq!(
            sql,
            "insert into \"newset_t\".marketplace_blueprint_artists
   (blueprint_id, ct_id, artist, illustrator, normalized_artist, source, source_card_id,
    source_url, confidence, match_reason, raw_metadata)
 values ($1, $1, $2, $2, $3, 'ocr_illus', cast($1 as text), '', cast(0.9 as numeric),
         'ocr_illus_3plus', $4::jsonb)
on conflict (blueprint_id) do nothing"
        );
        assert!(!sql.contains("update set"), "the tool never updates a row");
        assert_eq!(SOURCE, "ocr_illus");
        assert_eq!(MATCH_REASON, "ocr_illus_3plus");
        assert_eq!(CONFIDENCE, "0.9");
    }

    #[test]
    fn the_metadata_names_the_credit_and_how_much_of_it_was_used() {
        let raw = raw_metadata("Kouki Saitou G PARD", 2);
        assert_eq!(
            raw["ocr_credit"],
            Value::String("Kouki Saitou G PARD".to_string())
        );
        assert_eq!(raw["tokens_used"], Value::from(2));
        assert_eq!(
            raw.as_object().map(|map| map.len()),
            Some(2),
            "the write carries nothing else"
        );
    }

    #[test]
    fn the_summary_line_names_every_count() {
        let mut plan = Plan {
            candidates: 10,
            accepted: vec![(
                1,
                Accepted {
                    artist: "Kouki Saitou".into(),
                    credit: "Kouki Saitou G PARD".into(),
                    tokens: 2,
                },
            )],
            notes: vec![Note {
                blueprint_id: 2,
                facet: notes::FACET_ARTIST,
                reason: notes::REASON_NO_OCR,
                detail: "no record".into(),
            }],
            ..Plan::default()
        };
        *plan.by_reason.entry(notes::REASON_NO_OCR).or_insert(0) += 1;
        plan.stale_notes = 3;
        let line = plan.summary(false);
        assert!(
            line.starts_with("candidates=10 accepted=1 noted=1 stale_notes=3"),
            "{line}"
        );
        assert!(line.contains("note_no_ocr=1"), "{line}");
        assert!(line.ends_with("apply=false"), "{line}");
        assert!(plan.summary(true).ends_with("apply=true"));
    }

    fn artistless(ct_id: i64, set: &str) -> crate::worklist::Candidate {
        crate::worklist::Candidate {
            ct_id,
            card_id: ct_id * 2,
            name: "Sunkern".to_string(),
            set_name: set.to_string(),
            num: "12/99".to_string(),
            expansion_id: 1,
            code: "SVI".to_string(),
            nationality: "western".to_string(),
            object_key: Some(format!("cards/{ct_id}.webp")),
        }
    }

    #[test]
    fn a_card_that_is_not_on_the_list_gets_no_note_and_no_decision() {
        // The night's OCR list is a few hundred cards; the artist-less book is
        // tens of thousands. Deciding on the difference would write a `no_ocr`
        // note about a card this run never opened, so `only` is what bounds it.
        let book = known(&["Kouki Saitou"]);
        let mut texts = HashMap::new();
        texts.insert(7, record("attack 60\nIllus. Kouki Saitou\nweakness 2"));
        let rows = vec![
            artistless(7, "Scarlet Violet"),
            artistless(8, "Scarlet Violet"),
        ];

        let whole = decide_all(rows.clone(), &texts, &book);
        assert_eq!(whole.candidates, 2);
        assert_eq!(whole.accepted.len(), 1);
        assert_eq!(whole.notes.len(), 1, "{:?}", whole.notes);
        assert_eq!(whole.notes[0].blueprint_id, 8);
        assert_eq!(whole.notes[0].reason, notes::REASON_NO_OCR);

        let tonight = decide_all(keep_only(rows.clone(), Some(&[7])), &texts, &book);
        assert_eq!(tonight.candidates, 1);
        let accepted: Vec<i64> = tonight.accepted.iter().map(|(id, _)| *id).collect();
        assert_eq!(accepted, vec![7]);
        assert!(tonight.notes.is_empty(), "{:?}", tonight.notes);

        // `None` is the standalone subcommand: every candidate of the set stays.
        assert_eq!(keep_only(rows.clone(), None).len(), 2);
        assert!(keep_only(rows, Some(&[])).is_empty());
    }
}
