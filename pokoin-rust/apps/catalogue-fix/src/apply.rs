//! One card in one transaction: the locks, the comparison with the list, the three
//! rows a correction writes, and the counts of the address rows that share a slug.
//!
//! A card the list no longer describes is refused and the run goes on to the next.
//! A database error on one card rolls that card back, counts as refused, and the run
//! goes on. A connection that is gone, or an undo file that cannot be written, stops
//! the run: every card after it would fail the same way.
//!
//! The statements are in [`crate::sql`] and the nine columns come from
//! [`crate::derive`]. The new `expansion` is copied whole from another source row of
//! this database and never built here.

use sqlx::postgres::PgRow;
use sqlx::Row;

use crate::db::Db;
use crate::derive::{self, Nine};
use crate::list::{Card, Field, Line, SetRef, FIELD_NAME, FIELD_SET};
use crate::report::{self, Status};
use crate::sql;
use crate::undo::Undo;

/// The refusal reasons, in the words the run prints. A refused card never stops the
/// others: its transaction is rolled back and the run goes on to the next one.
const NO_SOURCE: &str = "no source row";
const NO_CANDIDATE: &str = "no candidate row";
const NO_ADDRESS: &str = "no address row";
const CHANGED: &str = "changed since the list was made";
const EDITED: &str = "edited by hand";
const NO_DONOR: &str = "we hold no card of that set yet";
const NOT_ONE: &str = "the write did not change exactly one row";

/// What the run says about one card, and the set names it leaves behind for the
/// refresh that follows the last card.
pub struct Outcome {
    pub row: report::Row,
    pub sets: Vec<String>,
}

/// The verdict of one card, before it is printed.
struct Verdict {
    status: Status,
    sets: Vec<String>,
}

/// Why a card stopped. A refusal is the card's own; a fatal reason ends the run.
#[derive(Debug)]
enum Stop {
    Refused(String),
    Fatal(String),
}

/// What the list asks for and the card does not already hold.
struct Change {
    /// The new name, when the card holds the name the list says is stored there.
    name: Option<String>,
    /// The new set id, when the card holds the set id the list says is stored there.
    set_id: Option<i64>,
    /// The name of the set the card leaves, for `marketplace_refresh_set_order`.
    old_set: Option<String>,
    /// The name of the set the card takes.
    new_set: Option<String>,
    /// The rarity keys the stored text was projected with.
    keys: Vec<String>,
    /// The source row the new `expansion` is copied whole from.
    donor: Option<Donor>,
}

impl Change {
    /// Nothing to write: the card already holds what the list asks for.
    fn quiet(&self) -> bool {
        self.name.is_none() && self.set_id.is_none()
    }
}

/// A source row of this database that is in the set the card takes.
struct Donor {
    id: i64,
    /// The name its `expansion` carries.
    name: String,
}

/// The source row as it is now, which is what the comparison is against.
struct Source {
    name: String,
    expansion_id: Option<i32>,
    old_set: Option<String>,
}

/// One card, in one transaction. The undo lines are on disk and synced before the
/// commit, so a card whose commit failed leaves an undo line that says `already right`
/// when the file is run back as a list.
pub async fn card(
    db: &mut Db,
    card: &Card,
    apply: bool,
    undo: &mut Undo,
) -> Result<Outcome, String> {
    let mut row = report::asked(card);
    if apply {
        db.begin().await?;
    } else {
        db.savepoint().await?;
    }
    let verdict = match work(db, card, apply, undo).await {
        Ok(verdict) => verdict,
        Err(Stop::Refused(reason)) => {
            close(db, apply, false).await?;
            row.status = Status::Refused;
            row.reason = Some(reason);
            return Ok(Outcome {
                row,
                sets: Vec::new(),
            });
        }
        Err(Stop::Fatal(why)) => {
            close(db, apply, false).await?;
            return Err(why);
        }
    };
    let wrote = verdict.status == Status::Changed;
    close(db, apply, wrote).await?;
    row.status = verdict.status;
    Ok(Outcome {
        row,
        sets: verdict.sets,
    })
}

/// End the card's work. A dry run has no transaction of its own: the whole run is one
/// read-only one that `lib` closes, so the card only takes its savepoint back, and a
/// statement that aborted the transaction cannot stop the next card.
async fn close(db: &mut Db, apply: bool, wrote: bool) -> Result<(), String> {
    if !apply {
        return db.rollback_to().await;
    }
    if wrote {
        db.commit().await
    } else {
        db.rollback().await
    }
}

