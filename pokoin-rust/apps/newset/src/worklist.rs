//! `pokoin-newset worklist ocr|layout`: the two lists the nightly hands to other
//! programs. Both are reads; only `worklist ocr --apply` writes, and only the
//! `ocr / no_picture` note for a blueprint that can never be OCR'd.

use std::path::Path;

use sqlx::Row;

use crate::args::Mode;
use crate::csvout;
use crate::db::{Db, Schema, NOTES_TABLE, WESTERN};

/// One candidate single, with what the CSV and the note decision need.
#[derive(Debug, Clone)]
pub struct Candidate {
    pub ct_id: i64,
    pub card_id: i64,
    pub name: String,
    pub set_name: String,
    pub num: String,
    pub expansion_id: i64,
    pub code: String,
    pub nationality: String,
    /// `pokoin_pokemon_blueprints.cdn_object_key`, null when no picture is stored.
    pub object_key: Option<String>,
}

/// The shared `from` and `where` shape, as a function of the schema alone: every
/// value in it is a bind parameter, only the table names are interpolated, and
/// those come from `Schema::t`.
fn candidate_sql(db: &Schema, mode: Mode, sets: usize, with_notes: bool) -> String {
    let (cards, expansions, blueprints, artists, ocr, note_table) = (
        db.table("marketplace_cards"),
        db.table("pokoin_pokemon_expansions"),
        db.table("pokoin_pokemon_blueprints"),
        db.table("marketplace_blueprint_artists"),
        db.table("marketplace_card_ocr"),
        db.table(crate::db::NOTES_TABLE),
    );
    // `western`, `american` AND `french`: the nationalities the OCR program reads
    // (`fill-missing-artists-from-ocr-io.js:30`), from one list shared with the
    // report so the two can never disagree about what "western" means.
    let western = WESTERN;
    let in_list = western
        .iter()
        .map(|nation| format!("'{nation}'"))
        .collect::<Vec<_>>()
        .join(", ");
    let western_sql = format!("lower(coalesce(e.nationality, '')) in ({in_list})");
    let nationality = match mode {
        // Sets with no expansions row at all count as unknown, so they are
        // footer work: the rule is "every other nationality, also empty or
        // unknown", not "the ones we recognisingly call japanese".
        Mode::Full => format!("and {western_sql}"),
        Mode::Footer => format!("and not ({western_sql})"),
    };
    let unstudied = match mode {
        Mode::Full => format!("and not exists (select 1 from {ocr} o where o.card_id = cast(coalesce(c.card_id, c.ct_id * 2) as text))"),
        Mode::Footer => format!("and not exists (select 1 from {artists} a where a.blueprint_id = c.ct_id)"),
    };
    let facet = match mode {
        Mode::Full => "ocr",
        Mode::Footer => "artist",
    };
    // A note keeps a card out of the list, except the two reasons that are only a
    // promise about the next OCR run: `no_ocr` (no text yet) and
    // `no_illus_line` (text with no credit in it). Thirty days after the note the
    // card is listed again — see `db::NOTE_EXPIRY_DAYS`. `unknown_name` waits for
    // a human and `no_picture` waits for a picture, so both stay excluded.
    let unnoted = if with_notes {
        format!(
            "and not exists (select 1 from {note_table} n \
              where n.blueprint_id = c.ct_id and n.facet = '{facet}' \
                and (n.reason not in ('{}', '{}') \
                     or n.noted_at > now() - interval '{} days'))",
            crate::notes::REASON_NO_OCR,
            crate::notes::REASON_NO_ILLUS_LINE,
            crate::db::NOTE_EXPIRY_DAYS,
        )
    } else {
        String::new()
    };
    let set_filter = if sets > 0 {
        "and c.set_name = any($1::text[])".to_string()
    } else {
        String::new()
    };
    format!(
        r#"select c.ct_id,
                  coalesce(c.card_id, c.ct_id * 2) as card_id,
                  coalesce(nullif(c.name, ''), nullif(b.name, ''), '') as name,
                  coalesce(c.set_name, '') as set_name,
                  coalesce(nullif(c.card_number, ''), '') as num,
                  coalesce(e.expansion_id, 0) as expansion_id,
                  coalesce(e.code, '') as code,
                  coalesce(e.nationality, '') as nationality,
                  nullif(b.cdn_object_key, '') as object_key
             from {cards} c
             left join {expansions} e on e.name = c.set_name
             left join {blueprints} b on b.id = c.ct_id
            where c.ct_id is not null
              and coalesce(nullif(c.item_kind, ''), 'single') = 'single'
              and coalesce(nullif(c.product_type, ''), 'card') = 'card'
              {nationality}
              {unstudied}
              {unnoted}
              {set_filter}
            order by c.imported_at desc nulls last, c.ct_id"#
    )
}

