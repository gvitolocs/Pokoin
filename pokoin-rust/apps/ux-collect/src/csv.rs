//! The CSV form of an export, and its reader for `scrub`. Only this module
//! decides quoting, so what `collect` writes is what `scrub` can read back.
//!
//! NULL is the Postgres COPY marker `\N` and an empty string is `""`, so the
//! two never collapse into each other.

use std::io::{self, BufRead, Write};

pub const NULL: &str = r"\N";

fn needs_quote(field: &str) -> bool {
    field.is_empty()
        || field == NULL
        || field.contains(',')
        || field.contains('"')
        || field.contains('\n')
        || field.contains('\r')
}

pub fn encode_field(field: &str) -> String {
    if needs_quote(field) {
        format!("\"{}\"", field.replace('"', "\"\""))
    } else {
        field.to_string()
    }
}

pub fn decode_field(raw: &str) -> Option<String> {
    if raw == NULL {
        None
    } else {
        Some(raw.to_string())
    }
}

pub fn encode_record(fields: &[Option<String>]) -> String {
    let mut out = fields
        .iter()
        .map(|field| match field {
            Some(value) => encode_field(value),
            None => NULL.to_string(),
        })
        .collect::<Vec<_>>()
        .join(",");
    out.push('\n');
    out
}

pub fn write_record<W: Write>(w: &mut W, fields: &[Option<String>]) -> io::Result<()> {
    w.write_all(encode_record(fields).as_bytes())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    FieldStart,
    Field,
    Quoted,
    QuoteSeen,
    QuoteCr,
}

fn end_field(field: &mut Vec<u8>, fields: &mut Vec<Option<String>>, quoted: bool) {
    let bytes = std::mem::take(field);
    let text = String::from_utf8(bytes)
        .unwrap_or_else(|error| String::from_utf8_lossy(error.as_bytes()).into_owned());
    // A quoted `\N` is the two letters, a bare one is the NULL marker.
    fields.push(if quoted {
        Some(text)
    } else {
        decode_field(&text)
    });
}

/// One record, or `None` at clean end of input. A quoted field may hold a
/// newline, so this walks bytes instead of lines.
pub fn read_record<R: BufRead>(reader: &mut R) -> io::Result<Option<Vec<Option<String>>>> {
    let mut fields: Vec<Option<String>> = Vec::new();
    let mut field: Vec<u8> = Vec::new();
    let mut state = State::FieldStart;
    let mut quoted = false;
    let mut touched = false;
    let mut byte = [0u8; 1];
    loop {
        match reader.read(&mut byte) {
            Ok(0) => break,
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        }
        touched = true;
        let c = byte[0];
        match state {
            State::FieldStart => match c {
                b'"' => {
                    quoted = true;
                    state = State::Quoted;
                }
                b',' => end_field(&mut field, &mut fields, false),
                b'\n' => {
                    end_field(&mut field, &mut fields, false);
                    return Ok(Some(fields));
                }
                // A bare \r between fields is a line ending we do not emit.
                b'\r' => {}
                other => {
                    field.push(other);
                    state = State::Field;
                }
            },
            State::Field => match c {
                b',' => {
                    end_field(&mut field, &mut fields, false);
                    state = State::FieldStart;
                }
                b'\n' => {
                    end_field(&mut field, &mut fields, false);
                    return Ok(Some(fields));
                }
                b'\r' => {}
                other => field.push(other),
            },
            State::Quoted => match c {
                b'"' => state = State::QuoteSeen,
                other => field.push(other),
            },
            State::QuoteSeen => match c {
                b'"' => {
                    field.push(b'"');
                    state = State::Quoted;
                }
                b',' => {
                    end_field(&mut field, &mut fields, true);
                    state = State::FieldStart;
                }
                b'\n' => {
                    end_field(&mut field, &mut fields, true);
                    return Ok(Some(fields));
                }
                b'\r' => state = State::QuoteCr,
                other => {
                    field.push(other);
                    state = State::Field;
                }
            },
            State::QuoteCr => match c {
                b'\n' => {
                    end_field(&mut field, &mut fields, true);
                    return Ok(Some(fields));
                }
                other => {
                    field.push(other);
                    state = State::Field;
                }
            },
        }
    }
    if !touched {
        return Ok(None);
    }
    if matches!(state, State::Quoted | State::QuoteSeen | State::QuoteCr) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "record ends inside a quoted field",
        ));
    }
    end_field(&mut field, &mut fields, quoted);
    Ok(Some(fields))
}

