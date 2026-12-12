//! The reviewed `<database>-differences.tsv`: one line per correction, the header
//! `id<TAB>field<TAB>ours<TAB>theirs<TAB>card<TAB>setId`.
//!
//! The whole file is read and checked before the database is opened, so every
//! refusal names its line and nothing has been read yet. Lines that share an `id`
//! are one card and are applied together, in one transaction.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

/// The first line of the list, verbatim.
pub const HEADER: &str = "id\tfield\tours\ttheirs\tcard\tsetId";
const COLUMNS: usize = 6;

pub const FIELD_NAME: &str = "name";
pub const FIELD_SET: &str = "set";
pub const FIELD_NUMBER: &str = "number";

/// A set as the list writes it: an id, and the name when the line gives one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SetRef {
    pub id: i64,
    pub name: Option<String>,
}

impl SetRef {
    /// The id, with the name behind a space when the list gave one.
    pub fn text(&self) -> String {
        let id = self.id;
        match &self.name {
            Some(name) => format!("{id} {name}"),
            None => id.to_string(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Field {
    Name { ours: String, theirs: String },
    Set { ours: SetRef, theirs: SetRef },
}

impl Field {
    /// `name` or `set`.
    pub fn kind(&self) -> &'static str {
        match self {
            Field::Name { .. } => FIELD_NAME,
            Field::Set { .. } => FIELD_SET,
        }
    }

    /// The value the list says is stored there, in the shape the list wrote it.
    pub fn ours(&self) -> String {
        match self {
            Field::Name { ours, .. } => ours.clone(),
            Field::Set { ours, .. } => ours.text(),
        }
    }

    /// The value the list says should be stored there.
    pub fn theirs(&self) -> String {
        match self {
            Field::Name { theirs, .. } => theirs.clone(),
            Field::Set { theirs, .. } => theirs.text(),
        }
    }
}

/// One line of the list, with the line it was found on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Line {
    pub number: usize,
    pub id: i64,
    pub field: Field,
    pub card: String,
    pub set_id: String,
}

/// The lines that share an `id`: one card, applied in one transaction.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Card {
    pub id: i64,
    pub lines: Vec<Line>,
}

impl Card {
    /// The line of this card for one field, when the list has one.
    pub fn field(&self, kind: &str) -> Option<&Field> {
        for line in &self.lines {
            if line.field.kind() == kind {
                return Some(&line.field);
            }
        }
        None
    }
}

/// Read the list at `path` in full. Nothing has touched the database yet.
pub fn parse_file(path: &Path) -> Result<Vec<Line>, String> {
    let read = fs::read_to_string(path);
    match read {
        Ok(text) => parse_text(&text),
        Err(error) => Err(cannot_read(path, error)),
    }
}

fn cannot_read(path: &Path, error: std::io::Error) -> String {
    format!("cannot read the list {}: {error}", path.display())
}

/// Check the header, then every line, then the doubled (id, field) pairs.
pub fn parse_text(text: &str) -> Result<Vec<Line>, String> {
    let mut rows = text.lines();
    let header = rows.next().unwrap_or_default();
    if header != HEADER {
        return Err(format!(
            "line 1: the header is not `{HEADER}`, tab separated"
        ));
    }
    let mut lines: Vec<Line> = Vec::new();
    let mut seen: BTreeMap<(i64, &'static str), usize> = BTreeMap::new();
    for (offset, row) in rows.enumerate() {
        let number = offset + 2;
        let line = parse_line(number, row)?;
        let id = line.id;
        let kind = line.field.kind();
        if let Some(first) = seen.insert((id, kind), number) {
            return Err(format!(
                "line {number}: the card {id} {kind} was already listed on line {first}"
            ));
        }
        lines.push(line);
    }
    Ok(lines)
}

/// Group the lines by id, in the order the list mentions each card first.
pub fn cards(lines: &[Line]) -> Vec<Card> {
    let mut order: Vec<i64> = Vec::new();
    let mut grouped: BTreeMap<i64, Vec<Line>> = BTreeMap::new();
    for line in lines {
        if !grouped.contains_key(&line.id) {
            order.push(line.id);
        }
        let slot = grouped.entry(line.id).or_default();
        slot.push(line.clone());
    }
    let mut cards: Vec<Card> = Vec::new();
    for id in order {
        let held = grouped.remove(&id).unwrap_or_default();
        cards.push(Card { id, lines: held });
    }
    cards
}

fn parse_line(number: usize, row: &str) -> Result<Line, String> {
    let columns: Vec<&str> = row.split('\t').collect();
    let count = columns.len();
    if count != COLUMNS {
        return Err(format!(
            "line {number}: {count} columns, the list has {COLUMNS}"
        ));
    }
    let id = columns[0];
    let field = columns[1];
    let ours = columns[2];
    let theirs = columns[3];
    let card = columns[4];
    let set_id = columns[5];
    let id = positive(number, "id", id)?;
    let field = parse_field(number, field, ours, theirs)?;
    Ok(Line {
        number,
        id,
        field,
        card: card.to_string(),
        set_id: set_id.to_string(),
    })
}

fn parse_field(number: usize, value: &str, ours: &str, theirs: &str) -> Result<Field, String> {
    if value == FIELD_NUMBER {
        return Err(format!(
            "line {number}: the field `number` is not corrected here"
        ));
    }
    if value != FIELD_NAME && value != FIELD_SET {
        return Err(format!(
            "line {number}: the field `{value}` is not name or set"
        ));
    }
    if theirs.is_empty() {
        return Err(format!(
            "line {number}: the field {value} has an empty `theirs`"
        ));
    }
    if value == FIELD_NAME {
        return Ok(Field::Name {
            ours: ours.to_string(),
            theirs: theirs.to_string(),
        });
    }
    Ok(Field::Set {
        ours: parse_set(number, "ours", ours)?,
        theirs: parse_set(number, "theirs", theirs)?,
    })
}

/// `42`, or `42 Base Set`: the id first, then a space and the name when there is one.
fn parse_set(number: usize, what: &str, column: &str) -> Result<SetRef, String> {
    let mut parts = column.splitn(2, ' ');
    let head = parts.next().unwrap_or_default();
    let id = positive(number, what, head)?;
    let tail = parts.next().unwrap_or_default();
    let name = match tail.trim() {
        "" => None,
        text => Some(text.to_string()),
    };
    Ok(SetRef { id, name })
}

fn positive(number: usize, what: &str, value: &str) -> Result<i64, String> {
    match value.parse::<i64>() {
        Ok(parsed) if parsed > 0 => Ok(parsed),
        Ok(parsed) => Err(format!(
            "line {number}: the {what} `{value}` is {parsed}, not a positive whole number"
        )),
        Err(_) => Err(format!(
            "line {number}: the {what} `{value}` is not a positive whole number"
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(rows: &[&str]) -> String {
        let mut all = vec![HEADER];
        all.extend_from_slice(rows);
        all.join("\n")
    }

    /// A list that must not parse, and the words its refusal is expected to carry.
    fn refused(list: &str, why: &str) -> String {
        let parsed = parse_text(list);
        parsed.expect_err(why)
    }

    #[test]
    fn a_good_list_parses_and_groups_by_id() {
        let listed = text(&[
            "12\tname\tBlastoise\tBlastoise ex\t12\t1",
            "13\tset\t7 Charizard\t9 Base Set\t13\t7",
            "12\tset\t7 Charizard\t9 Base Set\t12\t7",
        ]);
        let lines = parse_text(&listed).expect("the list parses");
        assert_eq!(lines.len(), 3);
        let grouped = cards(&lines);
        assert_eq!(grouped.len(), 2, "12 appears twice and 13 once");
        assert_eq!(grouped[0].id, 12, "the first mention keeps the order");
        assert_eq!(grouped[0].lines.len(), 2);
        assert_eq!(grouped[1].id, 13);
        assert_eq!(grouped[1].lines.len(), 1);
        let name = grouped[0].field(FIELD_NAME).expect("the name line");
        assert_eq!(name.kind(), FIELD_NAME);
        assert_eq!(name.ours(), "Blastoise");
        assert_eq!(name.theirs(), "Blastoise ex");
        let set = grouped[0].field(FIELD_SET).expect("the set line");
        assert_eq!(set.kind(), FIELD_SET);
        assert_eq!(set.ours(), "7 Charizard");
        assert_eq!(set.theirs(), "9 Base Set");
        let last = grouped[1].field(FIELD_SET).expect("the set line");
        assert_eq!(last.theirs(), "9 Base Set");
    }

    #[test]
    fn a_set_column_may_hold_the_id_alone() {
        let listed = text(&["12\tset\t7\t9\t12\t7"]);
        let lines = parse_text(&listed).expect("the list parses");
        let grouped = cards(&lines);
        let set = grouped[0].field(FIELD_SET).expect("the set line");
        assert_eq!(set.ours(), "7");
    }

    #[test]
    fn a_wrong_header_stops_the_run_and_names_the_line() {
        let bad = "id\tfield\tours\ttheirs\tcard\n12\tname\tA\tB\t12\t1\n";
        let error = refused(bad, "five columns in the header");
        assert!(error.contains("line 1"), "{error}");
        assert!(error.contains("header"), "{error}");
        let empty = refused("", "no header at all");
        assert!(empty.contains("line 1"), "{empty}");
    }

    #[test]
    fn a_wrong_number_of_columns_stops_the_run_and_names_the_line() {
        for row in ["12\tname\tA\tB\t12", "12\tname\tA\tB\t12\t1\textra"] {
            let listed = text(&[row]);
            let error = refused(&listed, "too few or too many columns");
            assert!(error.contains("line 2"), "{error}");
            assert!(error.contains("columns"), "{error}");
        }
    }

    #[test]
    fn an_id_that_is_no_positive_whole_number_stops_the_run() {
        for id in ["0", "-3", "abc", "", "1.5"] {
            let row = format!("{id}\tname\tA\tB\t12\t1");
            let listed = text(&[row.as_str()]);
            let error = refused(&listed, id);
            assert!(error.contains("line 2"), "{error}");
            assert!(error.contains("positive whole number"), "{error}");
        }
    }

    #[test]
    fn a_set_id_that_is_no_positive_whole_number_stops_the_run() {
        let listed = text(&["12\tset\t7 x\t0 y\t12\t7"]);
        let error = refused(&listed, "the new set has no id");
        assert!(error.contains("line 2"), "{error}");
        assert!(error.contains("theirs"), "{error}");
    }

    #[test]
    fn a_doubled_id_and_field_stops_the_run() {
        let listed = text(&["12\tname\tA\tB\t12\t1", "12\tname\tC\tD\t12\t1"]);
        let error = refused(&listed, "the same card and field twice");
        assert!(error.contains("line 3"), "{error}");
        assert!(error.contains("line 2"), "{error}");
        let both = text(&[
            "12\tname\tA\tB\t12\t1",
            "12\tset\t7\t9\t12\t7",
            "13\tname\tC\tD\t13\t1",
        ]);
        let lines = parse_text(&both).expect("another field on one card");
        assert_eq!(lines.len(), 3);
    }

    #[test]
    fn an_empty_theirs_stops_the_run() {
        for row in ["12\tname\tA\t\t12\t1", "12\tset\t7\t\t12\t7"] {
            let listed = text(&[row]);
            let error = refused(&listed, "nothing to correct to");
            assert!(error.contains("line 2"), "{error}");
            assert!(error.contains("empty"), "{error}");
        }
    }

    #[test]
    fn the_field_number_stops_the_run() {
        let listed = text(&["12\tnumber\t24\t25\t12\t1"]);
        let error = refused(&listed, "a number");
        assert!(error.contains("line 2"), "{error}");
        assert!(error.contains("number"), "{error}");
    }

    #[test]
    fn any_other_field_stops_the_run() {
        let listed = text(&["12\trarity\tA\tB\t12\t1"]);
        let error = refused(&listed, "a rarity");
        assert!(error.contains("line 2"), "{error}");
        assert!(error.contains("not name or set"), "{error}");
    }
}
