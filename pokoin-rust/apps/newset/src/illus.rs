//! The `Illus.` credit half of `market/src/ocr-artists.js`, ported.
//!
//! `parseOcrArtists` is the source of truth: one non-global regex finds the
//! first `Illus.`-shaped token in the OCR text, the capture runs to the end of
//! the (80-character-capped) credit, the capture is split on `/`, `&`, `,` and
//! the word `and`, and every part goes through `normalizeArtistName`.
//!
//! The matching half of the JS file (`matchOcrArtist` and the pokemontcg.io
//! name pool behind it) is deliberately NOT ported: this tool decides with the
//! known-name token-prefix rule of `artists.rs` instead, whose only book is
//! `marketplace_blueprint_artists` — so no catalog of known names is needed here.
//! [`fold_artist_key`] is the one piece of that half this tool does need.

use std::sync::OnceLock;

use regex::Regex;
use unicode_normalization::UnicodeNormalization;

fn illus_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        // concat!, not a trailing `\`: inside a raw string the backslash is
        // part of the pattern, and both regexes silently matched nothing.
        // The separator is a run of dots, commas and whitespace, in any order:
        // OCR reads the dot after `Illus` as a comma, so `Illus, akagi`,
        // `Illus,akagi`, `Illus., akagi` and `Illus , akagi` all give `akagi`,
        // and the comma never reaches the capture.
        Regex::new(concat!(
            r"(?i)\b(?:illu|mllus|illus|ithus|ilus|ilius|wus|fles|llus)(?:[\s.,]+)",
            r"([A-Za-z0-9\u{C0}-\u{24F}][A-Za-z0-9\u{C0}-\u{24F} .,'/&-]{0,80})",
        ))
        .expect("illus regex compiles")
    })
}

/// Same alternation, same order, same trailing word boundary: the first hit
/// ends the credit. `©` and `NO.` are why the boundary matters — a mark with no
/// word character after it is not a cut.
fn cut_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(concat!(
            r"(?i)\s+(?:during your turn|you may play|weakness|retreat|when your|",
            r"pokémon-|pokemon-|while\b|it['\u{2019}]s\b|this attack\b|once during\b|",
            r"\u{A9}|NO\.|HT:|WT:|\bWh\b|\bRes\b|\d{1,3}[a-z]?/\d{2,4})\b",
        ))
        .expect("cut regex compiles")
    })
}

fn whitespace_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\s+").expect("whitespace regex compiles"))
}

fn tail_punct_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"[.,;:]+$").expect("tail punct regex compiles"))
}

fn collector_tail_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)\d+[a-z]?/\d+.*$").expect("collector tail regex compiles"))
}

fn bare_number_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)\s+\d+[a-z]?$").expect("bare number regex compiles"))
}

fn your_turn_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)\s+(?:your\s+)?turn$").expect("your turn regex compiles"))
}

fn code_tail_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)\s*c?\d{4}$").expect("code tail regex compiles"))
}

fn promo_zero_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^0\d{3}$").expect("promo zero regex compiles"))
}

fn letter_digit_tail_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"\s+[A-Za-z]+\d+[A-Za-z0-9]*.*$").expect("letter digit tail compiles")
    })
}

fn short_code_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)\s+[A-Za-z]{1,2}\d[A-Za-z0-9]?$").expect("short code regex compiles")
    })
}

fn v_mechanic_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)\s+v(?:rule|max|star).*$").expect("v mechanic regex compiles")
    })
}

fn company_tail_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)\b(?:nintendo|creatures|game\s*freak)\b.*$")
            .expect("company tail regex compiles")
    })
}

/// `STUDIO_FIX`: a credit that IS one of these studios collapses to its stored
/// spelling, and nothing else in `normalizeArtistName` runs.
fn studio_fix(name: &str) -> Option<&'static str> {
    static FIXES: OnceLock<Vec<(Regex, &'static str)>> = OnceLock::new();
    let fixes = FIXES.get_or_init(|| {
        [
            (
                r"(?i)^sban graphics(?:\s+(?:pok|vrule|v rule))?$",
                "5ban Graphics",
            ),
            (
                r"(?i)^5ban graphics(?:\s+(?:pok|vrule|v rule))?$",
                "5ban Graphics",
            ),
            (r"(?i)^planeta(?:\s+vrule)?$", "PLANETA"),
        ]
        .into_iter()
        .map(|(pattern, fixed)| (Regex::new(pattern).expect("studio fix compiles"), fixed))
        .collect()
    });
    fixes
        .iter()
        .find(|(pattern, _)| pattern.is_match(name))
        .map(|(_, fixed)| *fixed)
}

