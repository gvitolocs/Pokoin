//! `pokoin-newset worklist ocr|layout`: the two lists the nightly hands to other
//! programs. Both are reads; only `worklist ocr --apply` writes, and only the
//! `ocr / no_picture` note for a blueprint that can never be OCR'd.

use std::path::Path;

use sqlx::Row;

use crate::args::Mode;
use crate::csvout;
use crate::db::Db;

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

/// The shared `from` and `where` shape. Every value is a bind parameter; only
/// table names are interpolated, and those come from `Db::t`.
fn candidate_sql(db: &Db, mode: Mode, sets: usize, with_notes: bool) -> String {
    let (cards, expansions, blueprints, artists, ocr, notes) = (
        db.t("marketplace_cards"),
        db.t("pokoin_pokemon_expansions"),
        db.t("pokoin_pokemon_blueprints"),
        db.t("marketplace_blueprint_artists"),
        db.t("marketplace_card_ocr"),
        db.t(crate::db::NOTES_TABLE),
    );
    let western = "lower(coalesce(e.nationality, '')) in ('western', 'american')";
    let nationality = match mode {
        // Sets with no expansions row at all count as unknown, so they are
        // footer work: the rule is "every other nationality, also empty or
        // unknown", not "the ones we recognisingly call japanese".
        Mode::Full => format!("and {western}"),
        Mode::Footer => format!("and not ({western})"),
    };
    let unstudied = match mode {
        Mode::Full => format!("and not exists (select 1 from {ocr} o where o.card_id = cast(coalesce(c.card_id, c.ct_id * 2) as text))"),
        Mode::Footer => format!("and not exists (select 1 from {artists} a where a.blueprint_id = c.ct_id)"),
    };
    let facet = match mode {
        Mode::Full => "ocr",
        Mode::Footer => "artist",
    };
    let unnoted = if with_notes {
        format!("and not exists (select 1 from {notes} n where n.blueprint_id = c.ct_id and n.facet = '{facet}')")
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
    let sql = candidate_sql(db, mode, sets.len(), with_notes);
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
