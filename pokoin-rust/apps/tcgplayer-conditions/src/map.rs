//! `pokoin-tcgplayer-conditions map` — the day's Cardmarket watchlist, read as
//! the watchlist command writes it (one JSON object per line, `idProduct`,
//! `cardId`, `reason`, `rank`), turned into the TCGplayer products the walk
//! should open:
//!
//!   `{"productId":662185,"cardId":"713832","reason":"listed","rank":1}`
//!
//! Only `pokoin_product_links` is read, in one query, on a read-only session:
//! this command writes one file and nothing else. Two cards can name one product
//! and one card can name two, and the map is a list of pages to open, so a
//! product is written once — the first card the watchlist ranked owns it — while
//! a card that owns two products yields two lines.
//!
//! A line this command cannot use is counted, never fatal: one broken line must
//! not cost the walk the eleven hundred it got right. What it refuses is a file with
//! nothing loadable in it — the shape of a watchlist job that failed upstream — and a
//! watchlist that came out mapped too thin: not one of its cards with a product, the
//! shape of the links table answering nothing, or fewer than half of them, the shape of
//! a links table that went quiet partway. Either one leaves the last good map where it
//! is and fails, rather than hand the walk a day that covers part of the watchlist.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{anyhow, Context};
use serde_json::{Map, Value};
use sqlx::postgres::PgConnection;
use sqlx::{Connection, Row};

/// Cards read, products written, cards without a product, lines skipped.
struct Summary {
    read: usize,
    written: usize,
    without: usize,
    skipped: usize,
}

/// The links query, exactly: read-only, one round trip, every card id at once.
const LINKS_SQL: &str = "
select card_id, product_id from public.pokoin_product_links
where active and game = 'pokemon' and card_id = any($1)";

const USAGE: &str = concat!(
    "usage: pokoin-tcgplayer-conditions map --cm-watchlist <file> --out <file>\n",
    "\n",
    "  env TCGPRICES_DATABASE_URL   the database holding pokoin_product_links\n",
);

/// One watchlist card, in the order the file named it.
#[derive(Clone, Debug, PartialEq)]
pub struct Card {
    pub card_id: i64,
    /// `reason` and `rank` ride along as the watchlist wrote them: the walk logs
    /// why it opened a page, and what a card is worth to us is not ours to
    /// reinterpret.
    pub reason: Option<Value>,
    pub rank: Option<Value>,
}

/// The watchlist file as read.
#[derive(Debug, PartialEq)]
pub struct Watchlist {
    /// Distinct valid cards; a repeated `cardId` keeps its first line.
    pub cards: Vec<Card>,
    /// Lines that were not a JSON object, carried no digit-string `cardId`, or
    /// repeated a card already read.
    pub skipped: usize,
}

/// One output line for one (card, product) pair, keys in the contract's order.
pub fn product_line(product_id: i64, card: &Card) -> String {
    // Workspace `serde_json` carries `preserve_order`, so `Map` is insertion
    // ordered and the line reads exactly as the walk expects it.
    let mut line = Map::new();
    line.insert("productId".to_string(), Value::from(product_id));
    line.insert(
        "cardId".to_string(),
        Value::String(card.card_id.to_string()),
    );
    if let Some(reason) = &card.reason {
        line.insert("reason".to_string(), reason.clone());
    }
    if let Some(rank) = &card.rank {
        line.insert("rank".to_string(), rank.clone());
    }
    Value::Object(line).to_string()
}

/// The `cardId` of one line: a string of ASCII digits that fits a bigint.
fn linked_card(value: &Value) -> Option<i64> {
    let raw = value.get("cardId")?.as_str()?;
    if raw.is_empty() || !raw.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    raw.parse().ok()
}

/// `reason` or `rank`, copied through: absent and JSON null are both absent.
fn field(value: &Value, key: &str) -> Option<Value> {
    match value.get(key) {
        None | Some(Value::Null) => None,
        Some(found) => Some(found.clone()),
    }
}

/// One watchlist line, or nothing when it is not a card.
fn watch_card(line: &str) -> Option<Card> {
    let value = serde_json::from_str::<Value>(line).ok()?;
    if !value.is_object() {
        return None;
    }
    let card_id = linked_card(&value)?;
    Some(Card {
        card_id,
        reason: field(&value, "reason"),
        rank: field(&value, "rank"),
    })
}