/// Every record of a reader, header included.
pub fn read_all<R: BufRead>(mut reader: R) -> io::Result<Vec<Vec<Option<String>>>> {
    let mut out = Vec::new();
    while let Some(record) = read_record(&mut reader)? {
        out.push(record);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::BufReader;

    fn some(text: &str) -> Option<String> {
        Some(text.to_string())
    }

    fn bytes_of(records: &[Vec<Option<String>>]) -> Vec<u8> {
        let mut out = Vec::new();
        for record in records {
            write_record(&mut out, record).expect("writable");
        }
        out
    }

    fn round_trip(records: &[Vec<Option<String>>]) -> Vec<Vec<Option<String>>> {
        read_all(BufReader::new(bytes_of(records).as_slice())).expect("readable")
    }

    #[test]
    fn an_export_ends_every_record_with_a_newline() {
        assert_eq!(bytes_of(&[vec![some("a"), some("b")]]), b"a,b\n");
    }

    #[test]
    fn null_and_the_empty_string_stay_apart() {
        let records = round_trip(&[vec![None, some(""), some(NULL), some("x")]]);
        assert_eq!(records, vec![vec![None, some(""), some(NULL), some("x")]]);
    }

    #[test]
    fn a_comma_a_quote_and_a_newline_survive_the_round_trip() {
        let rows = [
            vec![some("one,two"), some("say \"hi\"")],
            vec![some("line\nbreak"), some("carriage\rreturn")],
            vec![some("  spaced  "), None],
        ];
        assert_eq!(round_trip(&rows[..]), rows.to_vec());
    }

    #[test]
    fn utf8_is_not_read_back_one_byte_at_a_time() {
        let records = round_trip(&[vec![some("ピカチュウ"), some("Éaù"), some("🂠")]]);
        assert_eq!(records[0][0].as_deref(), Some("ピカチュウ"));
        assert_eq!(records[0][1].as_deref(), Some("Éaù"));
        assert_eq!(records[0][2].as_deref(), Some("🂠"));
    }

    #[test]
    fn crlf_line_endings_read_as_one_record() {
        let records = read_all(BufReader::new("a,b\r\nc,d\r\n".as_bytes())).expect("readable");
        assert_eq!(
            records,
            vec![vec![some("a"), some("b")], vec![some("c"), some("d")]]
        );
    }

    #[test]
    fn the_last_record_needs_no_final_newline() {
        let records = read_all(BufReader::new("a,b\nc,d".as_bytes())).expect("readable");
        assert_eq!(records.len(), 2);
        assert_eq!(records[1], vec![some("c"), some("d")]);
    }

    #[test]
    fn empty_input_yields_no_record_at_all() {
        assert_eq!(
            read_all(BufReader::new("".as_bytes()))
                .expect("readable")
                .len(),
            0
        );
        assert!(read_record(&mut BufReader::new("".as_bytes()))
            .expect("clean")
            .is_none());
    }

    #[test]
    fn a_record_that_ends_inside_a_quote_is_an_error_not_a_truncation() {
        let error = read_all(BufReader::new("a,\"unclosed".as_bytes())).expect_err("must fail");
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert!(error.to_string().contains("quoted field"), "{error}");
    }

    #[test]
    fn a_bare_quote_inside_an_unquoted_field_does_not_swallow_the_row() {
        let records = round_trip(&[vec![some("he said \"hi\" loudly"), some("next")]]);
        assert_eq!(records[0][1].as_deref(), Some("next"));
    }

    #[test]
    fn a_quoted_null_marker_is_the_two_letters_and_not_a_null() {
        let records =
            read_all(BufReader::new(format!("\"{NULL}\"\n").as_bytes())).expect("readable");
        assert_eq!(records, vec![vec![some(NULL)]]);
    }

    #[test]
    fn encoding_a_whole_record_matches_writing_it_field_by_field() {
        let fields = vec![some("a"), None, some("b,c")];
        let text = String::from_utf8(bytes_of(std::slice::from_ref(&fields))).expect("utf8");
        assert_eq!(text, encode_record(&fields));
        assert_eq!(encode_field(NULL), format!("\"{NULL}\""));
    }
}
