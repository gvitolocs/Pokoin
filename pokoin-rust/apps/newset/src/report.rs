//! `pokoin-newset report`: what a set still lacks, and whether the nightly may
//! call it done.
//!
//! One aggregate read, grouped by set. The numbers are the work lists' own
//! questions asked backwards: an artist is missing, a note says why or nothing
//! says anything yet, OCR or a layout or a Cardmarket link has never arrived.

use chrono::NaiveDate;
use serde_json::json;
use sqlx::Row;

use crate::db::{Db, WESTERN};

/// A row of the report: one set, one day.
#[derive(Clone, Debug, Default)]
pub struct SetRow {
    pub set_name: String,
    pub nationality: String,
    pub singles: i64,
    pub without_artist: i64,
    pub noted: i64,
    pub note_no_ocr: i64,
    pub note_no_illus_line: i64,
    pub note_unknown_name: i64,
    pub note_no_picture: i64,
    /// Without an artist AND without an `artist` note: the only number that
    /// decides the exit status.
    pub unnoted: i64,
    pub empty_artist_row: i64,
    pub without_ocr: Option<i64>,
    pub without_layout: i64,
    pub without_version: i64,
    pub without_cm: i64,
}

impl SetRow {
    /// The nationalities the OCR work list is built for, from the same list the
    /// work list uses: `report` and `worklist ocr --mode full` must never disagree
    /// about which sets the OCR pass reads — `french` included
    /// (`fill-missing-artists-from-ocr-io.js:30`).
    pub fn is_western(&self) -> bool {
        WESTERN.contains(&self.nationality.as_str())
    }
}

/// The nightly's rule: a single with neither an artist nor a note means the
/// pipeline stopped without saying why.
pub fn exit_code(blocking: i64) -> i32 {
    if blocking > 0 {
        1
    } else {
        0
    }
}

pub fn blocking_total(rows: &[SetRow]) -> i64 {
    rows.iter().map(|row| row.unnoted).sum()
}

/// The report query, with three bind parameters and no assembled SQL:
/// `$1` the set list (empty means all), `$2` the window's first day, `$3`
/// whether that window applies at all — an explicit `--set` reports its sets
/// however old their last import was.
pub fn report_sql(db: &Db) -> String {
    let (cards, expansions, blueprints, artists, ocr, layouts, candidates, notes) = (
        db.t("marketplace_cards"),
        db.t("pokoin_pokemon_expansions"),
        db.t("pokoin_pokemon_blueprints"),
        db.t("marketplace_blueprint_artists"),
        db.t("marketplace_card_ocr"),
        db.t("marketplace_leftover_art_layouts"),
        db.t("marketplace_search_candidates"),
        db.t(crate::db::NOTES_TABLE),
    );
    let notes_join = if db.notes_exist {
        format!("left join {notes} n on n.blueprint_id = c.ct_id and n.facet = 'artist'")
    } else {
        String::new()
    };
    let reasons = if db.notes_exist {
        r#"count(*) filter (where a.blueprint_id is null and n.blueprint_id is not null) as noted,
                  count(*) filter (where a.blueprint_id is null and n.reason = 'no_ocr') as note_no_ocr,
                  count(*) filter (where a.blueprint_id is null and n.reason = 'no_illus_line') as note_no_illus_line,
                  count(*) filter (where a.blueprint_id is null and n.reason = 'unknown_name') as note_unknown_name,
                  count(*) filter (where a.blueprint_id is null and n.reason = 'no_picture') as note_no_picture,
                  count(*) filter (where a.blueprint_id is null and n.blueprint_id is null) as unnoted,"#
    } else {
        // No migration 152 yet: nothing is noted, so every card without an
        // artist is blocking. The report still answers its own question.
        "0 as noted, 0 as note_no_ocr, 0 as note_no_illus_line, 0 as note_unknown_name, 0 as note_no_picture, count(*) filter (where a.blueprint_id is null) as unnoted,"
    };
    let cm_links = db.t("pokoin_printing_cm_links");
    let cm_verified = db.t("marketplace_cm_verified_links");
    let cm_parsing = db.t("marketplace_cm_product_parsing");
    format!(
        r#"select coalesce(c.set_name, '') as set_name,
                  lower(coalesce(max(nullif(e.nationality, '')), '')) as nationality,
                  count(*) as singles,
                  count(*) filter (where a.blueprint_id is null) as without_artist,
                  {reasons}
                  count(*) filter (where a.blueprint_id is not null
                        and coalesce(nullif(a.artist, ''), nullif(a.illustrator, '')) is null)
                      as empty_artist_row,
                  count(*) filter (where not exists (
                        select 1 from {ocr} o
                         where o.card_id = cast(coalesce(c.card_id, c.ct_id * 2) as text))) as without_ocr,
                  count(*) filter (where not exists (
                        select 1 from {layouts} l where l.ct_id = c.ct_id)) as without_layout,
                  count(*) filter (where not exists (
                        select 1 from {candidates} s
                         where s.ct_id = c.ct_id and coalesce(nullif(s.version, ''), '') <> '')) as without_version,
                  count(*) filter (where not exists (
                        select 1 from {cm_links} p where p.public_id = coalesce(c.card_id, c.ct_id * 2))
                    and not exists (
                        select 1 from {cm_verified} v
                         where v.blueprint_id = c.ct_id
                           and v.confidence in ('verified', 'manual'))
                    and not exists (
                        select 1 from {cm_parsing} m
                         where m.blueprint_id = c.ct_id
                           and m.match_status in ('verified', 'manual'))
                    and coalesce(
                          case when jsonb_typeof(b.card_market_ids) = 'array'
                               then jsonb_array_length(b.card_market_ids) else -1 end, -1) <> 1)
                      as without_cm
             from {cards} c
             left join {expansions} e on e.name = c.set_name
             left join {blueprints} b on b.id = c.ct_id
             left join {artists} a on a.blueprint_id = c.ct_id
             {notes_join}
            where c.ct_id is not null
              and coalesce(nullif(c.item_kind, ''), 'single') = 'single'
              and coalesce(nullif(c.product_type, ''), 'card') = 'card'
              and ($1::text[] = '{{}}' or c.set_name = any($1::text[]))
            group by 1
            having (not $3::boolean or max(c.imported_at) >= $2::timestamptz)
            order by 1"#
    )
}