pub struct Worklist {
    pub rows: Vec<Candidate>,
    /// Candidates with no stored picture: never written to the file, and noted
    /// with `--apply`. Not cut by `--limit` — the limit answers "how many cards
    /// should the OCR program open", and these cannot be opened at all.
    pub no_picture: Vec<Candidate>,
    pub printed: usize,
}

pub async fn ocr(
    db: &mut Db,
    mode: Mode,
    sets: &[String],
    limit: Option<i64>,
) -> Result<Worklist, String> {
    let with_notes = db.notes_exist;
    let sql = candidate_sql(&db.schema, mode, sets.len(), with_notes);
    let mut query = sqlx::query(&sql);
    if !sets.is_empty() {
        query = query.bind(sets);
    }
    let rows = query
        .fetch_all(&mut db.conn)
        .await
        .map_err(|error| db.why("the work list query failed", error))?;
    let mut all = Vec::with_capacity(rows.len());
    for row in rows {
        all.push(Candidate {
            ct_id: row
                .try_get::<i64, _>("ct_id")
                .map_err(|error| db.why("ct_id", error))?,
            card_id: row.try_get::<i64, _>("card_id").unwrap_or_default(),
            name: row.try_get("name").unwrap_or_default(),
            set_name: row.try_get("set_name").unwrap_or_default(),
            num: row.try_get("num").unwrap_or_default(),
            expansion_id: row.try_get("expansion_id").unwrap_or_default(),
            code: row.try_get("code").unwrap_or_default(),
            nationality: row.try_get("nationality").unwrap_or_default(),
            object_key: row.try_get("object_key").unwrap_or(None),
        });
    }
    let (mut rows_out, mut no_picture) = (Vec::new(), Vec::new());
    for card in all {
        if card.object_key.is_some() {
            rows_out.push(card);
        } else {
            no_picture.push(card);
        }
    }
    let printed = limit.map_or(rows_out.len(), |n| (n as usize).min(rows_out.len()));
    rows_out.truncate(printed);
    Ok(Worklist {
        rows: rows_out,
        no_picture,
        printed,
    })
}

/// The nine columns, in the order `load_csv` unpacks them.
pub fn csv_line(card: &Candidate) -> String {
    csvout::row(&[
        &card.expansion_id.to_string(),
        &card.set_name,
        &card.code,
        &card.nationality,
        &card.card_id.to_string(),
        &card.ct_id.to_string(),
        &card.name,
        &card.num,
        &csvout::image_name(card.object_key.as_deref().unwrap_or_default()),
    ])
}

pub fn write_out(path: &Path, lines: &[String]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() && !parent.exists() {
            std::fs::create_dir_all(parent)
                .map_err(|error| format!("cannot create {}: {error}", parent.display()))?;
        }
    }
    std::fs::write(path, lines.concat())
        .map_err(|error| format!("cannot write {}: {error}", path.display()))
}

/// An `ocr / no_picture` note says the blueprint has no stored scan, which is the
/// only reason the OCR program could not be handed the card at all. When a picture
/// arrives the note becomes a lie and the card must return to the work list, so
/// `worklist ocr --apply` deletes every such note whose blueprint now has a key.
/// It runs even when this list is empty: a note is a statement about the whole
/// book, not about the rows this call happened to look at.
pub async fn clear_obsolete_notes(db: &mut Db) -> Result<u64, String> {
    let (note_table, blueprints) = (db.t(NOTES_TABLE), db.t("pokoin_pokemon_blueprints"));
    let sql = format!(
        r#"delete from {note_table} n
          where n.facet = 'ocr' and n.reason = 'no_picture'
            and exists (select 1 from {blueprints} b
                         where b.id = n.blueprint_id
                           and coalesce(nullif(b.cdn_object_key, ''), '') <> '')"#
    );
    let out = sqlx::query(&sql)
        .execute(&mut db.conn)
        .await
        .map_err(|error| db.why("the obsolete picture note clear failed", error))?;
    Ok(out.rows_affected())
}

