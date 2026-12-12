//! What the run says: one line per card, then the totals and the exit number.

use crate::list::{Card, FIELD_NAME, FIELD_SET};

/// How a card ended up.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    /// `--apply` wrote it.
    Changed,
    /// A dry run would write it.
    WouldChange,
    /// The card already holds what the list asks for.
    AlreadyRight,
    /// The list no longer describes this card.
    Refused,
}

impl Status {
    /// The words the run prints.
    pub fn text(self) -> &'static str {
        match self {
            Status::Changed => "changed",
            Status::WouldChange => "would change",
            Status::AlreadyRight => "already right",
            Status::Refused => "refused",
        }
    }
}

/// What a card holds where the list does not say.
pub const UNKNOWN: &str = "-";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    pub id: i64,
    pub old_name: Option<String>,
    pub new_name: Option<String>,
    pub old_set: Option<String>,
    pub new_set: Option<String>,
    pub status: Status,
    pub reason: Option<String>,
}

/// The row the list asks for, before anything has been read.
pub fn asked(card: &Card) -> Row {
    Row {
        id: card.id,
        old_name: card.field(FIELD_NAME).map(|field| field.ours()),
        new_name: card.field(FIELD_NAME).map(|field| field.theirs()),
        old_set: card.field(FIELD_SET).map(|field| field.ours()),
        new_set: card.field(FIELD_SET).map(|field| field.theirs()),
        status: Status::WouldChange,
        reason: None,
    }
}

/// A name with every control character shown as a space, so a stray escape stored
/// in the database cannot break the line the run prints.
pub fn visible(text: &str) -> String {
    let mut out = String::new();
    for c in text.chars() {
        if c.is_control() {
            out.push(' ');
        } else {
            out.push(c);
        }
    }
    out
}

impl Row {
    /// One line of the run's output.
    pub fn line(&self) -> String {
        let id = self.id;
        let names = format!("{} -> {}", shown(&self.old_name), shown(&self.new_name));
        let sets = format!("{} -> {}", shown(&self.old_set), shown(&self.new_set));
        let status = self.status.text();
        let head = format!("{id} name {names} set {sets} {status}");
        match &self.reason {
            Some(reason) => format!("{head}: {}", visible(reason)),
            None => head,
        }
    }
}

fn shown(value: &Option<String>) -> String {
    let text = value.as_deref().unwrap_or(UNKNOWN);
    visible(text)
}

/// The last line of the run.
pub fn totals(rows: &[Row]) -> String {
    let cards = rows.len();
    let changed = count(rows, Status::Changed);
    let would_change = count(rows, Status::WouldChange);
    let already_right = count(rows, Status::AlreadyRight);
    let refused = count(rows, Status::Refused);
    let code = exit_code(rows);
    format!(
        "catalogue-fix: cards={cards} changed={changed} would_change={would_change} \
         already_right={already_right} refused={refused} exit={code}"
    )
}

/// 0 when nothing was refused, 2 when at least one card was. Every other failure
/// leaves the run and exits 1, so it never reaches this.
pub fn exit_code(rows: &[Row]) -> i32 {
    if count(rows, Status::Refused) > 0 {
        2
    } else {
        0
    }
}

fn count(rows: &[Row], status: Status) -> usize {
    rows.iter().filter(|row| row.status == status).count()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::list::{cards, parse_text, HEADER};

    fn sample(status: Status, reason: Option<&str>) -> Row {
        Row {
            id: 12,
            old_name: Some("Blastoise".to_string()),
            new_name: Some("Blastoise ex".to_string()),
            old_set: Some("1 Base Set".to_string()),
            new_set: Some("9 Base Set".to_string()),
            status,
            reason: reason.map(str::to_string),
        }
    }

    #[test]
    fn a_row_shows_the_old_and_the_new_name_and_set() {
        let head = "12 name Blastoise -> Blastoise ex set 1 Base Set -> 9 Base Set ";
        for (status, tail) in [
            (Status::WouldChange, "would change"),
            (Status::Changed, "changed"),
            (Status::AlreadyRight, "already right"),
        ] {
            assert_eq!(sample(status, None).line(), format!("{head}{tail}"));
        }
    }

    #[test]
    fn a_refused_row_shows_the_reason() {
        let row = sample(Status::Refused, Some("changed since the list was made"));
        let line = row.line();
        let reason = "refused: changed since the list was made";
        assert!(line.starts_with("12 name Blastoise"), "{line}");
        assert!(line.ends_with(reason), "{line}");
    }

    #[test]
    fn a_control_character_is_shown_as_a_space() {
        let mut row = sample(Status::Refused, Some("a\tb\nc"));
        row.old_name = Some("Bla\u{7}stoise".to_string());
        let line = row.line();
        assert!(!line.chars().any(char::is_control), "{line}");
        assert!(line.contains("Bla stoise"), "{line}");
        assert!(line.contains("a b c"), "{line}");
    }

    #[test]
    fn a_row_starts_from_what_the_list_asks() {
        let listed = [HEADER, "12\tset\t7\t9\t12\t7"].join("\n");
        let parsed = parse_text(&listed).expect("the list parses");
        let grouped = cards(&parsed);
        let seed = asked(&grouped[0]);
        assert_eq!(seed.id, 12);
        assert_eq!(seed.old_name, None, "the list asks for no name");
        assert_eq!(seed.new_name, None);
        assert_eq!(seed.old_set.as_deref(), Some("7"));
        assert_eq!(seed.new_set.as_deref(), Some("9"));
        assert_eq!(seed.status, Status::WouldChange);
        assert_eq!(seed.reason, None);
        let line = seed.line();
        assert!(line.contains("name - -> -"), "{line}");
        assert!(line.contains("set 7 -> 9"), "{line}");
    }

    #[test]
    fn the_totals_and_the_exit_code_follow_the_statuses() {
        let rows = vec![
            sample(Status::Changed, None),
            sample(Status::WouldChange, None),
            sample(Status::AlreadyRight, None),
            sample(Status::Refused, Some("no source row")),
        ];
        let summary = totals(&rows);
        assert!(summary.contains("cards=4"), "{summary}");
        assert!(summary.contains("changed=1"), "{summary}");
        assert!(summary.contains("would_change=1"), "{summary}");
        assert!(summary.contains("already_right=1"), "{summary}");
        assert!(summary.contains("refused=1"), "{summary}");
        assert!(summary.contains("exit=2"), "{summary}");
        assert_eq!(exit_code(&rows), 2);
        let quiet = sample(Status::Changed, None);
        let also = sample(Status::AlreadyRight, None);
        assert_eq!(exit_code(&[quiet.clone(), also.clone()]), 0);
        assert!(totals(&[quiet.clone(), also.clone()]).contains("exit=0"));
    }
}