/// Read a watchlist file: the cards it names, in order, and how many lines said
/// nothing usable. A blank line is the file's separator, not a line of it.
pub fn parse(text: &str) -> Watchlist {
    let mut watchlist = Watchlist {
        cards: Vec::new(),
        skipped: 0,
    };
    let mut seen: HashSet<i64> = HashSet::new();
    for line in text.lines() {
        if line.trim().is_empty() {
            continue;
        }
        let Some(card) = watch_card(line) else {
            watchlist.skipped += 1;
            continue;
        };
        if seen.insert(card.card_id) {
            watchlist.cards.push(card);
        } else {
            watchlist.skipped += 1;
        }
    }
    watchlist
}

/// The map of a watchlist: one line per (card, product) the links table knows, in
/// watchlist order, and how many cards named no TCGplayer product at all. A
/// product two cards claim is written for the first one only.
pub fn mapping(cards: &[Card], links: &HashMap<i64, Vec<i64>>) -> (Vec<String>, usize) {
    let mut lines = Vec::new();
    let mut written: HashSet<i64> = HashSet::new();
    let mut without = 0usize;
    for card in cards {
        let products = links
            .get(&card.card_id)
            .map(Vec::as_slice)
            .unwrap_or_default();
        if products.is_empty() {
            without += 1;
        }
        for product_id in products {
            if written.insert(*product_id) {
                lines.push(product_line(*product_id, card));
            }
        }
    }
    (lines, without)
}

/// Group the link rows by card, query order kept, so a card with two active
/// products keeps both and the file decides which page is opened for whom.
fn linked(rows: Vec<(i64, i64)>) -> HashMap<i64, Vec<i64>> {
    let mut links: HashMap<i64, Vec<i64>> = HashMap::new();
    for (card_id, product_id) in rows {
        links.entry(card_id).or_default().push(product_id);
    }
    links
}

/// Why a run writes nothing, and nothing when it has a map to write: the cards read
/// came out mapped too thin — none of them, or fewer than half of them. `mapped` counts
/// cards and not lines, because a card that owns two products owns two lines and a
/// comparison of lines with cards would be a comparison of two different things. The map
/// is the walk's entire day, so a thin one is not worth the file it would replace: the
/// last good run's list stays on disk and the unit fails, which is what sends the mail. A
/// watchlist that named no card at all is refused before this point, and never reaches it.
fn refusal(read: usize, mapped: usize) -> Option<&'static str> {
    if read == 0 {
        return None;
    }
    if mapped == 0 {
        return Some("no card of the watchlist has an active product link");
    }
    if mapped.saturating_mul(2) < read {
        return Some("fewer than half of the watchlist cards have an active product link");
    }
    None
}

async fn run(args: &Args) -> anyhow::Result<Summary> {
    let text = tokio::fs::read_to_string(&args.watchlist)
        .await
        .with_context(|| format!("read {}", args.watchlist.display()))?;
    let watchlist = parse(&text);
    if watchlist.cards.is_empty() {
        return Err(anyhow!(
            "{} names no watchlist card: {} lines skipped",
            args.watchlist.display(),
            watchlist.skipped,
        ));
    }
    let url = env_url("TCGPRICES_DATABASE_URL")?;
    let mut conn = PgConnection::connect(&url)
        .await
        .context("tcgprices: connect")?;
    // A utility statement, so the simple protocol: this session reads and nothing
    // more, whatever a later statement of it is asked to do.
    sqlx::raw_sql("set default_transaction_read_only = on")
        .execute(&mut conn)
        .await
        .context("tcgprices: read-only session")?;
    let ids: Vec<i64> = watchlist.cards.iter().map(|card| card.card_id).collect();
    let rows = sqlx::query(LINKS_SQL)
        .bind(&ids)
        .fetch_all(&mut conn)
        .await
        .context("tcgprices: pokoin_product_links")?
        .iter()
        .filter_map(|row| {
            let card_id = row.try_get::<i64, _>("card_id").ok()?;
            let product_id = row.try_get::<Option<i64>, _>("product_id").ok().flatten()?;
            Some((card_id, product_id))
        })
        .collect::<Vec<_>>();
    let (lines, without) = mapping(&watchlist.cards, &linked(rows));
    let read = watchlist.cards.len();
    // `lines` counts (card, product) pairs and one card can own two of them, so the
    // refusal is handed cards against cards. A map thinner than half the watchlist is not
    // the walk's day: the list of the last good run is the better file to leave where it
    // is, and the failing exit is what sends the mail.
    let mapped = read - without;
    if let Some(reason) = refusal(read, mapped) {
        return Err(anyhow!(
            "{reason}: {} cards read, {} of them with a product, {} left as it is",
            read,
            mapped,
            args.out.display(),
        ));
    }
    // Past that refusal the map has a line in it, so what lands on disk is never the
    // empty file this command exists to refuse.
    let body = format!("{}\n", lines.join("\n"));
    write_atomic(&args.out, body).await?;
    Ok(Summary {
        read,
        written: lines.len(),
        without,
        skipped: watchlist.skipped,
    })
}