/// `worklist layout`: one ct_id per line, same order, same cuts.
pub async fn layout(db: &mut Db, sets: &[String], limit: Option<i64>) -> Result<Vec<i64>, String> {
    let (cards, candidates, layouts) = (
        db.t("marketplace_cards"),
        db.t("marketplace_search_candidates"),
        db.t("marketplace_leftover_art_layouts"),
    );
    let set_filter = if sets.is_empty() {
        String::new()
    } else {
        "and c.set_name = any($1::text[])".to_string()
    };
    let sql = format!(
        r#"select c.ct_id
             from {cards} c
            where c.ct_id is not null
              and coalesce(nullif(c.item_kind, ''), 'single') = 'single'
              and coalesce(nullif(c.product_type, ''), 'card') = 'card'
              and exists (select 1 from {candidates} s
                           where s.ct_id = c.ct_id and coalesce(nullif(s.version, ''), '') <> '')
              and not exists (select 1 from {layouts} l where l.ct_id = c.ct_id)
              {set_filter}
            order by c.imported_at desc nulls last, c.ct_id"#
    );
    let mut query = sqlx::query(&sql);
    if !sets.is_empty() {
        query = query.bind(sets);
    }
    let rows = query
        .fetch_all(&mut db.conn)
        .await
        .map_err(|error| db.why("the layout work list failed", error))?;
    let mut ids: Vec<i64> = rows
        .iter()
        .filter_map(|row| row.try_get::<i64, _>("ct_id").ok())
        .collect();
    if let Some(n) = limit {
        ids.truncate(n as usize);
    }
    Ok(ids)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sql(mode: Mode) -> String {
        candidate_sql(&Schema::DEFAULT, mode, 0, true)
    }

    #[test]
    fn the_western_nationalities_are_one_shared_list() {
        // `french` is western work (`fill-missing-artists-from-ocr-io.js:30`); a
        // japanese, korean or indonesian print is footer work.
        assert_eq!(WESTERN.join(", "), "western, american, french");
        let in_list = "('western', 'american', 'french')";
        let full = sql(Mode::Full);
        let footer = sql(Mode::Footer);
        assert!(full.contains(in_list), "{full}");
        assert!(footer.contains(in_list), "{footer}");
        assert!(
            full.contains(&format!(
                "and lower(coalesce(e.nationality, '')) in {in_list}"
            )),
            "{full}"
        );
        assert!(
            footer.contains(&format!(
                "and not (lower(coalesce(e.nationality, '')) in {in_list})"
            )),
            "{footer}"
        );
        for nation in ["japanese", "korean", "indonesian", "thai", "vietnamese"] {
            assert!(!WESTERN.contains(&nation), "{nation} is footer work");
        }
    }

    #[test]
    fn a_thirty_day_old_missing_text_note_lists_the_card_again() {
        for (mode, facet) in [(Mode::Full, "ocr"), (Mode::Footer, "artist")] {
            let list = candidate_sql(&Schema::DEFAULT, mode, 0, true);
            assert!(list.contains(&format!("n.facet = '{facet}'")), "{list}");
            assert!(
                list.contains("n.reason not in ('no_ocr', 'no_illus_line')"),
                "{facet}"
            );
            assert!(
                list.contains("n.noted_at > now() - interval '30 days'"),
                "{facet}"
            );
            // The two verdicts are never given an expiry arm: a name nobody knows
            // waits for a human, and a missing picture waits for a picture.
            assert!(!list.contains("unknown_name"), "{facet}");
            assert!(!list.contains("no_picture"), "{facet}");
        }
    }

    #[test]
    fn without_the_notes_table_the_clause_is_absent_not_assumed() {
        let list = candidate_sql(&Schema::DEFAULT, Mode::Full, 0, false);
        assert!(!list.contains("pipeline_notes"), "{list}");
        assert!(!list.contains("noted_at"), "{list}");
    }

    #[test]
    fn both_lists_read_only_singles_in_the_schema_in_force() {
        let full = sql(Mode::Full);
        assert!(full.contains("\"public\".marketplace_cards c"), "{full}");
        assert!(
            full.contains("coalesce(nullif(c.item_kind, ''), 'single') = 'single'"),
            "{full}"
        );
        assert!(
            full.contains("coalesce(nullif(c.product_type, ''), 'card') = 'card'"),
            "{full}"
        );
        assert!(
            full.contains("order by c.imported_at desc nulls last, c.ct_id"),
            "{full}"
        );
        // Full asks for text, footer asks for a name; neither asks for both.
        assert!(full.contains("marketplace_card_ocr o"), "{full}");
        assert!(!full.contains("a.blueprint_id = c.ct_id"), "{full}");
        let footer = sql(Mode::Footer);
        assert!(
            footer.contains("marketplace_blueprint_artists a where a.blueprint_id = c.ct_id"),
            "{footer}"
        );
        assert!(!footer.contains("marketplace_card_ocr"), "{footer}");
        // A set filter is a bind parameter, never interpolated text.
        let scoped = candidate_sql(&Schema::DEFAULT, Mode::Full, 2, true);
        assert!(scoped.contains("c.set_name = any($1::text[])"), "{scoped}");
        assert!(!sql(Mode::Full).contains("any($1"), "no sets, no filter");
    }
}