/// One card, end to end. Every read and every write happens in the transaction `card`
/// opened, so a failure here leaves nothing behind.
async fn work(db: &mut Db, card: &Card, apply: bool, undo: &mut Undo) -> Result<Verdict, Stop> {
    let held = source_row(db, card, apply).await?;
    let stored = candidate_row(db, card, apply).await?;
    let old_slug = address_row(db, card).await?;
    let mut change = compare(card, &held.name, held.expansion_id)?;
    if change.quiet() {
        return Ok(Verdict {
            status: Status::AlreadyRight,
            sets: Vec::new(),
        });
    }
    change.keys = projected(db, card, &stored).await?;
    // A set line that already matches is not a set correction, so no donor is asked for.
    if let Some(set) = asked_set(card).filter(|_| change.set_id.is_some()) {
        let found = donor(db, card, set).await?;
        change.old_set = held.old_set;
        let name = match &set.name {
            Some(name) => name.clone(),
            None => found.name.clone(),
        };
        change.new_set = Some(name);
        change.donor = Some(found);
    }
    if let Err(why) = undo.record(&undo_lines(card, &change)) {
        return Err(Stop::Fatal(why));
    }
    let mut sets: Vec<String> = Vec::new();
    if apply {
        write_source(db, card, &change).await?;
        write_candidate(db, card, &change).await?;
        let fresh = write_address(db, card).await?;
        write_groups(db, &old_slug, &fresh).await?;
        if let Some(old) = &change.old_set {
            sets.push(old.clone());
        }
        if let Some(new) = &change.new_set {
            sets.push(new.clone());
        }
    }
    let status = match apply {
        true => Status::Changed,
        false => Status::WouldChange,
    };
    Ok(Verdict { status, sets })
}

/// The lines of this card that the run corrects. An undo line for a field the card
/// already held would turn into a new correction when the undo file is run back.
fn undo_lines(card: &Card, change: &Change) -> Vec<Line> {
    let name = change.name.is_some();
    let set = change.set_id.is_some();
    let mut out: Vec<Line> = Vec::new();
    for line in &card.lines {
        let kind = line.field.kind();
        if (name && kind == FIELD_NAME) || (set && kind == FIELD_SET) {
            out.push(line.clone());
        }
    }
    out
}

/// The set the list asks for, when the card has a set line.
fn asked_set(card: &Card) -> Option<&SetRef> {
    match card.field(FIELD_SET) {
        Some(Field::Set { theirs, .. }) => Some(theirs),
        _ => None,
    }
}

/// What the list asks for that the card does not already hold. A value that is
/// neither `ours` nor `theirs` means the card changed since the list was made.
fn compare(card: &Card, held_name: &str, held_set: Option<i32>) -> Result<Change, Stop> {
    let name = name_change(card, held_name)?;
    let set_id = set_change(card, held_set)?;
    Ok(Change {
        name,
        set_id,
        old_set: None,
        new_set: None,
        keys: Vec::new(),
        donor: None,
    })
}

/// The name to write, when the card holds the name the list says is stored there and
/// does not already hold the name the list asks for. Both are compared trimmed.
fn name_change(card: &Card, held: &str) -> Result<Option<String>, Stop> {
    match card.field(FIELD_NAME) {
        Some(Field::Name { ours, theirs }) => {
            let held = held.trim();
            if held == theirs.trim() {
                return Ok(None);
            }
            if held != ours.trim() {
                return Err(Stop::Refused(CHANGED.to_string()));
            }
            Ok(Some(theirs.clone()))
        }
        _ => Ok(None),
    }
}

/// The set id to write, when the card holds the set id the list says is stored there
/// and does not already hold the set id the list asks for.
fn set_change(card: &Card, held: Option<i32>) -> Result<Option<i64>, Stop> {
    match card.field(FIELD_SET) {
        Some(Field::Set { ours, theirs }) => {
            let held = held.map(i64::from);
            if held == Some(theirs.id) {
                return Ok(None);
            }
            if held != Some(ours.id) {
                return Err(Stop::Refused(CHANGED.to_string()));
            }
            Ok(Some(theirs.id))
        }
        _ => Ok(None),
    }
}

