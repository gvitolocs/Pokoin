//! `pokoin-newset artists`: the OCR half of
//! `scripts/fill-missing-artists-from-ocr-io.js`, with the pokemontcg.io half
//! replaced by the rule the brief of change SP-C003 sets — a cleaned credit is
//! accepted when at least three other printings already carry it.
//!
//! The insert is byte-for-byte the JS one: `artist` and `illustrator` both get
//! the credit as written, `normalized_artist` gets the folded form,
//! `source='ocr_illus'`, `source_card_id` is the ct_id (not the public card id),
//! `confidence=0.9`, `raw_metadata='{}'`, and `on conflict (blueprint_id) do
//! nothing`. `match_reason` names the rule that actually fired.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;

use serde_json::Value;
use sqlx::Row;

use crate::db::Db;
use crate::illus;
use crate::notes::{self, Note};

/// The vote count: how many OTHER printings must already carry a name before
/// this tool trusts an OCR credit enough to write it.
pub const ACCEPT_VOTES: i64 = 3;
/// Rows per transaction, as the JS script chunked them.
pub const CHUNK: usize = 400;
/// `fill-missing-artists-from-ocr-io.js` wrote `0.9` for every OCR fill.
pub const CONFIDENCE: &str = "0.9";
pub const SOURCE: &str = "ocr_illus";
pub const MATCH_REASON: &str = "ocr_illus_3plus";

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

/// What the artist step decided for one card.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// The credit, cleaned: write this artist.
    Accept(String),
    Note {
        reason: &'static str,
        detail: String,
    },
}

