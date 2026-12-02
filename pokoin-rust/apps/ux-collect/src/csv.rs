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
    fields.push(if quoted { Some(text) } else { decode_field(&text) });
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
pub fn read_all<R: BufRead>(reader: &mut R) -> io::Result<Vec<Vec<Option<String>>>> {
    let mut out = Vec::new();
    while let Some(record) = read_record(reader)? {
        out.push(record);
    }
    Ok(out)
}
