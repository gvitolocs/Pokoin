//! The nine-column CSV `scripts/western-gpu-ocr.py --csv` reads through
//! `load_csv` in `scripts/western-full-ocr.py`, and nothing else.
//!
//! `load_csv` unpacks exactly nine values per row, so a row with a hole would
//! raise; the quoting below is what `csv.writer` with its default
//! `QUOTE_MINIMAL` dialect produces, which is what `csv.reader` accepts back.

/// `csv.QUOTE_MINIMAL`: a field is quoted when it holds the delimiter, the quote
/// character, or a line terminator. Quotes inside double up.
pub fn field(value: &str) -> String {
    if value.is_empty() {
        return String::new();
    }
    let needs_quotes = value.chars().any(|c| matches!(c, ',' | '"' | '\n' | '\r'));
    if !needs_quotes {
        return value.to_string();
    }
    format!("\"{}\"", value.replace('"', "\"\""))
}

/// One row, no header, `\n` terminated (which `csv.reader` accepts as well as
/// the `\r\n` its writer would have used).
pub fn row(fields: &[&str]) -> String {
    let mut out = fields
        .iter()
        .map(|value| field(value))
        .collect::<Vec<_>>()
        .join(",");
    out.push('\n');
    out
}

/// The basename of a CDN object key, without any query string: exactly what
/// `attach_paths` looks up in its `by_name` index of the leftovers directory.
pub fn image_name(object_key: &str) -> String {
    let key = object_key.split('?').next().unwrap_or_default();
    match key.rsplit('/').next() {
        Some(name) if !name.is_empty() => name.to_string(),
        _ => key.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_plain_row_is_nine_bare_fields() {
        let line = row(&[
            "12",
            "Scarlet & Violet",
            "SVI",
            "western",
            "812346",
            "406173",
            "Pikachu",
            "Illustration Rare | 071/086",
            "406173_9f2.jpg",
        ]);
        assert_eq!(
            line,
            "12,Scarlet & Violet,SVI,western,812346,406173,Pikachu,\
             Illustration Rare | 071/086,406173_9f2.jpg\n"
        );
        assert_eq!(line.split(',').count(), 9, "no field holds a comma here");
    }

    #[test]
    fn a_comma_in_a_card_name_is_quoted() {
        // Mr. Rime's real printing is titled with a comma in some languages.
        let line = row(&[
            "7",
            "Set",
            "CODE",
            "american",
            "2",
            "1",
            "Staryu, Slowpoke",
            "1/1",
            "a.jpg",
        ]);
        assert!(
            line.contains("\"Staryu, Slowpoke\""),
            "the name must survive as one field: {line}"
        );
        assert_eq!(split_like_python(line.trim_end()), 9);
    }

    #[test]
    fn a_quote_in_a_name_doubles_and_the_field_is_quoted() {
        let line = row(&[
            "7",
            "Set",
            "CODE",
            "american",
            "2",
            "1",
            "Bulbasaur \"Venus\"",
            "1/1",
            "a.jpg",
        ]);
        assert!(
            line.contains("\"Bulbasaur \"\"Venus\"\"\""),
            "csv doubles the inner quote: {line}"
        );
        assert_eq!(split_like_python(line.trim_end()), 9);
    }

    #[test]
    fn an_empty_field_is_empty_not_quoted() {
        let line = row(&["0", "", "", "", "2", "1", "X", "", "a.jpg"]);
        assert_eq!(line, "0,,,,2,1,X,,a.jpg\n");
    }

    #[test]
    fn a_newline_inside_ocr_text_would_break_the_row_so_it_never_arrives_here() {
        // Card names come from the catalog, not from OCR, so they hold no line
        // breaks; if one did, the field is quoted and stays one row.
        let line = row(&[
            "0",
            "S",
            "C",
            "western",
            "2",
            "1",
            "Two\nLines",
            "1/1",
            "a.jpg",
        ]);
        assert!(line.contains("\"Two\nLines\""), "{line}");
    }

    #[test]
    fn the_image_column_is_the_object_key_basename() {
        assert_eq!(
            image_name("pokemon/leftovers/objects/406173_homepage.webp"),
            "406173_homepage.webp"
        );
        assert_eq!(image_name("a/b/12.jpg?sign=xyz"), "12.jpg");
        assert_eq!(image_name("12.jpg"), "12.jpg");
        assert_eq!(image_name(""), "");
    }

    /// The quote-aware split `csv.reader` performs for one short line: enough to
    /// prove the writer and the reader agree on field count.
    fn split_like_python(line: &str) -> usize {
        let mut fields = 0;
        let mut in_quotes = false;
        let mut chars = line.chars().peekable();
        let mut started = false;
        loop {
            if !started {
                fields += 1;
                started = true;
            }
            match chars.next() {
                None => return fields,
                Some('"') => in_quotes = !in_quotes,
                Some(',') if !in_quotes => {
                    started = false;
                }
                Some(_) => {}
            }
        }
    }
}