/// The database url, named in the error when it is not there: a map written
/// against the wrong database is a walk that opens the wrong pages.
fn env_url(key: &str) -> anyhow::Result<String> {
    std::env::var(key)
        .ok()
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| anyhow!("{key} is not set"))
}

/// Write `body` into `path` by way of a temp file in the same directory, so the
/// walk never reads a half-written map. The temp file goes when the write fails.
async fn write_atomic(path: &Path, body: String) -> anyhow::Result<()> {
    let name = path
        .file_name()
        .ok_or_else(|| anyhow!("{} is not a file", path.display()))?;
    let dir = path.parent().unwrap_or(Path::new("."));
    let tmp = dir.join(format!(
        "{}.tmp-{}",
        name.to_string_lossy(),
        std::process::id()
    ));
    let result = async {
        tokio::fs::write(&tmp, body.as_bytes())
            .await
            .with_context(|| format!("write {}", tmp.display()))?;
        tokio::fs::rename(&tmp, path)
            .await
            .with_context(|| format!("rename {} to {}", tmp.display(), path.display()))
    }
    .await;
    if result.is_err() {
        let _ = tokio::fs::remove_file(&tmp).await;
    }
    result
}

#[derive(Debug)]
struct Args {
    watchlist: PathBuf,
    out: PathBuf,
}

/// The command line, parsed by hand: two flags, both of them required.
fn parse_args(args: &[String]) -> Result<Args, String> {
    let mut watchlist: Option<PathBuf> = None;
    let mut out: Option<PathBuf> = None;
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--cm-watchlist" => watchlist = Some(value(&mut it, arg)?.into()),
            "--out" => out = Some(value(&mut it, arg)?.into()),
            other => return Err(format!("unknown argument {other}")),
        }
    }
    Ok(Args {
        watchlist: watchlist.ok_or("--cm-watchlist <file> is required")?,
        out: out.ok_or("--out <file> is required")?,
    })
}

/// The file a flag names.
fn value<'a, I: Iterator<Item = &'a String>>(it: &mut I, flag: &str) -> Result<&'a str, String> {
    it.next()
        .map(String::as_str)
        .ok_or_else(|| format!("{flag} needs a file"))
}

pub async fn main(args: Vec<String>) -> ExitCode {
    if args
        .iter()
        .any(|arg| matches!(arg.as_str(), "-h" | "--help"))
    {
        return usage();
    }
    let parsed = match parse_args(&args) {
        Ok(parsed) => parsed,
        Err(error) => {
            eprintln!("map: {error}");
            return usage();
        }
    };
    match run(&parsed).await {
        Ok(summary) => {
            eprintln!(
                "map: {} cards read, {} products written, {} cards without a TCGplayer \
                 product, {} lines skipped",
                summary.read, summary.written, summary.without, summary.skipped
            );
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("map: {error:?}");
            ExitCode::FAILURE
        }
    }
}