fn planeta_lead_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)^planeta\s+[a-z]").expect("planeta lead compiles"))
}

fn planeta_strip_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)^planeta\s+").expect("planeta strip compiles"))
}

fn credits_split_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)\s*(?:/|&|,|\band\b)\s*").expect("credits split compiles"))
}

/// `cutIllusTail`: collapse whitespace, keep what is before the first rules-text
/// marker, drop trailing punctuation.
pub fn cut_illus_tail(raw: &str) -> String {
    let text = whitespace_re().replace_all(raw, " ").trim().to_string();
    if text.is_empty() {
        return String::new();
    }
    let head = match cut_re().find(&text) {
        Some(hit) => text[..hit.start()].to_string(),
        None => text,
    };
    let head = tail_punct_re().replace_all(&head, "");
    head.trim().to_string()
}

/// `normalizeArtistName`: the credit as it should be written to the database.
pub fn normalize_artist_name(raw: &str) -> String {
    let mut name = cut_illus_tail(raw);
    if name.is_empty() {
        return String::new();
    }
    name = collector_tail_re().replace(&name, "").trim().to_string();
    name = bare_number_re().replace(&name, "").trim().to_string();
    name = your_turn_re().replace(&name, "").trim().to_string();
    if !promo_zero_re().is_match(&name) {
        name = code_tail_re().replace(&name, "").trim().to_string();
    }
    name = letter_digit_tail_re()
        .replace_all(&name, "")
        .trim()
        .to_string();
    name = short_code_re().replace(&name, "").trim().to_string();
    name = v_mechanic_re().replace(&name, "").trim().to_string();
    name = company_tail_re().replace(&name, "").trim().to_string();
    name = whitespace_re().replace_all(&name, " ").to_string();
    if let Some(fixed) = studio_fix(&name) {
        return fixed.to_string();
    }
    if planeta_lead_re().is_match(&name) {
        name = planeta_strip_re().replace(&name, "PLANETA ").to_string();
    }
    name
}

/// `splitArtistCredits`, then `normalizeArtistName`, then drop the empties:
/// `parseOcrArtists`.
pub fn parse_ocr_artists(text: &str) -> Vec<String> {
    let blob = text.replace('\n', " ");
    let Some(caps) = illus_re().captures(&blob) else {
        return Vec::new();
    };
    let Some(found) = caps.get(1) else {
        return Vec::new();
    };
    credits_split_re()
        .split(found.as_str())
        .map(normalize_artist_name)
        .filter(|name| !name.is_empty())
        .collect()
}

/// The `normalized_artist` column value: diacritics folded away, lowercase,
/// whitespace collapsed. Byte-for-byte the JS `normalize('NFD')` +
/// `replace(/\p{M}/gu, '')` + `toLowerCase()` + `replace(/\s+/g, ' ')` +
/// `trim()` of `fill-missing-artists-from-ocr-io.js`.
pub fn normalized_artist_key(name: &str) -> String {
    let folded: String = name
        .nfd()
        .filter(|c| !unicode_normalization::char::is_combining_mark(*c))
        .collect();
    let lowered = folded.to_lowercase();
    let spaced = whitespace_re().replace_all(&lowered, " ");
    spaced.trim().to_string()
}