/// The rarity keys the stored text was projected with: the stored nine is compared
/// with both lists, and the list that matches is the one used for the new text. A row
/// that matches neither was edited by hand.
async fn projected(db: &mut Db, card: &Card, stored: &Nine) -> Result<Vec<String>, Stop> {
    let source = db.source();
    let read = sql::derived_sql(&source);
    let lists = rarity_lists(db);
    for keys in lists {
        let query = sqlx::query(&read).bind(&keys).bind(card.id);
        let found = query.fetch_optional(&mut db.conn).await;
        let derived = match found {
            Ok(row) => row,
            Err(error) => return Err(stop(db, "cannot derive the nine", error)),
        };
        let row = match derived {
            Some(row) => row,
            None => return Err(Stop::Refused(NO_SOURCE.to_string())),
        };
        let nine = match Nine::read(&row) {
            Ok(nine) => nine,
            Err(why) => return Err(Stop::Refused(why)),
        };
        if nine == *stored {
            return Ok(keys);
        }
    }
    Err(Stop::Refused(EDITED.to_string()))
}

/// The two rarity lists that were in use, in the order they are tried.
fn rarity_lists(db: &Db) -> Vec<Vec<String>> {
    let game = db.rarity_keys();
    let keys = derive::SATELLITE_RARITY_KEYS;
    let satellite = keys.iter().map(|key| key.to_string()).collect();
    vec![game, satellite]
}

/// The source row as it is now, locked when the run is going to write it.
async fn source_row(db: &mut Db, card: &Card, apply: bool) -> Result<Source, Stop> {
    let source = db.source();
    let read = sql::source_read(&source, apply);
    let found = sqlx::query(&read)
        .bind(card.id)
        .fetch_optional(&mut db.conn)
        .await;
    let row = match found {
        Ok(row) => row,
        Err(error) => return Err(stop(db, "cannot read the source row", error)),
    };
    let row = match row {
        Some(row) => row,
        None => return Err(Stop::Refused(NO_SOURCE.to_string())),
    };
    let name = column_text(db, &row, "name")?;
    let held = column_number(db, &row, "expansion_id")?;
    let old_set = column_optional(db, &row, "old_set")?;
    Ok(Source {
        name,
        expansion_id: held,
        old_set,
    })
}

/// The nine columns the candidate row holds now, locked when the run is going to
/// write them.
async fn candidate_row(db: &mut Db, card: &Card, apply: bool) -> Result<Nine, Stop> {
    let candidates = db.candidates();
    let read = sql::candidate_read(&candidates, apply);
    let found = sqlx::query(&read)
        .bind(card.id)
        .fetch_optional(&mut db.conn)
        .await;
    let row = match found {
        Ok(row) => row,
        Err(error) => return Err(stop(db, "cannot read the candidate row", error)),
    };
    let row = match row {
        Some(row) => row,
        None => return Err(Stop::Refused(NO_CANDIDATE.to_string())),
    };
    match Nine::read(&row) {
        Ok(nine) => Ok(nine),
        Err(why) => Err(Stop::Refused(why)),
    }
}

/// The slug the address row holds now, which is what the group counts are keyed by.
async fn address_row(db: &mut Db, card: &Card) -> Result<String, Stop> {
    let card_urls = db.card_urls();
    let read = sql::address_read(&card_urls);
    let found = sqlx::query(&read)
        .bind(card.id)
        .fetch_optional(&mut db.conn)
        .await;
    let row = match found {
        Ok(row) => row,
        Err(error) => return Err(stop(db, "cannot read the address row", error)),
    };
    match row {
        Some(row) => column_text(db, &row, "canonical_slug"),
        None => Err(Stop::Refused(NO_ADDRESS.to_string())),
    }
}