/// Usage is printed on stderr because it always comes with a failing exit code.
fn usage() -> ExitCode {
    eprint!("{USAGE}");
    ExitCode::from(2)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn args(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| value.to_string()).collect()
    }

    #[test]
    fn a_watchlist_line_becomes_a_card_with_its_reason_and_rank() {
        let text = json!({"idProduct": 275738, "cardId": "234352", "reason": "listed", "rank": 1});
        let watchlist = parse(&text.to_string());
        assert_eq!(
            watchlist.cards,
            vec![Card {
                card_id: 234352,
                reason: Some(json!("listed")),
                rank: Some(json!(1)),
            }],
        );
        assert_eq!(watchlist.skipped, 0);
    }

    /// Every unusable line is one counted skip: not JSON, not an object, no
    /// `cardId`, a `cardId` that is not a digit string, and a card the file
    /// already named. None of them is fatal, and none of them reaches the output.
    #[test]
    fn each_unusable_line_is_counted_and_nothing_else() {
        let text = [
            json!({"cardId": "1", "reason": "listed", "rank": 1}),
            json!({"cardId": "2"}),
            json!({"idProduct": 275738}),
            json!({"cardId": 3}),
            json!({"cardId": "23x352"}),
            json!({"cardId": ""}),
            json!({"cardId": "-7"}),
            json!({"cardId": "12345678901234567890"}),
            json!("\"just a string\""),
            json!([1, 2]),
            json!(null),
            json!({"cardId": "1", "reason": "viewed"}),
        ]
        .map(|value| value.to_string())
        .join("\n");
        let watchlist = parse(&format!("{text}\n"));
        assert_eq!(
            watchlist
                .cards
                .iter()
                .map(|card| card.card_id)
                .collect::<Vec<_>>(),
            vec![1, 2],
            "the two good lines, in file order, the repeat of card 1 dropped",
        );
        assert_eq!(watchlist.skipped, 10);
        assert_eq!(watchlist.cards[0].reason, Some(json!("listed")));
        // Rank and reason are each optional, and a JSON null is absent.
        assert_eq!(
            watchlist.cards[1],
            Card {
                card_id: 2,
                reason: None,
                rank: None,
            }
        );
    }

    #[test]
    fn blank_lines_and_an_empty_file_are_no_cards_and_no_skips() {
        let blank = parse("\n   \n");
        assert_eq!((blank.cards.len(), blank.skipped), (0, 0));
        let empty = parse("");
        assert_eq!((empty.cards.len(), empty.skipped), (0, 0));
    }

    #[test]
    fn the_output_line_keeps_the_contract_key_order() {
        let card = Card {
            card_id: 713832,
            reason: Some(json!("listed")),
            rank: Some(json!(1)),
        };
        assert_eq!(
            product_line(662185, &card),
            r#"{"productId":662185,"cardId":"713832","reason":"listed","rank":1}"#
        );
        // A line the watchlist gave no rank for carries no rank key at all.
        let bare = Card {
            card_id: 713832,
            reason: None,
            rank: None,
        };
        assert_eq!(
            product_line(662185, &bare),
            r#"{"productId":662185,"cardId":"713832"}"#
        );
    }

    /// The two dedup rules of the map and the order they run in: watchlist order
    /// first, one line per product second. A card that owns two products owns two
    /// pages, and a card whose product an earlier card took is still mapped.
    #[test]
    fn products_are_written_once_and_in_watchlist_order() {
        let cards: Vec<Card> = [10, 20, 30]
            .iter()
            .map(|card_id| Card {
                card_id: *card_id,
                reason: Some(json!("listed")),
                rank: None,
            })
            .collect();
        let links = linked(vec![(20, 500), (10, 700), (10, 701), (30, 500), (40, 900)]);
        let (lines, without) = mapping(&cards, &links);
        assert_eq!(
            lines,
            vec![
                r#"{"productId":700,"cardId":"10","reason":"listed"}"#,
                r#"{"productId":701,"cardId":"10","reason":"listed"}"#,
                r#"{"productId":500,"cardId":"20","reason":"listed"}"#,
            ],
            "card 30 lost product 500 to card 20, and card 40 is not on the watchlist",
        );
        assert_eq!(without, 0);

        let (none, without) = mapping(&cards, &HashMap::new());
        assert!(none.is_empty());
        assert_eq!(without, 3, "no card found a product");
    }

    /// The decision of a run, told without a database: cards read, and of those the cards
    /// that came out with a product. Thinner than half the watchlist may not replace
    /// `--out`; exactly half may. Every other count writes, the empty watchlist included —
    /// a file that named no card is refused on the file itself, before the links table is
    /// asked anything.
    #[test]
    fn a_map_thinner_than_half_the_watchlist_is_refused() {
        let empty = "no card of the watchlist has an active product link";
        let thin = "fewer than half of the watchlist cards have an active product link";
        for (read, mapped, why) in [(340, 0, empty), (340, 1, thin), (340, 169, thin)] {
            assert_eq!(refusal(read, mapped), Some(why), "{mapped} of {read}");
        }
        for (read, mapped) in [(0, 0), (1, 1), (3, 2), (340, 170), (340, 340)] {
            assert_eq!(refusal(read, mapped), None, "{mapped} of {read}");
        }
    }

    #[test]
    fn the_command_line_needs_both_files() {
        let parsed = parse_args(&args(&["--cm-watchlist", "w.jsonl", "--out", "m.jsonl"]))
            .expect("both flags given");
        assert_eq!(parsed.watchlist, PathBuf::from("w.jsonl"));
        assert_eq!(parsed.out, PathBuf::from("m.jsonl"));
        assert_eq!(
            parse_args(&args(&["--cm-watchlist", "w.jsonl"])).unwrap_err(),
            "--out <file> is required"
        );
        assert_eq!(
            parse_args(&args(&["--out"])).unwrap_err(),
            "--out needs a file"
        );
        assert_eq!(
            parse_args(&args(&["--nope"])).unwrap_err(),
            "unknown argument --nope"
        );
    }
}