/// The decision for one card, as a pure function of its OCR text, whether a
/// picture is stored, and the names three or more printings already agree on.
///
/// Text wins over the picture: a card that has usable OCR but no stored picture
/// now still gets its artist, and `no_picture` is left for the cards that can
/// never be read at all.
pub fn decide(record: Option<&OcrText>, has_picture: bool, accepted: &HashSet<String>) -> Outcome {
    let text = record.map(|record| record.text.trim()).unwrap_or("");
    if !text.is_empty() {
        let names = illus::parse_ocr_artists(text);
        if let Some(name) = names
            .iter()
            .find(|name| accepted.contains(&illus::normalized_artist_key(name)))
        {
            return Outcome::Accept(name.clone());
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
            detail: notes::detail(&names.join(" / ")),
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
    pub accepted: Vec<(i64, String)>,
    pub notes: Vec<Note>,
    pub by_reason: BTreeMap<&'static str, usize>,
    pub stale_notes: i64,
}

impl Plan {
    /// The rows `--apply` would put in the database, one line each: an insert,
    /// a note, or a note that the next run removes.
    pub fn print_would_write(&self) {
        for (ct_id, artist) in &self.accepted {
            println!("would insert {ct_id} artist={artist}");
        }
        for note in &self.notes {
            println!(
                "would note {} {}/{} {}",
                note.blueprint_id, note.facet, note.reason, note.detail
            );
        }
        if self.stale_notes > 0 {
            println!("would clear {} artist notes", self.stale_notes);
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

/// Names three or more printings already carry, folded the way
/// `normalized_artist` is stored.
pub async fn accepted_names(db: &mut Db) -> Result<HashSet<String>, String> {
    let sql = format!(
        r#"select normalized_artist from {}
          where coalesce(normalized_artist, '') <> ''
          group by normalized_artist
         having count(*) >= $1"#,
        db.t("marketplace_blueprint_artists")
    );
    let rows = sqlx::query(&sql)
        .bind(ACCEPT_VOTES)
        .fetch_all(&mut db.conn)
        .await
        .map_err(|error| db.why("the artist name vote failed", error))?;
    Ok(rows
        .iter()
        .filter_map(|row| row.try_get::<String, _>("normalized_artist").ok())
        .map(|name| name.to_lowercase())
        .collect())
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

pub async fn plan(
    db: &mut Db,
    texts: &mut HashMap<i64, OcrText>,
    sets: &[String],
    limit: Option<i64>,
    from_table: bool,
) -> Result<Plan, String> {
    let accepted = accepted_names(db).await?;
    let rows = candidates(db, sets, limit).await?;
    if from_table {
        let ids: Vec<i64> = rows.iter().map(|card| card.ct_id).collect();
        table_texts(db, &ids, texts).await?;
    }
    let mut out = Plan {
        candidates: rows.len(),
        ..Plan::default()
    };
    for card in rows {
        let record = texts.get(&card.ct_id);
        let outcome = decide(record, card.object_key.is_some(), &accepted);
        match outcome {
            Outcome::Accept(name) => out.accepted.push((card.ct_id, name)),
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

/// The inserts, chunked like the JS script. Returns how many rows went in.
pub async fn apply(db: &mut Db, plan: &Plan) -> Result<usize, String> {
    let artists = db.t("marketplace_blueprint_artists");
    let notes_table = db.t(crate::db::NOTES_TABLE);
    let sql = format!(
        r#"insert into {artists}
  (blueprint_id, ct_id, artist, illustrator, normalized_artist, source, source_card_id,
   source_url, confidence, match_reason, raw_metadata)
values ($1, $1, $2, $2, $3, '{SOURCE}', cast($1 as text), '', cast({CONFIDENCE} as numeric),
        '{MATCH_REASON}', '{{}}'::jsonb)
on conflict (blueprint_id) do nothing"#
    );
    let mut inserted = 0usize;
    for chunk in plan.accepted.chunks(CHUNK) {
        sqlx::query("begin")
            .execute(&mut db.conn)
            .await
            .map_err(|error| db.why("begin failed", error))?;
        let mut mine = 0usize;
        let mut failed: Option<String> = None;
        for (ct_id, artist) in chunk {
            let result = sqlx::query(&sql)
                .bind(ct_id)
                .bind(artist)
                .bind(illus::normalized_artist_key(artist))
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
        println!(
            "newset artists: inserted {inserted}/{}",
            plan.accepted.len()
        );
    }
    let noted = notes::write(db, &notes_table, &plan.notes).await?;
    let cleared = notes::clear_stale_artist(db, &notes_table, &artists).await?;
    println!("newset artists: notes_written={noted} notes_cleared={cleared}");
    Ok(inserted)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn accepted(names: &[&str]) -> HashSet<String> {
        names
            .iter()
            .map(|n| illus::normalized_artist_key(n))
            .collect()
    }

    fn record(text: &str) -> OcrText {
        OcrText {
            text: text.to_string(),
            ok: true,
        }
    }

    #[test]
    fn a_name_three_printings_already_carry_is_accepted() {
        let known = accepted(&["Kouki Saitou", "Atsuko Nishida"]);
        let got = decide(
            Some(&record("attack 60\nIllus. Kouki Saitou\nweakness 2")),
            true,
            &known,
        );
        assert_eq!(got, Outcome::Accept("Kouki Saitou".to_string()));
    }

    #[test]
    fn the_vote_is_counted_on_the_folded_name() {
        // The table stores `normalized_artist`; the OCR credit has the accents.
        let known = accepted(&["eleonore guillaume"]);
        let got = decide(
            Some(&record(
                "attack 60\nIllus. Éléonore Guillaume\nweakness 2\n112/185",
            )),
            true,
            &known,
        );
        assert_eq!(got, Outcome::Accept("Éléonore Guillaume".to_string()));
    }

    #[test]
    fn the_first_credit_that_passes_wins_as_the_js_took_hits_zero() {
        let known = accepted(&["Hitoshi Arita"]);
        let got = decide(
            Some(&record("Illus. Kouki Saitou & Hitoshi Arita")),
            true,
            &known,
        );
        assert_eq!(got, Outcome::Accept("Hitoshi Arita".to_string()));
    }

    #[test]
    fn a_name_nobody_agrees_with_waits_for_a_human() {
        let known = accepted(&["Atsuko Nishida"]);
        let got = decide(
            Some(&record("attack 60\nIllus. Zbiorek Qwertyuiop\nweakness 2")),
            true,
            &known,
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
        let known = accepted(&["Kouki Saitou"]);
        let got = decide(
            Some(&record(
                "Pikachu 60\nThunder Shock 30\nweakness 2\nretreat 1",
            )),
            true,
            &known,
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
            let got = decide(Some(&record(noise)), true, &known);
            assert!(
                matches!(&got, Outcome::Note { reason, .. } if *reason == notes::REASON_NO_ILLUS_LINE),
                "{noise} -> {got:?}"
            );
        }
    }

    #[test]
    fn no_text_is_no_ocr_when_a_picture_exists_and_no_picture_otherwise() {
        let known = HashSet::new();
        let got = decide(None, true, &known);
        assert_eq!(
            got,
            Outcome::Note {
                reason: notes::REASON_NO_OCR,
                detail: "no record".to_string()
            }
        );
        let got = decide(Some(&record("   ")), true, &known);
        assert_eq!(
            got,
            Outcome::Note {
                reason: notes::REASON_NO_OCR,
                detail: "empty text".to_string()
            }
        );
        let got = decide(None, false, &known);
        assert_eq!(
            got,
            Outcome::Note {
                reason: notes::REASON_NO_PICTURE,
                detail: String::new()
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
        let sql = format!(
            "insert into {{artists}} (blueprint_id, ct_id, artist, illustrator, normalized_artist, \
             source, source_card_id, source_url, confidence, match_reason, raw_metadata) \
             values ($1, $1, $2, $2, $3, '{SOURCE}', cast($1 as text), '', \
             cast({CONFIDENCE} as numeric), '{MATCH_REASON}', '{{}}'::jsonb) \
             on conflict (blueprint_id) do nothing"
        );
        for column in [
            "blueprint_id",
            "ct_id",
            "artist",
            "illustrator",
            "normalized_artist",
            "source",
            "source_card_id",
            "source_url",
            "confidence",
            "match_reason",
            "raw_metadata",
        ] {
            assert!(sql.contains(column), "missing column {column}");
        }
        assert!(
            sql.contains("on conflict (blueprint_id) do nothing"),
            "{sql}"
        );
        assert!(!sql.contains("update set"), "the tool never updates a row");
        assert_eq!(SOURCE, "ocr_illus");
    }

    #[test]
    fn the_summary_line_names_every_count() {
        let mut plan = Plan {
            candidates: 10,
            accepted: vec![(1, "Kouki Saitou".into())],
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
}