/// One set's counts.
pub async fn run(db: &mut Db, sets: &[String], since: NaiveDate) -> Result<Vec<SetRow>, String> {
    let sql = report_sql(db);
    let by_date = sets.is_empty();
    let query = sqlx::query(&sql)
        .bind(sets)
        // `2026-10-03T00:00:00+00`: the day itself counts, in UTC.
        .bind(format!("{since}T00:00:00+00"))
        .bind(by_date);
    let rows = query
        .fetch_all(&mut db.conn)
        .await
        .map_err(|error| db.why("the report query failed", error))?;
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let mut record = SetRow {
            set_name: row.try_get("set_name").unwrap_or_default(),
            nationality: row.try_get("nationality").unwrap_or_default(),
            singles: row.try_get("singles").unwrap_or_default(),
            without_artist: row.try_get("without_artist").unwrap_or_default(),
            noted: row.try_get("noted").unwrap_or_default(),
            note_no_ocr: row.try_get("note_no_ocr").unwrap_or_default(),
            note_no_illus_line: row.try_get("note_no_illus_line").unwrap_or_default(),
            note_unknown_name: row.try_get("note_unknown_name").unwrap_or_default(),
            note_no_picture: row.try_get("note_no_picture").unwrap_or_default(),
            unnoted: row.try_get("unnoted").unwrap_or_default(),
            empty_artist_row: row.try_get("empty_artist_row").unwrap_or_default(),
            without_layout: row.try_get("without_layout").unwrap_or_default(),
            without_version: row.try_get("without_version").unwrap_or_default(),
            without_cm: row.try_get("without_cm").unwrap_or_default(),
            without_ocr: None,
        };
        // The OCR column only means something for the sets the OCR pass reads.
        if record.is_western() {
            record.without_ocr = row.try_get("without_ocr").ok();
        }
        out.push(record);
    }
    Ok(out)
}

pub fn table(rows: &[SetRow]) -> String {
    let mut out = String::new();
    out.push_str(
        "set                                nat       singles  no-artist  noted  no_ocr  no_illus  unknown  no_pict  unnoted  empty-row  no-ocr-row  no-layout  no-version  no-cm\n",
    );
    for row in rows {
        let ocr = match row.without_ocr {
            Some(value) => value.to_string(),
            None => "-".to_string(),
        };
        out.push_str(&format!(
            "{:<32} {:<8} {:>9}  {:>9}  {:>6}  {:>7}  {:>9}  {:>8}  {:>7}  {:>7}  {:>10}  {:>11}  {:>10}  {:>11}  {:>6}\n",
            truncate(&row.set_name),
            if row.nationality.is_empty() { "-" } else { &row.nationality },
            row.singles,
            row.without_artist,
            row.noted,
            row.note_no_ocr,
            row.note_no_illus_line,
            row.note_unknown_name,
            row.note_no_picture,
            row.unnoted,
            row.empty_artist_row,
            ocr,
            row.without_layout,
            row.without_version,
            row.without_cm,
        ));
    }
    out
}

fn truncate(value: &str) -> String {
    let mut out: String = value.chars().take(32).collect();
    if out.chars().count() < value.chars().count() {
        out.pop();
        out.push('…');
    }
    out
}