/// `foldArtistKey` at `market/src/ocr-artists.js:232-239`, rule for rule and in
/// that order:
///
/// 1. diacritics folded away (NFD, combining marks dropped — the same fold as
///    [`normalized_artist_key`], `ocr-artists.js:10-12`);
/// 2. `toLowerCase()`;
/// 3. `sben | sbon | sban` → `5ban` (:235);
/// 4. `grophics | grephics` → `graphics` (:236);
/// 5. every character outside `[a-z0-9]` dropped (:237);
/// 6. every remaining digit dropped (:238).
///
/// 5 and 6 together leave letters only, which is why `5ban Graphics`, `sbon
/// grophics` and `SBan Graphics` all fold to `bangraphics` even though
/// [`normalized_artist_key`] keeps them apart. A credit that folds to nothing (a
/// bare collector number) has no key and must never match.
pub fn fold_artist_key(name: &str) -> String {
    let folded: String = name
        .nfd()
        .filter(|c| !unicode_normalization::char::is_combining_mark(*c))
        .collect();
    let repaired = folded
        .to_lowercase()
        .replace("sben", "5ban")
        .replace("sbon", "5ban")
        .replace("sban", "5ban")
        .replace("grophics", "graphics")
        .replace("grephics", "graphics");
    repaired.chars().filter(char::is_ascii_alphabetic).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every expected value in this module is the output of `parseOcrArtists` in
    /// `market/src/ocr-artists.js`, obtained by running that real module under
    /// `node --input-type=module` over the same text (see the SP-C003 report).
    fn extracted(text: &str) -> Vec<String> {
        parse_ocr_artists(text)
    }

    fn names(list: &[&str]) -> Vec<String> {
        list.iter().map(|name| (*name).to_string()).collect()
    }

    #[test]
    fn the_two_shipped_samples_extract_as_the_js_does() {
        assert_eq!(
            extracted(
                "G PARD\n028/182\nPidgey 40\nweakness 2\nresistance\nrctroat ::\n\
                 Illus. Kouki Saitou\nG PARD 028/182 \n112"
            ),
            names(&["Kouki Saitou G PARD", "182"])
        );
        assert_eq!(
            extracted(
                "Mewtwo 120\nattack\nPsy Burst 120\nretreat\n**\n\
                 Illus. Anesaki Dynamic\nPAR EN\n107/182\nSEV"
            ),
            names(&["Anesaki Dynamic PAR EN", "182 SEV"])
        );
    }

    #[test]
    fn js_illus_variants_are_accepted_and_the_noise_ones_are_not() {
        // The alternation is illu|mllus|illus|ithus|ilus|ilius|wus|fles|llus,
        // each needing a word boundary before it and a dot or a space after.
        assert_eq!(extracted("Illus. Hitoshi Arita"), names(&["Hitoshi Arita"]));
        assert_eq!(extracted("illus. 5ban Graphics"), names(&["5ban Graphics"]));
        assert_eq!(extracted("Illus Hitoshi Arita"), names(&["Hitoshi Arita"]));
        assert_eq!(extracted("ithus. Hitoshi Arita"), names(&["Hitoshi Arita"]));
        assert_eq!(extracted("fles. Hitoshi Arita"), names(&["Hitoshi Arita"]));
        // None of these three has a boundary-plus-dot match anywhere, so the JS
        // script finds no credit and this tool must not invent one.
        assert!(extracted("attack 30\nlllus. Kouki Saitou\nweakness").is_empty());
        assert!(extracted("attack 30\nIllus: Kouki Saitou\nweakness").is_empty());
        assert!(extracted("attack 30\nIIlus. Kouki Saitou\nweakness").is_empty());
        assert!(extracted("Illus. 'O'Brien Smith").is_empty());
    }

    #[test]
    fn a_comma_after_the_spelling_is_read_like_the_dot() {
        assert_eq!(extracted("Illus, akagi"), names(&["akagi"]));
        assert_eq!(extracted("Illus,akagi"), names(&["akagi"]));
        assert_eq!(extracted("Illus., akagi"), names(&["akagi"]));
        assert_eq!(extracted("Illus , akagi"), names(&["akagi"]));
        // The same after another spelling, and in lower case.
        assert_eq!(extracted("ithus, Hitoshi Arita"), names(&["Hitoshi Arita"]));
        assert_eq!(extracted("fles, akagi"), names(&["akagi"]));
        assert_eq!(extracted("illus, akagi"), names(&["akagi"]));
        assert_eq!(extracted("illus.,akagi"), names(&["akagi"]));
    }

    #[test]
    fn a_comma_credit_inside_a_sentence_is_read() {
        assert_eq!(
            extracted("You must combine 2 different Legendary have no Illus, akagi"),
            names(&["akagi"])
        );
        assert_eq!(
            extracted("put it next to Illus, danciao the Active Spot, and dis"),
            names(&["danciao the Active Spot", "dis"])
        );
    }

    #[test]
    fn the_comma_after_the_spelling_does_not_end_the_credit() {
        assert_eq!(
            extracted("Illus, Kouki Saitou, Naoki Saito"),
            names(&["Kouki Saitou", "Naoki Saito"])
        );
    }

    #[test]
    fn words_that_only_start_like_a_spelling_stay_no_credit() {
        assert!(extracted("illusion, the").is_empty());
        assert!(extracted("illustration, and").is_empty());
        assert!(extracted("illustrator").is_empty());
    }

    #[test]
    fn a_text_without_a_credit_is_empty() {
        assert!(
            extracted("Pikachu 60\nThunder Shock 30\nweakness 2\nresistance\nretreat 1").is_empty()
        );
        assert!(extracted("Illus.").is_empty());
        assert!(extracted("").is_empty());
    }

    #[test]
    fn a_footer_strip_is_one_line_and_is_enough() {
        assert_eq!(extracted("Illus. Hitoshi Arita"), names(&["Hitoshi Arita"]));
        assert_eq!(
            extracted("weakness 2\nresistance\nIllus. Mitsuhiro Arita"),
            names(&["Mitsuhiro Arita"])
        );
    }

    #[test]
    fn multi_credits_split_on_slash_ampersand_comma_and_the_word_and() {
        assert_eq!(
            extracted("attack 60\nIllus. Kouki Saitou & Hitoshi Arita\nweakness 2"),
            names(&["Kouki Saitou", "Hitoshi Arita"])
        );
        assert_eq!(
            extracted("attack 60\nIllus. Tomokazu Komiya / Mitsuhiro Arita\n112/185"),
            names(&["Tomokazu Komiya", "Mitsuhiro Arita", "185"])
        );
        assert_eq!(
            extracted("attack 60\nIllus. Kouki Saitou, Hitoshi Arita\nweakness"),
            names(&["Kouki Saitou", "Hitoshi Arita"])
        );
        assert_eq!(
            extracted("attack 60\nIllus. Kouki Saitou and Hitoshi Arita\nweakness"),
            names(&["Kouki Saitou", "Hitoshi Arita"])
        );
    }

    #[test]
    fn only_the_first_credit_line_is_read_and_it_runs_to_the_cap() {
        // Non-global regex: the capture swallows the second `Illus.` too.
        assert_eq!(
            extracted("Illus. Hitoshi Arita\nIllus. Kouki Saitou"),
            names(&["Hitoshi Arita Illus. Kouki Saitou"])
        );
        let long = format!("Illus. {}weakness", "Ab ".repeat(60));
        assert_eq!(
            extracted(&long),
            names(&[
                "Ab Ab Ab Ab Ab Ab Ab Ab Ab Ab Ab Ab Ab Ab Ab Ab Ab Ab Ab Ab Ab Ab Ab Ab Ab Ab Ab"
            ])
        );
    }

    #[test]
    fn accents_survive_the_credit_and_fold_in_the_key() {
        assert_eq!(
            extracted("attack 60\nIllus. Éléonore Guillaume\nweakness 2\n112/185"),
            names(&["Éléonore Guillaume", "185"])
        );
        // The four keys are the `normalized_artist` expression of
        // fill-missing-artists-from-ocr-io.js, run under node on the same names.
        assert_eq!(
            normalized_artist_key("Éléonore  Guillaume"),
            "eleonore guillaume"
        );
        assert_eq!(normalized_artist_key("Kouki Saitou"), "kouki saitou");
        assert_eq!(normalized_artist_key(" 5ban Graphics "), "5ban graphics");
        assert_eq!(
            normalized_artist_key("Jean-Marc Delvaux"),
            "jean-marc delvaux"
        );
    }

    #[test]
    fn studios_collapse_and_planeta_keeps_its_capitals() {
        assert_eq!(
            extracted("attack 60\nIllus. sban graphics\nweakness 2"),
            names(&["5ban Graphics"])
        );
        assert_eq!(
            extracted("attack 60\nIllus. planeta vrule\nweakness 2"),
            names(&["PLANETA"])
        );
        assert_eq!(
            extracted("attack 60\nIllus. PLANETA Kōji"),
            names(&["PLANETA Kōji"])
        );
        // `sbon grophics` is an OCR mangling, not one of the STUDIO_FIX forms.
        assert_eq!(
            extracted("attack 60\nIllus. sbon grophics\nweakness"),
            names(&["sbon grophics"])
        );
    }

    #[test]
    fn glued_rules_text_is_cut_and_glued_numbers_are_dropped() {
        assert_eq!(
            extracted("attack 60\nIllus. Kouki Saitou weakness 2\nretreat"),
            names(&["Kouki Saitou"])
        );
        assert_eq!(
            extracted("attack 60\nIllus. Kouki Saitou vrule\nweakness"),
            names(&["Kouki Saitou"])
        );
        assert_eq!(
            extracted("attack 60\nIllus. Mitsuhiro Arita 028/182\nweakness"),
            names(&["Mitsuhiro Arita", "182"])
        );
        assert_eq!(extracted("Illus. 028/182"), names(&["028", "182"]));
        assert_eq!(
            extracted("attack 60\nIllus. K. Saitou\nweakness"),
            names(&["K. Saitou"])
        );
        assert_eq!(
            extracted("attack 60\nIllus. Natsuko Shoji ete\n112/185"),
            names(&["Natsuko Shoji ete", "185"])
        );
        assert_eq!(
            extracted(
                "HP 120\nattack\nIllus. Atsuko Nishida\nweakness 2\nresistance\nretreat 2\n112/185"
            ),
            names(&["Atsuko Nishida", "185"])
        );
    }

    #[test]
    fn carriage_returns_and_terminators_do_not_change_the_credit() {
        assert_eq!(
            extracted("attack 60\r\nIllus. Kouki Saitou\r\nweakness 2"),
            names(&["Kouki Saitou"])
        );
    }

    #[test]
    fn normalisation_is_idempotent() {
        let once = normalized_artist_key("Éléonore Guillaume");
        assert_eq!(once, normalized_artist_key(&once));
    }

    #[test]
    fn the_fold_drops_the_set_code_and_the_digits() {
        // `foldArtistKey` (`market/src/ocr-artists.js:232-239`) is what lets a
        // prefix of the credit match: the code, the slash and the digits are gone.
        assert_eq!(fold_artist_key("Kouki Saitou"), "koukisaitou");
        assert_eq!(fold_artist_key("Yukiko Baba"), "yukikobaba");
        assert_eq!(fold_artist_key("Mitsuhiro Arita"), "mitsuhiroarita");
        assert_eq!(fold_artist_key("Anesaki Dynamic"), "anesakidynamic");
        assert_eq!(fold_artist_key("PLANETA"), "planeta");
        // 5 → nothing, and both misspellings are repaired before that happens.
        assert_eq!(fold_artist_key("5ban Graphics"), "bangraphics");
        assert_eq!(fold_artist_key("sbon grophics"), "bangraphics");
        assert_eq!(fold_artist_key("Sben Graphics"), "bangraphics");
        assert_eq!(
            fold_artist_key("5ban graphics"),
            fold_artist_key("SBon  Graphics")
        );
        assert_eq!(fold_artist_key("Éléonore Guillaume"), "eleonoreguillaume");
        // A bare collector number folds to nothing: it can never match a name.
        assert_eq!(fold_artist_key("028/182"), "");
        assert_eq!(fold_artist_key("  "), "");
        // The junk still changes the key, which is why the match is a prefix.
        assert_ne!(
            fold_artist_key("Kouki Saitou G PARD"),
            fold_artist_key("Kouki Saitou")
        );
        assert_eq!(fold_artist_key("Kouki Saitou G PARD"), "koukisaitougpard");
    }
}
