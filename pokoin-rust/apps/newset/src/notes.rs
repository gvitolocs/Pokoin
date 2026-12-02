//! The pipeline-notes half of migration 148: what this tool writes when it
//! leaves a card alone, and what it removes when the reason is gone.
//!
//! A note is written only when its `reason` or `detail` actually changed, so a
//! second run of the same command updates zero rows — that is what makes the
//! nightly replayable and `noted_at` worth reading.

use sqlx::Row;

use crate::db::Db;

pub const FACET_OCR: &str = "ocr";
pub const FACET_ARTIST: &str = "artist";

pub const REASON_NO_PICTURE: &str = "no_picture";
pub const REASON_NO_OCR: &str = "no_ocr";
pub const REASON_NO_ILLUS_LINE: &str = "no_illus_line";
pub const REASON_UNKNOWN_NAME: &str = "unknown_name";

/// `reason` is one of four fixed words and `detail` is a human-scale note; the
/// cap keeps a runaway OCR blob out of the table.
pub const DETAIL_MAX_CHARS: usize = 120;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Note {
    pub blueprint_id: i64,
    pub facet: &'static str,
    pub reason: &'static str,
    pub detail: String,
}

pub fn detail(value: &str) -> String {
    let flat = value.replace('\n', " ").trim().to_string();
    if flat.chars().count() <= DETAIL_MAX_CHARS {
        return flat;
    }
    flat.chars().take(DETAIL_MAX_CHARS).collect()
}

/// Notes are keyed by `(blueprint_id, facet)`, so the statement is one upsert.
/// The `where not exists` guard is the idempotence: a run that repeats the same
/// answer touches zero rows and leaves `noted_at` — "the last run that saw this"
/// — where it was. Every relation is schema-qualified by the caller, so the same
/// statement is correct against `public` and against a throwaway schema.
pub fn upsert_sql(table: &str) -> String {
    format!(
        r#"insert into {table} (blueprint_id, facet, reason, detail, noted_at)
select $1, $2, $3, $4, now()
 where not exists (select 1 from {table} old
                    where old.blueprint_id = $1
                      and old.facet = $2
                      and old.reason = $3
                      and old.detail = $4)
on conflict (blueprint_id, facet) do update
   set reason = excluded.reason, detail = excluded.detail, noted_at = now()"#
    )
}

/// Notes the run decided on.
pub async fn write(db: &mut Db, table: &str, notes: &[Note]) -> Result<usize, String> {
    let sql = upsert_sql(table);
    let mut changed = 0usize;
    for note in notes {
        let written = sqlx::query(&sql)
            .bind(note.blueprint_id)
            .bind(note.facet)
            .bind(note.reason)
            .bind(&note.detail)
            .execute(&mut db.conn)
            .await
            .map_err(|error| db.why("the note upsert failed", error))?;
        changed += written.rows_affected() as usize;
    }
    Ok(changed)
}

/// The artist notes this run no longer stands: the card gained an artist row.
pub fn stale_artist_sql(notes_table: &str, artists_table: &str) -> String {
    format!(
        r#"delete from {notes_table} n
          where n.facet = 'artist'
            and exists (select 1 from {artists_table} a
                         where a.blueprint_id = n.blueprint_id)"#
    )
}

pub async fn count_stale_artist(
    db: &mut Db,
    notes_table: &str,
    artists_table: &str,
) -> Result<i64, String> {
    let sql = format!(
        r#"select count(*) from {notes_table} n
          where n.facet = 'artist'
            and exists (select 1 from {artists_table} a where a.blueprint_id = n.blueprint_id)"#
    );
    let row = sqlx::query(&sql)
        .fetch_one(&mut db.conn)
        .await
        .map_err(|error| db.why("the stale note count failed", error))?;
    row.try_get::<i64, _>(0)
        .map_err(|error| db.why("the stale note count", error))
}

/// Drop them. Runs after the inserts, so a card accepted by this very run is
/// clean by the end of it.
pub async fn clear_stale_artist(
    db: &mut Db,
    notes_table: &str,
    artists_table: &str,
) -> Result<u64, String> {
    let result = sqlx::query(&stale_artist_sql(notes_table, artists_table))
        .execute(&mut db.conn)
        .await
        .map_err(|error| db.why("the stale note delete failed", error))?;
    Ok(result.rows_affected())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_detail_is_one_line_and_bounded() {
        assert_eq!(detail("  Kouki Saitou \n"), "Kouki Saitou");
        let long = "x".repeat(400);
        assert_eq!(detail(&long).chars().count(), DETAIL_MAX_CHARS);
        // Characters, not bytes: an accented credit is not cut in half.
        let accents = "é".repeat(200);
        assert_eq!(detail(&accents).chars().count(), DETAIL_MAX_CHARS);
    }

    #[test]
    fn the_upsert_only_touches_a_changed_answer() {
        let sql = upsert_sql("\"tst\".marketplace_card_pipeline_notes");
        assert!(
            sql.contains("\"tst\".marketplace_card_pipeline_notes"),
            "the table is schema-qualified, not left to the search path: {sql}"
        );
        assert!(
            sql.contains("on conflict (blueprint_id, facet) do update"),
            "{sql}"
        );
        assert!(
            sql.contains(
                "where not exists (select 1 from \"tst\".marketplace_card_pipeline_notes old"
            ),
            "an unchanged note must match zero source rows: {sql}"
        );
        assert!(sql.contains("and old.reason = $3"), "{sql}");
        assert!(sql.contains("and old.detail = $4"), "{sql}");
        assert!(sql.contains("noted_at = now()"), "{sql}");
    }

    #[test]
    fn a_note_is_removed_when_the_card_gained_an_artist() {
        let sql = stale_artist_sql(
            "\"public\".marketplace_card_pipeline_notes",
            "\"public\".marketplace_blueprint_artists",
        );
        assert!(
            sql.contains("delete from \"public\".marketplace_card_pipeline_notes"),
            "{sql}"
        );
        assert!(sql.contains("facet = 'artist'"), "{sql}");
        assert!(
            sql.contains("exists (select 1 from \"public\".marketplace_blueprint_artists"),
            "{sql}"
        );
    }
}