pub fn json(rows: &[SetRow], since: NaiveDate) -> String {
    let totals: SetRow = rows.iter().fold(SetRow::default(), |mut acc, row| {
        acc.singles += row.singles;
        acc.without_artist += row.without_artist;
        acc.noted += row.noted;
        acc.note_no_ocr += row.note_no_ocr;
        acc.note_no_illus_line += row.note_no_illus_line;
        acc.note_unknown_name += row.note_unknown_name;
        acc.note_no_picture += row.note_no_picture;
        acc.unnoted += row.unnoted;
        acc.empty_artist_row += row.empty_artist_row;
        acc.without_layout += row.without_layout;
        acc.without_version += row.without_version;
        acc.without_cm += row.without_cm;
        if let Some(value) = row.without_ocr {
            acc.without_ocr = Some(acc.without_ocr.unwrap_or(0) + value);
        }
        acc
    });
    let one = |row: &SetRow| {
        json!({
            "set": row.set_name,
            "nationality": row.nationality,
            "singles": row.singles,
            "without_artist": row.without_artist,
            "noted": row.noted,
            "note_no_ocr": row.note_no_ocr,
            "note_no_illus_line": row.note_no_illus_line,
            "note_unknown_name": row.note_unknown_name,
            "note_no_picture": row.note_no_picture,
            "unnoted": row.unnoted,
            "empty_artist_row": row.empty_artist_row,
            "without_ocr": row.without_ocr,
            "without_layout": row.without_layout,
            "without_version": row.without_version,
            "without_cm": row.without_cm,
        })
    };
    let payload = json!({
        "since": since.to_string(),
        "sets": rows.iter().map(one).collect::<Vec<_>>(),
        "totals": one(&totals),
        "blocking": blocking_total(rows),
        "exit": exit_code(blocking_total(rows)),
    });
    payload.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(unnoted: i64) -> SetRow {
        SetRow {
            set_name: "Set".into(),
            unnoted,
            ..SetRow::default()
        }
    }

    #[test]
    fn a_card_with_neither_artist_nor_note_blocks_the_run() {
        assert_eq!(exit_code(0), 0, "every card is answered");
        assert_eq!(exit_code(1), 1, "one silent card is enough");
        assert_eq!(blocking_total(&[row(3), row(0), row(2)]), 5);
        assert_eq!(exit_code(blocking_total(&[row(3), row(0)])), 1);
        assert_eq!(exit_code(blocking_total(&[row(0)])), 0);
        assert_eq!(
            blocking_total(&[]),
            0,
            "nothing reported is nothing blocked"
        );
    }

    #[test]
    fn only_western_sets_are_asked_for_an_ocr_row() {
        let mut western = row(0);
        western.nationality = "western".into();
        western.without_ocr = Some(4);
        assert_eq!(table(&[western.clone()]).lines().count(), 2);
        let mut japanese = row(0);
        japanese.nationality = "japanese".into();
        let line = table(&[japanese])
            .lines()
            .last()
            .unwrap_or_default()
            .to_string();
        assert!(
            line.contains(" - "),
            "a non-western set shows no OCR column: {line}"
        );
        assert!(!line.contains(" 4 "), "{line}");
        let west = table(&[western.clone()])
            .lines()
            .last()
            .unwrap_or_default()
            .to_string();
        assert!(
            west.contains(" 4 "),
            "a western set counts its missing OCR rows: {west}"
        );
        assert!(western.is_western());
        let mut american = row(0);
        american.nationality = "american".into();
        assert!(american.is_western());
        let mut unknown = row(0);
        assert!(!unknown.is_western(), "an empty nationality is not western");
        unknown.nationality = "japanese".into();
        assert!(!unknown.is_western());
    }

    #[test]
    fn french_is_western_work_too() {
        // `scripts/fill-missing-artists-from-ocr-io.js:30` counts a french print
        // with the western ones, so the report asks for its OCR row as well.
        let mut french = row(0);
        french.nationality = "french".into();
        french.without_ocr = Some(7);
        assert!(french.is_western());
        let line = table(&[french])
            .lines()
            .last()
            .unwrap_or_default()
            .to_string();
        assert!(line.contains(" 7 "), "the OCR column is printed: {line}");
        for other in ["japanese", "korean", "indonesian", ""] {
            let mut nation = row(0);
            nation.nationality = other.into();
            assert!(!nation.is_western(), "{other} is not western");
        }
    }

    #[test]
    fn a_long_set_name_is_cut_not_wrapped() {
        let long = truncate("Pokémon Center Large Size Pikachu & Friends Collection");
        assert_eq!(long.chars().count(), 32);
        assert!(long.ends_with('…'), "{long}");
    }

    #[test]
    fn the_json_carries_the_same_numbers_as_the_table() {
        let mut first = row(2);
        first.set_name = "A".into();
        first.singles = 10;
        first.nationality = "western".into();
        first.without_ocr = Some(3);
        let payload: serde_json::Value = serde_json::from_str(&json(&[first], since())).unwrap();
        assert_eq!(payload["blocking"], json!(2));
        assert_eq!(payload["exit"], json!(1));
        assert_eq!(payload["totals"]["singles"], json!(10));
        assert_eq!(payload["totals"]["without_ocr"], json!(3));
        assert_eq!(payload["sets"][0]["set"], json!("A"));
        assert_eq!(payload["since"], json!("2026-10-03"));
    }

    fn since() -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 10, 3).unwrap()
    }
}