/// A source row of this database that is in the set the card takes. The newest one
/// wins, and the name the list gave has to be the one it carries.
async fn donor(db: &mut Db, card: &Card, target: &SetRef) -> Result<Donor, Stop> {
    let source = db.source();
    let read = sql::donor_read(&source);
    let name = match &target.name {
        Some(name) => name.clone(),
        None => String::new(),
    };
    let query = sqlx::query(&read).bind(card.id).bind(target.id).bind(&name);
    let found = query.fetch_optional(&mut db.conn).await;
    let row = match found {
        Ok(row) => row,
        Err(error) => return Err(stop(db, "cannot find a card of that set", error)),
    };
    let row = match row {
        Some(row) => row,
        None => return Err(Stop::Refused(NO_DONOR.to_string())),
    };
    let id = match column_bigint(db, &row, "id")? {
        Some(id) => id,
        None => return Err(Stop::Refused(NO_DONOR.to_string())),
    };
    let name = column_text(db, &row, "name")?;
    Ok(Donor { id, name })
}

/// A text column, NULL as the empty string.
fn column_text(db: &Db, row: &PgRow, column: &str) -> Result<String, Stop> {
    let value = row.try_get::<Option<String>, _>(column);
    match value {
        Ok(Some(text)) => Ok(text),
        Ok(None) => Ok(String::new()),
        Err(error) => Err(stop(db, "cannot read a column", error)),
    }
}

/// A text column that may be NULL, as an `Option`.
fn column_optional(db: &Db, row: &PgRow, column: &str) -> Result<Option<String>, Stop> {
    let value = row.try_get::<Option<String>, _>(column);
    match value {
        Ok(text) => Ok(text),
        Err(error) => Err(stop(db, "cannot read a column", error)),
    }
}

/// An integer column that may be NULL, as an `Option`. `expansion_id` is `integer`
/// while the list's set id is an `i64`, so the call site widens it.
fn column_number(db: &Db, row: &PgRow, column: &str) -> Result<Option<i32>, Stop> {
    let value = row.try_get::<Option<i32>, _>(column);
    match value {
        Ok(number) => Ok(number),
        Err(error) => Err(stop(db, "cannot read a column", error)),
    }
}

/// A `bigint` column, as an `Option`: the blueprint id is one and `expansion_id` is not.
fn column_bigint(db: &Db, row: &PgRow, column: &str) -> Result<Option<i64>, Stop> {
    let value = row.try_get::<Option<i64>, _>(column);
    match value {
        Ok(number) => Ok(number),
        Err(error) => Err(stop(db, "cannot read a column", error)),
    }
}

/// Every single-row update must change exactly one row. Anything else means the card
/// is not the one the list described, so it is refused and rolled back.
fn require_one_row(
    db: &Db,
    action: &str,
    outcome: Result<sqlx::postgres::PgQueryResult, sqlx::Error>,
) -> Result<(), Stop> {
    let changed = match outcome {
        Ok(result) => result.rows_affected(),
        Err(error) => return Err(stop(db, action, error)),
    };
    match changed {
        1 => Ok(()),
        _ => Err(Stop::Refused(NOT_ONE.to_string())),
    }
}

/// A database error on one card: a refusal when the statement itself is at fault, and
/// a reason to stop the run when the connection is gone.
fn stop(db: &Db, action: &str, error: sqlx::Error) -> Stop {
    let refused = matches!(&error, sqlx::Error::Database(_));
    let message = db.why(action, error);
    match refused {
        true => Stop::Refused(message),
        false => Stop::Fatal(message),
    }
}

/// The source row and nothing else in it, for the shape of the correction: a name, a
/// set, or both.
async fn write_source(db: &mut Db, card: &Card, change: &Change) -> Result<(), Stop> {
    let source = db.source();
    let write = match (change.name.as_deref(), change.set_id) {
        (Some(_), Some(_)) => sql::both_write(&source),
        (Some(_), None) => sql::name_write(&source),
        (None, Some(_)) => sql::set_write(&source),
        (None, None) => return Ok(()),
    };
    let query = match (change.name.as_deref(), change.set_id) {
        (Some(name), Some(id)) => {
            let found = donor_id(change)?;
            sqlx::query(&write)
                .bind(card.id)
                .bind(name)
                .bind(id)
                .bind(found)
        }
        (Some(name), None) => sqlx::query(&write).bind(card.id).bind(name),
        (None, Some(id)) => {
            let found = donor_id(change)?;
            sqlx::query(&write).bind(card.id).bind(id).bind(found)
        }
        (None, None) => return Ok(()),
    };
    let outcome = query.execute(&mut db.conn).await;
    require_one_row(db, "cannot write the source row", outcome)
}

/// The source row's `expansion` is copied from the donor row, so the donor has to be
/// there before the write.
fn donor_id(change: &Change) -> Result<i64, Stop> {
    match &change.donor {
        Some(found) => Ok(found.id),
        None => Err(Stop::Refused(NO_DONOR.to_string())),
    }
}

/// The candidate row: exactly the nine columns of the projection, computed from the
/// source row as it is now, and `projected_at`.
async fn write_candidate(db: &mut Db, card: &Card, change: &Change) -> Result<(), Stop> {
    let candidates = db.candidates();
    let source = db.source();
    let write = sql::candidate_write(&candidates, &source);
    let query = sqlx::query(&write).bind(&change.keys).bind(card.id);
    let outcome = query.execute(&mut db.conn).await;
    require_one_row(db, "cannot write the candidate row", outcome)
}

/// The address row: the name, the set, the slug and the path the projection would
/// write for the candidate row as it is now, and the times.
async fn write_address(db: &mut Db, card: &Card) -> Result<String, Stop> {
    let candidates = db.candidates();
    let card_urls = db.card_urls();
    let write = sql::address_write(&candidates, &card_urls);
    let query = sqlx::query(&write).bind(card.id);
    let outcome = query.execute(&mut db.conn).await;
    require_one_row(db, "cannot write the address row", outcome)?;
    let fresh = address_row(db, card).await?;
    Ok(fresh)
}

/// `is_unique` and `duplicate_group_size` for every address row that shares the old or
/// the new slug, so a card that moved away from a slug is not left holding its count.
async fn write_groups(db: &mut Db, old: &str, fresh: &str) -> Result<(), Stop> {
    let card_urls = db.card_urls();
    let write = sql::groups_write(&card_urls);
    let slugs = vec![old.to_string(), fresh.to_string()];
    let query = sqlx::query(&write).bind(&slugs);
    let outcome = query.execute(&mut db.conn).await;
    match outcome {
        Ok(_) => Ok(()),
        Err(error) => Err(stop(db, "cannot count the address rows", error)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::list::{cards, parse_text, HEADER};

    /// One card of a list, parsed the way the run parses it.
    fn one(body: &str) -> Card {
        let text = format!("{HEADER}\n{body}");
        let lines = parse_text(&text).expect("the list parses");
        let grouped = cards(&lines);
        grouped[0].clone()
    }

    #[test]
    fn a_card_the_list_no_longer_describes_is_refused() {
        let card = one("12\tname\tOld Name\tNew Name\t12\t7");
        let refused = compare(&card, "Something Else", None);
        let reason = match refused {
            Err(Stop::Refused(reason)) => reason,
            _ => panic!("the card should be refused"),
        };
        assert_eq!(reason, CHANGED);
        let held = compare(&card, "New Name", None).expect("the card already holds it");
        assert!(held.quiet(), "the card already holds the new name");
        let moved = compare(&card, "Old Name", None).expect("the list describes it");
        assert_eq!(moved.name.as_deref(), Some("New Name"));
    }

    #[test]
    fn a_set_the_card_is_already_in_is_left_alone() {
        let card = one("12\tset\t7\t9\t12\t7");
        let quiet = compare(&card, "Old Name", Some(9)).expect("the list parses");
        assert!(quiet.quiet(), "the card is already in set 9");
        let moved = compare(&card, "Old Name", Some(7)).expect("the list parses");
        assert_eq!(moved.set_id, Some(9));
        let refused = compare(&card, "Old Name", Some(8));
        match refused {
            Err(Stop::Refused(reason)) => assert_eq!(reason, CHANGED),
            _ => panic!("the card should be refused"),
        }
    }

    #[test]
    fn only_the_corrected_fields_go_into_the_undo_file() {
        let card = one("12\tname\tOld Name\tNew Name\t12\t7\n12\tset\t7\t9\t12\t7");
        let mut name_only = Change {
            name: Some("New Name".to_string()),
            set_id: None,
            old_set: None,
            new_set: None,
            keys: Vec::new(),
            donor: None,
        };
        let lines = undo_lines(&card, &name_only);
        assert_eq!(lines.len(), 1, "the set is not corrected");
        assert_eq!(lines[0].field.kind(), FIELD_NAME);
        name_only.set_id = Some(9);
        let both = undo_lines(&card, &name_only);
        assert_eq!(both.len(), 2, "both fields are corrected");
    }
}
