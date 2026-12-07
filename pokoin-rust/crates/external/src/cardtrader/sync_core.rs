//! Pure CardTrader ↔ Pokoin inventory sync rules — native port of
//! `_cardtrader_inventory_sync_core.js`. No I/O in this module so every
//! invariant is unit-testable. Invariant: CardTrader inventory ⊆ Pokoin
//! inventory for a connected seller; incomplete/failed exports never
//! destroy linked stock.

use std::collections::{HashMap, HashSet};

use serde::de::{DeserializeSeed, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde::Deserializer as _;
use serde_json::{json, Value};

use crate::error::{clean_text, clean_text_value, f64_field, i64_field, truthy, ValueExt};

pub const POKEMON_GAME_ID: i64 = 5;
pub const SOURCE_IMPORT: &str = "cardtrader_seller_import";
pub const CT_PREFIX: &str = "ct:";
pub const PKN_USDT_PRICE: f64 = 0.005;
/// Sale evidence window for products that left the export between reconciles.
pub const SALE_EVIDENCE_DAYS: i64 = 30;

pub fn marketplace_game_by_cardtrader_id(game_id: i64) -> &'static str {
    match game_id {
        1 => "magic",
        4 => "yugioh",
        5 => "pokemon",
        6 => "flesh_and_blood",
        8 => "digimon",
        9 => "dragon_ball_super",
        10 => "vanguard",
        15 => "one_piece",
        18 => "lorcana",
        20 => "star_wars",
        21 => "union_arena",
        22 => "riftbound",
        23 => "gundam",
        24 => "sorcery",
        26 => "palworld",
        27 => "cyberpunk",
        _ => "",
    }
}

pub fn ct_condition_to_pokoin(raw: &str) -> &'static str {
    match raw.trim().to_lowercase().as_str() {
        "mint" | "near mint" | "nm" => "NM",
        "slightly played" | "sp" | "lp" => "SP",
        "lightly played" | "moderately played" | "mp" => "MP",
        "played" | "heavily played" | "hp" | "pl" => "PL",
        "poor" | "po" => "Poor",
        _ => "NM",
    }
}

pub fn ct_language_to_pokoin(raw: &str) -> &'static str {
    match raw.trim().to_lowercase().as_str() {
        "en" => "EN",
        "it" => "IT",
        "de" => "DE",
        "fr" => "FR",
        "es" => "ES",
        "pt" => "PT",
        "jp" | "ja" => "JP",
        "kr" | "ko" => "KO",
        "zh" | "zh-cn" => "ZH",
        "zh-tw" | "zht" => "ZHT",
        "ru" => "RU",
        "nl" => "NL",
        "pl" => "PL",
        "id" => "ID",
        "th" => "TH",
        "vi" => "VI",
        _ => "EN",
    }
}

/// CardTrader blueprints of Riftbound printings that exist only in Korean
/// (the Korean Fan Festa promos and the "Korean Exclusive" Ahri). Their
/// blueprints carry no `riftbound_language` property, so a seller's product
/// has no language and `ct_language_to_pokoin("")` would store EN. Same three
/// printings as the desk table `market/src/exclusive-print-language.js`
/// (public card id = 2 x blueprint id: 806602, 808824, 817408).
const KOREAN_EXCLUSIVE_RIFTBOUND_BLUEPRINTS: [&str; 3] = ["403301", "404412", "408704"];

/// The only printed language of this CardTrader blueprint, when it is one of
/// the Korean-exclusive Riftbound promos and the product names no language.
/// An explicit CardTrader language is never overridden.
pub fn exclusive_print_language_for_blank(
    blueprint_id: &str,
    language_raw: &str,
) -> Option<&'static str> {
    if !language_raw.trim().is_empty() {
        return None;
    }
    if KOREAN_EXCLUSIVE_RIFTBOUND_BLUEPRINTS.contains(&blueprint_id.trim()) {
        return Some("KO");
    }
    None
}

pub fn empty_summary() -> Value {
    json!({
        "inventory": 0,
        "supportedInventory": 0,
        "pokemonInventory": 0,
        "alreadyLinked": 0,
        "consolidating": 0,
        "matchedExisting": 0,
        "imported": 0,
        "updated": 0,
        "removed": 0,
        "unresolved": 0,
        "skippedNonPokemon": 0,
        "errors": 0,
        "unresolvedItems": [],
        "errorItems": [],
    })
}

fn properties_of(product: &Value) -> &Value {
    product
        .get("properties_hash")
        .filter(|v| v.is_object())
        .or_else(|| product.get("properties").filter(|v| v.is_object()))
        .unwrap_or(&Value::Null)
}

/// `eurPriceFromProduct` — EUR number, price_cents object (EUR first), cents.
pub fn eur_price_from_product(product: &Value) -> Option<f64> {
    if let Some(price) = f64_field(product, &["price"]) {
        return Some(price);
    }
    if let Some(cents) = product.get("price_cents") {
        if let Some(map) = cents.as_object() {
            let eur = map.get("EUR").or_else(|| map.get("eur"));
            if let Some(eur) = eur.and_then(Value::as_f64) {
                return Some(eur / 100.0);
            }
            let first = map.values().find_map(Value::as_f64);
            if let Some(first) = first {
                return Some(first / 100.0);
            }
        }
        if let Some(cents) = cents.as_f64() {
            return Some(cents / 100.0);
        }
    }
    None
}

pub fn pkn_from_product(product: &Value) -> Option<f64> {
    let eur = eur_price_from_product(product)?;
    if eur <= 0.0 {
        return None;
    }
    Some((eur / PKN_USDT_PRICE * 100.0).round() / 100.0)
}

/// CT blueprint id → Pokoin public card_id (ct_id × 2).
pub fn public_card_id_from_blueprint(blueprint_id: &str) -> Option<String> {
    let raw = clean_text(Some(blueprint_id), 80);
    if raw.is_empty() || !raw.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let value: u128 = raw.parse().ok()?;
    if value == 0 || value > u64::MAX as u128 {
        return None;
    }
    Some((value * 2).to_string())
}

/// A CardTrader product id as the export must carry it: a positive integer.
/// Anything else (`""` from an unread id, `"12.0"`, `"abc"`) means the export
/// row was not understood and must never count as "present" or "absent".
pub fn is_ct_product_id(id: &str) -> bool {
    !id.is_empty() && id.chars().all(|c| c.is_ascii_digit())
}

pub fn ct_source_listing_id(product_id: &str) -> String {
    let id = clean_text(Some(product_id), 80);
    if id.is_empty() {
        String::new()
    } else {
        format!("{CT_PREFIX}{id}")
    }
}

pub fn parse_ct_product_id(source_listing_id: &str) -> String {
    let raw = clean_text(Some(source_listing_id), 160).to_lowercase();
    for prefix in ["ct:", "cardtrader:"] {
        if let Some(rest) = raw.strip_prefix(prefix) {
            if !rest.is_empty() && rest.chars().all(|c| c.is_ascii_digit()) {
                return rest.to_string();
            }
        }
    }
    String::new()
}

/// `pokoin:<uuid>` user_data_field → listing id.
pub fn parse_pokoin_listing_id(user_data_field: &str) -> String {
    let raw = clean_text(Some(user_data_field), 160);
    if let Some(rest) = raw.strip_prefix("pokoin:") {
        if rest.len() == 36 {
            let ok = rest.chars().enumerate().all(|(index, c)| {
                if matches!(index, 8 | 13 | 18 | 23) {
                    c == '-'
                } else {
                    c.is_ascii_hexdigit()
                }
            });
            if ok {
                return rest.to_lowercase();
            }
        }
    }
    String::new()
}

/// The normalized product the reconcile works with (`normalizeProduct`).
/// It holds only what Pokoin reads, never the export row: a 12,523-product
/// export kept as JSON took the job from 25 MB to 1.77 GB (Pi, 2026-10-10).
#[derive(Clone, Debug)]
pub struct NormalizedProduct {
    pub id: String,
    pub blueprint_id: String,
    pub game_id: Option<i64>,
    pub quantity: i64,
    pub name: String,
    pub condition: &'static str,
    pub language: &'static str,
    pub reverse: bool,
    pub first_edition: bool,
    pub signed: bool,
    pub altered: bool,
    pub graded: bool,
    pub price_pkn: Option<f64>,
    pub user_data_field: String,
    pub description: String,
    /// Properties name a Pokémon facet (pokemon_language / pokemon_reverse).
    pub pokemon_properties: bool,
    /// Property collector_number / pokemon_number (Power Tools matching).
    pub collector_number: String,
    /// expansion.name_en / expansion_name (Power Tools set hint).
    pub expansion_name: String,
    /// CardTrader's own properties as sent, keys sorted (`{"condition":
    /// "Mint", …}`): two products with the same value are the same thing on
    /// CardTrader, whatever Pokoin maps them to (Mint and Near Mint are both NM).
    pub properties_key: String,
}

pub fn normalize_product(product: &Value) -> NormalizedProduct {
    let props = properties_of(product);
    // CardTrader sends ids as JSON numbers: Node read them with String(value).
    let id = crate::error::clean_text_value(product.get("id").unwrap_or(&Value::Null), 80);
    let blueprint_id = crate::error::clean_text_value(
        product
            .get("blueprint_id")
            .or_else(|| product.get("blueprintId"))
            .unwrap_or(&Value::Null),
        80,
    );
    let game_id = i64_field(product, &["game_id", "gameId"]);
    let quantity = i64_field(product, &["quantity", "qty"]).unwrap_or(0).max(0);
    let name = clean_text(
        product
            .get("name_en")
            .and_then(Value::as_str)
            .or_else(|| product.get("name").and_then(Value::as_str))
            .or_else(|| product.pointer("/blueprint/name").and_then(Value::as_str)),
        240,
    );
    let condition = ct_condition_to_pokoin(
        props
            .get("condition")
            .and_then(Value::as_str)
            .unwrap_or_default(),
    );
    // Every game names its own facets (`riftbound_language`, `lorcana_foil`,
    // `fow_first_edition`, …); reading only Pokémon's and Magic's made every
    // other game's copy English and non-foil, so a pushed French foil
    // Riftbound card never matched its own product.
    let game_property = |suffix: &str| {
        props.as_object().and_then(|map| {
            map.iter()
                .find(|(name, _)| name.ends_with(suffix))
                .map(|(_, value)| value)
        })
    };
    let language_raw = props
        .get("pokemon_language")
        .or_else(|| props.get("mtg_language"))
        .or_else(|| props.get("language"))
        .or_else(|| game_property("_language"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    let language = exclusive_print_language_for_blank(&blueprint_id, language_raw)
        .unwrap_or_else(|| ct_language_to_pokoin(language_raw));
    let boolean =
        |value: &Value| matches!(value, Value::Bool(true)) || value.as_str() == Some("true");
    let reverse = props.get("pokemon_reverse").map(truthy).unwrap_or(false)
        || props.get("mtg_foil").map(truthy).unwrap_or(false)
        || props.get("foil").map(truthy).unwrap_or(false)
        || game_property("_foil").is_some_and(boolean);
    let first_edition = props
        .get("pokemon_first_edition")
        .map(truthy)
        .unwrap_or(false)
        || props.get("first_edition").map(truthy).unwrap_or(false)
        || game_property("_first_edition").is_some_and(boolean);
    let graded = product.get("graded").map(truthy).unwrap_or(false);
    NormalizedProduct {
        id,
        blueprint_id,
        game_id,
        quantity,
        name,
        condition,
        language,
        reverse,
        first_edition,
        signed: props.get("signed").map(truthy).unwrap_or(false),
        altered: props.get("altered").map(truthy).unwrap_or(false),
        graded,
        price_pkn: pkn_from_product(product),
        user_data_field: clean_text(
            product
                .get("user_data_field")
                .or_else(|| product.get("userDataField"))
                .and_then(Value::as_str),
            160,
        ),
        description: clean_text(product.get("description").and_then(Value::as_str), 500),
        pokemon_properties: props.get("pokemon_language").is_some()
            || props.get("pokemon_reverse").is_some(),
        collector_number: clean_text(
            props
                .get("collector_number")
                .or_else(|| props.get("pokemon_number"))
                .and_then(Value::as_str),
            40,
        ),
        expansion_name: product
            .pointer("/expansion/name_en")
            .or_else(|| product.get("expansion_name"))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        properties_key: props
            .as_object()
            .map(|map| {
                serde_json::to_string(&map.iter().collect::<std::collections::BTreeMap<_, _>>())
                    .unwrap_or_default()
            })
            .unwrap_or_default(),
    }
}

pub fn is_pokemon_product(product: &NormalizedProduct) -> bool {
    match product.game_id {
        None => product.pokemon_properties || !product.blueprint_id.is_empty(),
        Some(id) => id == POKEMON_GAME_ID,
    }
}

/// Top-level keys of a `/products/export` row that Pokoin reads
/// (`normalize_product`, the dry-run sample). Any other key is skipped while
/// the body is parsed, never built as JSON.
pub const EXPORT_ROW_KEYS: &[&str] = &[
    "id",
    "blueprint_id",
    "blueprintId",
    "game_id",
    "gameId",
    "quantity",
    "qty",
    "name_en",
    "name",
    "blueprint",
    "properties_hash",
    "properties",
    "graded",
    "price",
    "price_cents",
    "priceCents",
    "user_data_field",
    "userDataField",
    "description",
    "expansion",
    "expansion_name",
    "state",
];

/// Export rows kept as slim JSON for the dry-run sample.
pub const EXPORT_SAMPLE_ROWS: usize = 10;

/// A `/products/export` read row by row (`fetchProductsExport`).
#[derive(Debug, Default)]
pub struct ProductsExport {
    /// Rows whose id is a CardTrader product id, normalized.
    pub products: Vec<NormalizedProduct>,
    /// Rows whose id was not understood. Such an export cannot say which
    /// products are absent, so it never allows a destructive step.
    pub unparsed_rows: usize,
    /// The first rows, cut to [`EXPORT_ROW_KEYS`].
    pub sample: Vec<Value>,
}

impl ProductsExport {
    /// Every row of the export, parsed or not.
    pub fn rows(&self) -> usize {
        self.products.len() + self.unparsed_rows
    }

    /// An export already held as JSON rows (tests, fixtures).
    pub fn from_rows(rows: &[Value]) -> Self {
        let mut export = Self::default();
        for row in rows {
            export.push(slim_export_row(row));
        }
        export
    }

    /// Parse a JSON array one row at a time; only one row is ever held as
    /// JSON. Errs when the body is not exactly one JSON array.
    pub fn from_reader(reader: impl std::io::Read) -> serde_json::Result<Self> {
        let mut deserializer = serde_json::Deserializer::from_reader(reader);
        let export = (&mut deserializer).deserialize_seq(ExportVisitor)?;
        deserializer.end()?;
        Ok(export)
    }

    fn push(&mut self, row: Value) {
        if self.sample.len() < EXPORT_SAMPLE_ROWS {
            self.sample.push(row.clone());
        }
        let product = normalize_product(&row);
        if is_ct_product_id(&product.id) {
            self.products.push(product);
        } else {
            self.unparsed_rows += 1;
        }
    }
}

/// An export row cut to [`EXPORT_ROW_KEYS`]; a row that is not an object
/// has no readable id and becomes `null`.
pub fn slim_export_row(row: &Value) -> Value {
    match row.as_object() {
        Some(map) => Value::Object(
            map.iter()
                .filter(|(key, _)| EXPORT_ROW_KEYS.contains(&key.as_str()))
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect(),
        ),
        None => Value::Null,
    }
}

struct ExportVisitor;

impl<'de> Visitor<'de> for ExportVisitor {
    type Value = ProductsExport;

    fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
        formatter.write_str("an array of CardTrader products")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut rows: A) -> Result<ProductsExport, A::Error> {
        let mut export = ProductsExport::default();
        while let Some(row) = rows.next_element_seed(ExportRowSeed)? {
            export.push(row);
        }
        Ok(export)
    }
}

/// One export row as [`slim_export_row`] would cut it, built straight from
/// the parser.
struct ExportRowSeed;

impl<'de> DeserializeSeed<'de> for ExportRowSeed {
    type Value = Value;

    fn deserialize<D: serde::Deserializer<'de>>(self, deserializer: D) -> Result<Value, D::Error> {
        deserializer.deserialize_any(ExportRowSeed)
    }
}

impl<'de> Visitor<'de> for ExportRowSeed {
    type Value = Value;

    fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
        formatter.write_str("a CardTrader product")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut fields: A) -> Result<Value, A::Error> {
        let mut row = serde_json::Map::new();
        while let Some(ExportRowKey(key)) = fields.next_key()? {
            match key {
                Some(key) => {
                    row.insert(key.to_string(), fields.next_value()?);
                }
                None => {
                    fields.next_value::<IgnoredAny>()?;
                }
            }
        }
        Ok(Value::Object(row))
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut items: A) -> Result<Value, A::Error> {
        while items.next_element::<IgnoredAny>()?.is_some() {}
        Ok(Value::Null)
    }

    fn visit_bool<E: serde::de::Error>(self, _: bool) -> Result<Value, E> {
        Ok(Value::Null)
    }

    fn visit_i64<E: serde::de::Error>(self, _: i64) -> Result<Value, E> {
        Ok(Value::Null)
    }

    fn visit_u64<E: serde::de::Error>(self, _: u64) -> Result<Value, E> {
        Ok(Value::Null)
    }

    fn visit_f64<E: serde::de::Error>(self, _: f64) -> Result<Value, E> {
        Ok(Value::Null)
    }

    fn visit_str<E: serde::de::Error>(self, _: &str) -> Result<Value, E> {
        Ok(Value::Null)
    }

    fn visit_unit<E: serde::de::Error>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }
}

/// A row key: its [`EXPORT_ROW_KEYS`] entry, or `None` to skip the value.
struct ExportRowKey(Option<&'static str>);

impl<'de> serde::Deserialize<'de> for ExportRowKey {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct KeyVisitor;
        impl Visitor<'_> for KeyVisitor {
            type Value = ExportRowKey;

            fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
                formatter.write_str("a product field name")
            }

            fn visit_str<E: serde::de::Error>(self, key: &str) -> Result<ExportRowKey, E> {
                Ok(ExportRowKey(
                    EXPORT_ROW_KEYS.iter().copied().find(|known| *known == key),
                ))
            }
        }
        deserializer.deserialize_str(KeyVisitor)
    }
}

pub fn marketplace_game_for_product(product: &NormalizedProduct) -> &'static str {
    match product.game_id {
        None => {
            if is_pokemon_product(product) {
                "pokemon"
            } else {
                ""
            }
        }
        Some(id) => marketplace_game_by_cardtrader_id(id),
    }
}

/// `facetKey` — card + condition + language + boolean facet columns.
pub fn facet_key(
    card_id: &str,
    condition: &str,
    language: &str,
    reverse: bool,
    first_edition: bool,
    signed: bool,
    altered: bool,
    graded: bool,
) -> String {
    [
        clean_text(Some(card_id), 80),
        if condition.trim().is_empty() {
            "NM".to_string()
        } else {
            clean_text(Some(condition), 20).to_uppercase()
        },
        if language.trim().is_empty() {
            "EN".to_string()
        } else {
            clean_text(Some(language), 10).to_uppercase()
        },
        (if reverse { "1" } else { "0" }).to_string(),
        (if first_edition { "1" } else { "0" }).to_string(),
        (if signed { "1" } else { "0" }).to_string(),
        (if altered { "1" } else { "0" }).to_string(),
        (if graded { "1" } else { "0" }).to_string(),
    ]
    .join("|")
}

pub fn is_ct_linked_source(source_listing_id: &str) -> bool {
    clean_text(Some(source_listing_id), 160).starts_with(CT_PREFIX)
}

/// One seller listing row as the planner sees it (a
/// `marketplace_user_listings` row in JS-object form).
#[derive(Clone, Debug, PartialEq)]
pub struct ListingRow {
    pub id: String,
    pub card_id: String,
    pub quantity_available: i64,
    pub status: String,
    pub source_listing_id: String,
    /// created_at as unix ms (the sale-evidence lower bound).
    pub created_ms: Option<i64>,
}

pub fn listing_row(value: &Value) -> ListingRow {
    ListingRow {
        id: clean_text_value(value.get("id").unwrap_or(&Value::Null), 80),
        card_id: clean_text_value(value.get("card_id").unwrap_or(&Value::Null), 80),
        quantity_available: i64_field(value, &["quantity_available"]).unwrap_or(0),
        status: clean_text_value(value.get("status").unwrap_or(&Value::Null), 40),
        source_listing_id: clean_text_value(
            value.get("source_listing_id").unwrap_or(&Value::Null),
            160,
        ),
        created_ms: value
            .get("created_at")
            .and_then(Value::as_str)
            .and_then(crate::time_util::ms_from_iso),
    }
}

/// A linked listing an earlier complete run already settled as gone from
/// CardTrader: sold out at zero, its product link already marked missing.
/// Removing it again changes nothing, yet it re-fetched up to 5,000 CardTrader
/// orders and rewrote every such row on every run (2026-10-10: 400 rows).
pub fn settled_absent(
    listing: &ListingRow,
    product_id: &str,
    link_missing: &HashMap<String, bool>,
) -> bool {
    listing.status == "sold_out"
        && listing.quantity_available <= 0
        && link_missing.get(product_id) == Some(&true)
}

/// `destructiveReconcileGate`.
pub fn destructive_reconcile_gate(
    complete: bool,
    export_ok: bool,
    products_array: bool,
) -> (bool, &'static str) {
    if !export_ok {
        return (false, "export_failed");
    }
    if !complete {
        return (false, "incomplete_snapshot");
    }
    if !products_array {
        return (false, "invalid_products");
    }
    (true, "complete_ok")
}

/// How one CT product attaches given existing seller listings (`resolveProductAttachment`).
#[derive(Clone, Debug, PartialEq)]
pub enum Attachment {
    AlreadyLinked {
        listing: ListingRow,
    },
    LinkExisting {
        listing: ListingRow,
        facet_key: Option<String>,
    },
    Unresolved {
        reason: &'static str,
        candidates: usize,
    },
    Import,
}

pub struct AttachmentIndex {
    /// One row per linked product: its oldest member, carrying the copies of
    /// every member (several identical listings share one product,
    /// cardtrader::group).
    pub by_source_id: HashMap<String, ListingRow>,
    /// Every member listing of each linked product.
    pub members: HashMap<String, Vec<ListingRow>>,
    pub by_listing_id: HashMap<String, ListingRow>,
    pub unlinked_by_facet: HashMap<String, Vec<ListingRow>>,
}

impl AttachmentIndex {
    pub fn build(listings: &[ListingRow]) -> Self {
        let mut members: HashMap<String, Vec<ListingRow>> = HashMap::new();
        let mut by_listing_id = HashMap::new();
        let mut unlinked_by_facet: HashMap<String, Vec<ListingRow>> = HashMap::new();
        for row in listings {
            let row = row.clone();
            by_listing_id.insert(row.id.clone(), row.clone());
            if is_ct_linked_source(&row.source_listing_id) {
                members
                    .entry(row.source_listing_id.clone())
                    .or_default()
                    .push(row);
            } else if row.status == "active" || row.status == "paused" || row.status.is_empty() {
                let facet = listing_facet(&row);
                unlinked_by_facet.entry(facet).or_default().push(row);
            }
        }
        let by_source_id = members
            .iter()
            .map(|(source, rows)| (source.clone(), group_row(rows)))
            .collect();
        Self {
            by_source_id,
            members,
            by_listing_id,
            unlinked_by_facet,
        }
    }
}

/// A product's members as one row: the oldest member, the copies of all, and
/// `sold_out` only when every member is.
fn group_row(rows: &[ListingRow]) -> ListingRow {
    let mut oldest = rows
        .iter()
        .min_by(|a, b| {
            a.created_ms
                .unwrap_or(i64::MAX)
                .cmp(&b.created_ms.unwrap_or(i64::MAX))
                .then(a.id.cmp(&b.id))
        })
        .cloned()
        .unwrap_or_else(|| rows[0].clone());
    if rows.len() > 1 {
        oldest.quantity_available = rows.iter().map(|row| row.quantity_available.max(0)).sum();
        if let Some(live) = rows
            .iter()
            .find(|row| row.status == "active")
            .or_else(|| rows.iter().find(|row| row.status == "paused"))
        {
            oldest.status = live.status.clone();
        }
    }
    oldest
}

fn members_of(rows: &[ListingRow], primary: &str) -> Vec<crate::cardtrader::group::Member> {
    rows.iter()
        .map(|row| crate::cardtrader::group::Member {
            id: row.id.clone(),
            quantity: row.quantity_available,
            primary: row.id == primary,
            created_ms: row.created_ms.unwrap_or(0),
        })
        .collect()
}

fn listing_facet(row: &ListingRow) -> String {
    facet_key(&row.card_id, "", "", false, false, false, false, false)
}

fn row_bool(value: &Value, key: &str) -> bool {
    match value.get(key) {
        Some(Value::Bool(b)) => *b,
        Some(Value::String(s)) => s == "t",
        _ => false,
    }
}

/// facet key computed from a full listing JS row (uses stored facet columns).
pub fn facet_key_of_row(row: &Value) -> String {
    facet_key(
        &clean_text_value(
            row.get("card_id")
                .or_else(|| row.get("cardId"))
                .unwrap_or(&Value::Null),
            80,
        ),
        &clean_text_value(row.get("condition").unwrap_or(&Value::Null), 20),
        &clean_text_value(row.get("language").unwrap_or(&Value::Null), 10),
        // The finish its CardTrader product carries (foil_state included).
        crate::cardtrader::push::push_foil(row) || row_bool(row, "reverse"),
        row_bool(row, "first_edition") || row_bool(row, "firstEdition"),
        row_bool(row, "signed"),
        row_bool(row, "altered"),
        row_bool(row, "graded"),
    )
}

pub fn resolve_product_attachment(
    product: &NormalizedProduct,
    index: &mut AttachmentIndex,
) -> Attachment {
    let source_id = ct_source_listing_id(&product.id);
    let card_id = public_card_id_from_blueprint(&product.blueprint_id);

    if let Some(listing) = index.by_source_id.get(&source_id).cloned() {
        return Attachment::AlreadyLinked { listing };
    }

    let pokoin_id = parse_pokoin_listing_id(&product.user_data_field);
    if !pokoin_id.is_empty() {
        if let Some(listing) = index.by_listing_id.get(&pokoin_id).cloned() {
            // A listing sells one CardTrader product; re-linking it here made one plan link
            // and remove it, or flip the link every run; see specs/logika/ReconcilePlan.sc.
            let linked_ct_id = parse_ct_product_id(&listing.source_listing_id);
            if !linked_ct_id.is_empty() && linked_ct_id != product.id {
                return Attachment::Unresolved {
                    reason: "listing_linked_elsewhere",
                    candidates: 0,
                };
            }
            return Attachment::LinkExisting {
                listing,
                facet_key: None,
            };
        }
    }

    if let Some(ref card_id) = card_id {
        let facet = facet_key(
            card_id,
            product.condition,
            product.language,
            product.reverse,
            product.first_edition,
            product.signed,
            product.altered,
            product.graded,
        );
        let candidates = index
            .unlinked_by_facet
            .get(&facet)
            .cloned()
            .unwrap_or_default();
        if candidates.len() == 1 {
            return Attachment::LinkExisting {
                listing: candidates[0].clone(),
                facet_key: Some(facet),
            };
        }
        if candidates.len() > 1 {
            return Attachment::Unresolved {
                reason: "ambiguous_facet_match",
                candidates: candidates.len(),
            };
        }
    }

    if card_id.is_none() {
        return Attachment::Unresolved {
            reason: "unmapped_blueprint",
            candidates: 0,
        };
    }

    Attachment::Import
}

/// Planned action for one reconcile pass (`planInventoryReconcile`).
#[derive(Clone, Debug)]
pub enum PlannedAction {
    Noop {
        product_id: String,
        listing_id: String,
    },
    UpdateQty {
        product_id: String,
        listing_id: String,
        quantity: i64,
    },
    /// CardTrader's quantity of a product several listings share, spread over
    /// them (`group::distribute`): (listing id, its new quantity).
    UpdateGroupQty {
        product_id: String,
        primary_id: String,
        changes: Vec<(String, i64)>,
    },
    Link {
        product_id: String,
        listing_id: String,
    },
    Import {
        product_id: String,
        card_id: String,
        listing_id: String,
    },
    Remove {
        product_id: String,
        listing_id: String,
        source_id: String,
    },
    Unresolved {
        product_id: String,
        reason: &'static str,
    },
}

pub struct ReconcilePlan {
    pub allow_destructive: bool,
    pub gate_reason: &'static str,
    pub summary: Value,
    pub actions: Vec<PlannedAction>,
    pub pokoin_only_ids: Vec<String>,
}

/// `link_missing`: CardTrader product id → its product link's
/// `missing_from_ct`, for [`settled_absent`].
pub fn plan_inventory_reconcile(
    export: &ProductsExport,
    listings: &[ListingRow],
    link_missing: &HashMap<String, bool>,
    export_complete: bool,
    export_ok: bool,
) -> ReconcilePlan {
    plan_inventory_reconcile_with(
        export,
        listings,
        link_missing,
        Some(&HashSet::new()),
        export_complete,
        export_ok,
    )
}

/// [`plan_inventory_reconcile`], leaving the quantity of the products in
/// `consolidating` alone (an open `job cardtrader-group-products` group:
/// its members already hold copies CardTrader gets back only at the end).
/// `None`: the open groups could not be read, so no product several listings
/// share has its quantity touched this run (fail closed); a product of one
/// listing still syncs.
pub fn plan_inventory_reconcile_with(
    export: &ProductsExport,
    listings: &[ListingRow],
    link_missing: &HashMap<String, bool>,
    consolidating: Option<&HashSet<String>>,
    export_complete: bool,
    export_ok: bool,
) -> ReconcilePlan {
    let (allow_destructive, gate_reason) =
        destructive_reconcile_gate(export_complete, export_ok, true);
    let mut summary = empty_summary();
    summary["inventory"] = json!(export.products.len());

    let mut index = AttachmentIndex::build(listings);
    // Listings linked before this run: the mass-removal guard's denominator.
    // Planned imports and links must not dilute it (specs/tla/ct-reconcile),
    // and neither may rows already settled as sold out.
    let linked_before = index
        .members
        .iter()
        .flat_map(|(source_id, rows)| rows.iter().map(move |row| (source_id, row)))
        .filter(|(source_id, row)| {
            !settled_absent(row, &parse_ct_product_id(source_id), link_missing)
        })
        .count();
    let mut pokoin_only_ids: HashSet<String> = HashSet::new();
    for row in listings {
        if !is_ct_linked_source(&row.source_listing_id) {
            pokoin_only_ids.insert(row.id.clone());
        }
    }

    let mut actions = Vec::new();
    let mut seen_product_ids: HashSet<String> = HashSet::new();
    let unparsed_rows = export.unparsed_rows;

    for product in &export.products {
        // Present in the export, whatever its game: a skipped product is not
        // a vanished one, so its linked listing must never be removed.
        seen_product_ids.insert(product.id.clone());
        let game = marketplace_game_for_product(product);
        if game.is_empty() {
            summary["skippedNonPokemon"].incr(1);
            continue;
        }
        summary["supportedInventory"].incr(1);
        if game == "pokemon" {
            summary["pokemonInventory"].incr(1);
        }
        let source_id = ct_source_listing_id(&product.id);
        let decision = resolve_product_attachment(product, &mut index);
        match decision {
            Attachment::Unresolved { reason, candidates } => {
                summary["unresolved"].incr(1);
                let mut item = json!({ "ctProductId": product.id, "reason": reason });
                if candidates > 0 {
                    item["candidates"] = json!(candidates);
                }
                summary["unresolvedItems"]
                    .as_array_mut()
                    .unwrap()
                    .push(item);
                actions.push(PlannedAction::Unresolved {
                    product_id: product.id.clone(),
                    reason,
                });
            }
            Attachment::AlreadyLinked { listing } => {
                summary["alreadyLinked"].incr(1);
                let group = index.members.get(&source_id).filter(|rows| rows.len() > 1);
                let held = match consolidating {
                    Some(open) => open.contains(&product.id),
                    None => group.is_some(),
                };
                if held {
                    summary["consolidating"].incr(1);
                    actions.push(PlannedAction::Noop {
                        product_id: product.id.clone(),
                        listing_id: listing.id.clone(),
                    });
                } else if let Some(rows) = group {
                    let primary = parse_pokoin_listing_id(&product.user_data_field);
                    let changes = crate::cardtrader::group::distribute(
                        &members_of(rows, &primary),
                        product.quantity,
                    );
                    if changes.is_empty() {
                        actions.push(PlannedAction::Noop {
                            product_id: product.id.clone(),
                            listing_id: listing.id.clone(),
                        });
                    } else {
                        summary["updated"].incr(1);
                        actions.push(PlannedAction::UpdateGroupQty {
                            product_id: product.id.clone(),
                            primary_id: if rows.iter().any(|row| row.id == primary) {
                                primary
                            } else {
                                listing.id.clone()
                            },
                            changes,
                        });
                    }
                } else if listing.quantity_available != product.quantity {
                    summary["updated"].incr(1);
                    actions.push(PlannedAction::UpdateQty {
                        product_id: product.id.clone(),
                        listing_id: listing.id.clone(),
                        quantity: product.quantity,
                    });
                } else {
                    actions.push(PlannedAction::Noop {
                        product_id: product.id.clone(),
                        listing_id: listing.id.clone(),
                    });
                }
            }
            Attachment::LinkExisting { listing, facet_key } => {
                summary["matchedExisting"].incr(1);
                if let Some(facet) = facet_key {
                    index.unlinked_by_facet.insert(facet, Vec::new());
                }
                index
                    .by_source_id
                    .insert(source_id.clone(), listing.clone());
                index
                    .members
                    .insert(source_id.clone(), vec![listing.clone()]);
                if let Some(entry) = index.by_listing_id.get_mut(&listing.id) {
                    entry.source_listing_id = source_id.clone();
                }
                pokoin_only_ids.remove(&listing.id);
                actions.push(PlannedAction::Link {
                    product_id: product.id.clone(),
                    listing_id: listing.id.clone(),
                });
            }
            Attachment::Import => {
                summary["imported"].incr(1);
                let card_id =
                    public_card_id_from_blueprint(&product.blueprint_id).unwrap_or_default();
                let synthetic = format!("import:{}", product.id);
                index.by_source_id.insert(
                    source_id.clone(),
                    ListingRow {
                        id: synthetic.clone(),
                        card_id: String::new(),
                        quantity_available: 0,
                        status: String::new(),
                        source_listing_id: source_id.clone(),
                        created_ms: None,
                    },
                );
                actions.push(PlannedAction::Import {
                    product_id: product.id.clone(),
                    card_id,
                    listing_id: synthetic,
                });
            }
        }
    }

    // Safety beyond Node: an export with any row whose id was not understood
    // cannot say which products are absent, so nothing may be removed
    // because of it (2026-10-09: numeric ids read as "" removed 12,918).
    let mut allow_destructive = allow_destructive;
    let mut gate_reason = gate_reason;
    if unparsed_rows > 0 {
        allow_destructive = false;
        gate_reason = "unparsed_export";
        summary["unparsedRows"] = json!(unparsed_rows);
    }
    if allow_destructive {
        // Every member of a vanished product is removed, not only one.
        let mut linked: Vec<(String, ListingRow)> = index
            .by_source_id
            .iter()
            .flat_map(|(source_id, row)| match index.members.get(source_id) {
                Some(rows) if !rows.is_empty() => rows
                    .iter()
                    .map(|member| (source_id.clone(), member.clone()))
                    .collect::<Vec<_>>(),
                _ => vec![(source_id.clone(), row.clone())],
            })
            .collect();
        linked.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.id.cmp(&b.1.id)));
        for (source_id, listing) in linked {
            let product_id = parse_ct_product_id(&source_id);
            if product_id.is_empty() || seen_product_ids.contains(&product_id) {
                continue;
            }
            if !is_ct_linked_source(if listing.source_listing_id.is_empty() {
                &source_id
            } else {
                &listing.source_listing_id
            }) {
                continue;
            }
            if settled_absent(&listing, &product_id, link_missing) {
                continue;
            }
            summary["removed"].incr(1);
            actions.push(PlannedAction::Remove {
                product_id,
                listing_id: listing.id.clone(),
                source_id,
            });
        }
    }

    // Safety beyond Node: one run never removes most of a seller's linked
    // listings. A real mass delisting needs a second look, not a timer.
    let removals = actions
        .iter()
        .filter(|a| matches!(a, PlannedAction::Remove { .. }))
        .count();
    let linked_total = linked_before;
    if removals > MASS_REMOVAL_MIN && removals * 2 > linked_total {
        tracing::error!(
            removals,
            linked_total,
            "cardtrader reconcile mass removal blocked"
        );
        actions.retain(|a| !matches!(a, PlannedAction::Remove { .. }));
        summary["removed"] = json!(0);
        summary["massRemovalBlocked"] = json!(removals);
        allow_destructive = false;
        gate_reason = "mass_removal_guard";
    }

    ReconcilePlan {
        allow_destructive,
        gate_reason,
        summary,
        actions,
        pokoin_only_ids: pokoin_only_ids.into_iter().collect(),
    }
}

/// Above this many removals in one run, removing more than half of a seller's
/// linked listings is refused (`mass_removal_guard`).
pub const MASS_REMOVAL_MIN: usize = 100;

/// Order states that are not a completed sale.
pub fn order_is_sale(order: &Value) -> bool {
    let state = clean_text(order.get("state").and_then(Value::as_str), 40).to_lowercase();
    !matches!(
        state.as_str(),
        "pending" | "canceled" | "cancelled" | "request_for_cancel_accepted"
    )
}

/// Order keys sale evidence and sale records read.
const SALE_ORDER_KEYS: &[&str] = &["id", "code", "state", "order_items"];
/// Order item keys sale evidence and sale records read.
const SALE_ITEM_KEYS: &[&str] = &[
    "id",
    "order_item_id",
    "orderItemId",
    "product_id",
    "productId",
    "seller_product_id",
    "sellerProductId",
    "product",
    "quantity",
    "qty",
    "seller_price",
    "name",
    "created_at",
    "blueprint_id",
    "blueprintId",
    "user_data_field",
    "userDataField",
];

/// A seller order cut to what the reconcile reads (`sale_items_by_product`,
/// `record_cardtrader_sale`); buyer, addresses and totals are dropped.
pub fn slim_sale_order(order: Value) -> Value {
    let Value::Object(fields) = order else {
        return order;
    };
    Value::Object(
        fields
            .into_iter()
            .filter(|(key, _)| SALE_ORDER_KEYS.contains(&key.as_str()))
            .map(|(key, value)| match value {
                Value::Array(items) if key == "order_items" => (
                    key,
                    Value::Array(
                        items
                            .into_iter()
                            .map(|item| keep_keys(item, SALE_ITEM_KEYS))
                            .collect(),
                    ),
                ),
                value => (key, value),
            })
            .collect(),
    )
}

fn keep_keys(value: Value, keys: &[&str]) -> Value {
    match value {
        Value::Object(fields) => Value::Object(
            fields
                .into_iter()
                .filter(|(key, _)| keys.contains(&key.as_str()))
                .collect(),
        ),
        other => other,
    }
}

/// productId → [{order, item}] for every real CardTrader seller sale. The
/// pair's order is the order without its items: each item used to carry a
/// copy of every other item of its order.
pub fn sale_items_by_product(orders: &[Value]) -> HashMap<String, Vec<(Value, Value)>> {
    let mut by_product: HashMap<String, Vec<(Value, Value)>> = HashMap::new();
    for order in orders {
        if !order_is_sale(order) {
            continue;
        }
        let Some(items) = order.get("order_items").and_then(Value::as_array) else {
            continue;
        };
        let header = match order.as_object() {
            Some(fields) => Value::Object(
                fields
                    .iter()
                    .filter(|(key, _)| key.as_str() != "order_items")
                    .map(|(key, value)| (key.clone(), value.clone()))
                    .collect(),
            ),
            None => order.clone(),
        };
        for item in items {
            let product_id = crate::error::clean_text_value(
                item.get("product_id")
                    .or_else(|| item.get("productId"))
                    .or_else(|| item.pointer("/product/id"))
                    .unwrap_or(&Value::Null),
                80,
            );
            if product_id.is_empty() {
                continue;
            }
            by_product
                .entry(product_id)
                .or_default()
                .push((header.clone(), item.clone()));
        }
    }
    by_product
}

/// `classifyVanishedProduct` — sold only with sale evidence after linking.
#[derive(Clone, Debug, PartialEq)]
pub enum VanishedVerdict {
    Sold { sales: Vec<(Value, Value)> },
    Delisted,
    Unknown,
}

pub fn classify_vanished_product(
    product_id: &str,
    listing_created_at: Option<i64>,
    sales: Option<&HashMap<String, Vec<(Value, Value)>>>,
) -> VanishedVerdict {
    let Some(sales) = sales else {
        return VanishedVerdict::Unknown;
    };
    let matches = sales
        .get(product_id)
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter(|(_, item)| {
            match (
                listing_created_at,
                item.get("created_at")
                    .and_then(Value::as_str)
                    .and_then(crate::time_util::ms_from_iso),
            ) {
                (Some(listed), Some(sold)) => sold >= listed,
                _ => true,
            }
        })
        .collect::<Vec<_>>();
    if matches.is_empty() {
        VanishedVerdict::Delisted
    } else {
        VanishedVerdict::Sold { sales: matches }
    }
}

/// `oneDayReadyAssetRow`.
pub fn one_day_ready_asset_row(product: &NormalizedProduct, card_id: &str, meta: &Value) -> Value {
    let clean_meta = |key: &str| clean_text_value(meta.get(key).unwrap_or(&Value::Null), 240);
    json!({
        "ctProductId": product.id.clone(),
        "blueprintId": product.blueprint_id.clone(),
        "cardId": clean_text(Some(card_id), 80),
        "cardName": if product.name.is_empty() { clean_meta("card_name") } else { product.name.clone() },
        "setName": clean_text_value(meta.get("set_name").unwrap_or(&Value::Null), 240),
        "collectorNumber": clean_text_value(meta.get("collector_number").unwrap_or(&Value::Null), 80),
        "cardImageUrl": clean_text_value(meta.get("card_image_url").unwrap_or(&Value::Null), 800),
        "condition": product.condition,
        "language": product.language,
        "reverse": product.reverse,
        "firstEdition": product.first_edition,
        "signed": product.signed,
        "altered": product.altered,
        "graded": product.graded,
        "quantity": product.quantity.clamp(0, 999_999),
        "pricePkn": product.price_pkn.filter(|p| *p > 0.0).unwrap_or(0.0),
    })
}

/// `marketPricePkn` — only a real sold median is a price.
pub fn market_price_pkn(row: &Value) -> Option<f64> {
    let market = f64_field(row, &["market_pkn", "marketPkn"])?;
    if market <= 0.0 {
        return None;
    }
    Some((market * 100.0).round() / 100.0)
}

/// `oneDayReadyTotals`.
pub fn one_day_ready_totals(rows: &[Value]) -> Value {
    let mut products = 0i64;
    let mut cards = 0i64;
    let mut priced_cards = 0i64;
    let mut value_pkn = 0.0;
    for row in rows {
        let qty = i64_field(row, &["quantity"]).unwrap_or(0).max(0);
        if qty == 0 {
            continue;
        }
        products += 1;
        cards += qty;
        let price = f64_field(row, &["pricePkn", "price_pkn"])
            .unwrap_or(0.0)
            .max(0.0);
        if price > 0.0 {
            priced_cards += qty;
        }
        value_pkn += qty as f64 * price;
    }
    json!({
        "products": products,
        "cards": cards,
        "pricedCards": priced_cards,
        "valuePkn": (value_pkn * 100.0).round() / 100.0,
    })
}

/// `quantityVisibleAfterSync` — CT quantity minus units an open checkout holds.
pub fn quantity_visible_after_sync(ct_quantity: i64, reserved_quantity: i64) -> i64 {
    (ct_quantity.clamp(0, 999_999) - reserved_quantity.max(0)).max(0)
}

/// `productLinkNeedsRefresh` — avoid rewriting links on safety syncs.
pub fn product_link_needs_refresh(
    link: Option<&Value>,
    listing_id: &str,
    blueprint_id: &str,
    quantity: i64,
    missing_from_ct: bool,
) -> bool {
    let Some(link) = link else { return true };
    let link_listing = clean_text_value(link.get("listing_id").unwrap_or(&Value::Null), 80);
    if link_listing != listing_id {
        return true;
    }
    let link_blueprint = clean_text_value(link.get("blueprint_id").unwrap_or(&Value::Null), 80);
    if link_blueprint != clean_text(Some(blueprint_id), 80) {
        return true;
    }
    let link_qty = i64_field(link, &["last_ct_quantity"]).unwrap_or(0);
    if link_qty != quantity {
        return true;
    }
    let link_missing = link.get("missing_from_ct").map(truthy).unwrap_or(false);
    link_missing != missing_from_ct
}

#[cfg(test)]
mod tests {
    use super::*;

    fn product(id: &str, blueprint: &str, qty: i64, price: f64) -> Value {
        json!({
            "id": id,
            "blueprint_id": blueprint,
            "game_id": 5,
            "quantity": qty,
            "price": price,
            "price_currency": "EUR",
            "properties": {"condition": "Near Mint", "pokemon_language": "en"},
        })
    }

    fn listing(id: &str, card_id: &str, qty: i64, source: &str, status: &str) -> Value {
        json!({
            "id": id, "card_id": card_id, "quantity_available": qty,
            "source_listing_id": source, "status": status,
            "condition": "NM", "language": "EN",
            "reverse": false, "first_edition": false, "signed": false, "altered": false, "graded": false,
        })
    }

    #[test]
    fn condition_and_language_maps() {
        assert_eq!(ct_condition_to_pokoin("Near Mint"), "NM");
        assert_eq!(ct_condition_to_pokoin("Slightly Played"), "SP");
        assert_eq!(ct_condition_to_pokoin("lightly played"), "MP");
        assert_eq!(ct_condition_to_pokoin("Heavily Played"), "PL");
        assert_eq!(ct_condition_to_pokoin("weird"), "NM");
        assert_eq!(ct_language_to_pokoin("jp"), "JP");
        assert_eq!(ct_language_to_pokoin("zh-tw"), "ZHT");
        assert_eq!(ct_language_to_pokoin(""), "EN");
    }

    #[test]
    fn korean_exclusive_promos_blank_language_imports_as_ko() {
        // Yasuo 076b, Jinx, Ahri 303a: no language property on CardTrader.
        for bp in ["403301", "404412", "408704"] {
            assert_eq!(exclusive_print_language_for_blank(bp, ""), Some("KO"));
            assert_eq!(exclusive_print_language_for_blank(bp, "  "), Some("KO"));
            // An explicit CardTrader language wins.
            assert_eq!(exclusive_print_language_for_blank(bp, "en"), None);
        }
        // Any other blueprint keeps the EN default for a blank language.
        assert_eq!(exclusive_print_language_for_blank("403300", ""), None);
        let blank = normalize_product(
            &json!({"id": 458540554, "blueprint_id": 403301, "properties_hash": {"condition": "Near Mint"}}),
        );
        assert_eq!(blank.language, "KO");
        let explicit = normalize_product(
            &json!({"id": 1, "blueprint_id": 403301, "properties_hash": {"riftbound_language": "en"}}),
        );
        assert_eq!(explicit.language, "EN");
        let other = normalize_product(
            &json!({"id": 2, "blueprint_id": 400000, "properties_hash": {"condition": "Near Mint"}}),
        );
        assert_eq!(other.language, "EN");
    }

    #[test]
    fn card_id_math_is_blueprint_times_two() {
        assert_eq!(
            public_card_id_from_blueprint("1234").as_deref(),
            Some("2468")
        );
        assert_eq!(public_card_id_from_blueprint("0"), None);
        assert_eq!(public_card_id_from_blueprint("12a"), None);
        assert_eq!(public_card_id_from_blueprint(""), None);
        // u64::MAX blueprint stays in range for u128 math.
        assert!(public_card_id_from_blueprint(&u64::MAX.to_string()).is_some());
    }

    #[test]
    fn eur_price_variants() {
        assert_eq!(eur_price_from_product(&json!({"price": 3.5})), Some(3.5));
        assert_eq!(
            eur_price_from_product(&json!({"price_cents": {"EUR": 350}})),
            Some(3.5)
        );
        assert_eq!(
            eur_price_from_product(&json!({"price_cents": {"USD": 200}})),
            Some(2.0)
        );
        assert_eq!(
            eur_price_from_product(&json!({"price_cents": 199})),
            Some(1.99)
        );
        assert_eq!(eur_price_from_product(&json!({})), None);
        assert_eq!(
            pkn_from_product(&json!({"price": 1.0})).map(|p| p as i64),
            Some(200)
        );
        assert_eq!(pkn_from_product(&json!({"price": 0.0})), None);
    }

    #[test]
    fn source_id_parsing_round_trips() {
        assert_eq!(ct_source_listing_id("42"), "ct:42");
        assert_eq!(parse_ct_product_id("ct:42"), "42");
        assert_eq!(parse_ct_product_id("CARDTRADER:7"), "7");
        assert_eq!(parse_ct_product_id("scan:1"), "");
        assert_eq!(
            parse_pokoin_listing_id("pokoin:9f8b7c6d-5e4f-4a3b-2c1d-0e9f8a7b6c5d"),
            "9f8b7c6d-5e4f-4a3b-2c1d-0e9f8a7b6c5d"
        );
        assert_eq!(parse_pokoin_listing_id("pokoin:short"), "");
    }

    #[test]
    fn gate_blocks_destructive_on_incomplete_or_failed_exports() {
        assert_eq!(
            destructive_reconcile_gate(true, true, true),
            (true, "complete_ok")
        );
        assert_eq!(
            destructive_reconcile_gate(false, true, true),
            (false, "incomplete_snapshot")
        );
        assert_eq!(
            destructive_reconcile_gate(true, false, true),
            (false, "export_failed")
        );
        assert_eq!(
            destructive_reconcile_gate(true, true, false),
            (false, "invalid_products")
        );
    }

    fn removes(plan: &ReconcilePlan) -> usize {
        plan.actions
            .iter()
            .filter(|a| matches!(a, PlannedAction::Remove { .. }))
            .count()
    }

    fn rows(listings: &[Value]) -> Vec<ListingRow> {
        listings.iter().map(listing_row).collect()
    }

    fn plan_of(products: &[Value], listings: &[Value], complete: bool) -> ReconcilePlan {
        plan_inventory_reconcile(
            &ProductsExport::from_rows(products),
            &rows(listings),
            &HashMap::new(),
            complete,
            true,
        )
    }

    #[test]
    fn a_group_is_spread_but_a_product_being_consolidated_is_left_alone() {
        let a = "00000000-0000-0000-0000-00000000000a";
        let products = [
            json!({"id": 9, "blueprint_id": 100, "game_id": 5, "quantity": 1, "user_data_field": format!("pokoin:{a}"),
                               "properties_hash": {"condition": "Near Mint", "pokemon_language": "en"}}),
        ];
        let listings = [
            json!({"id": a, "card_id": "200", "quantity_available": 1, "status": "active", "source_listing_id": "ct:9", "created_at": "2026-10-20T09:00:00Z"}),
            json!({"id": "b", "card_id": "200", "quantity_available": 1, "status": "active", "source_listing_id": "ct:9", "created_at": "2026-10-20T10:00:00Z"}),
        ];
        let export = ProductsExport::from_rows(&products);
        // One copy sold on CardTrader before its webhook: the newest member gives it.
        let plan = plan_inventory_reconcile(&export, &rows(&listings), &HashMap::new(), true, true);
        assert!(
            matches!(&plan.actions[..], [PlannedAction::UpdateGroupQty { primary_id, changes, .. }] if primary_id == a && changes == &vec![("b".to_string(), 0)]),
            "{:?}",
            plan.actions
        );
        // While `job cardtrader-group-products` folds duplicates into it, the
        // members hold copies CardTrader only gets at the end: hands off.
        let consolidating: HashSet<String> = ["9".to_string()].into();
        let held = plan_inventory_reconcile_with(
            &export,
            &rows(&listings),
            &HashMap::new(),
            Some(&consolidating),
            true,
            true,
        );
        assert!(
            matches!(&held.actions[..], [PlannedAction::Noop { .. }]),
            "{:?}",
            held.actions
        );
        assert_eq!(held.summary["consolidating"], 1);
        // The open groups could not be read: every shared product is held,
        // a product of one listing still takes CardTrader's quantity.
        let unknown = plan_inventory_reconcile_with(
            &export,
            &rows(&listings),
            &HashMap::new(),
            None,
            true,
            true,
        );
        assert!(
            matches!(&unknown.actions[..], [PlannedAction::Noop { .. }]),
            "{:?}",
            unknown.actions
        );
        let alone = [
            json!({"id": a, "card_id": "200", "quantity_available": 2, "status": "active", "source_listing_id": "ct:9"}),
        ];
        let single = plan_inventory_reconcile_with(
            &export,
            &rows(&alone),
            &HashMap::new(),
            None,
            true,
            true,
        );
        assert!(
            matches!(
                &single.actions[..],
                [PlannedAction::UpdateQty { quantity: 1, .. }]
            ),
            "{:?}",
            single.actions
        );
    }

    fn removed_ids(plan: &ReconcilePlan) -> Vec<String> {
        let mut ids: Vec<String> = plan
            .actions
            .iter()
            .filter_map(|a| match a {
                PlannedAction::Remove { listing_id, .. } => Some(listing_id.clone()),
                _ => None,
            })
            .collect();
        ids.sort();
        ids
    }

    #[test]
    fn export_parser_streams_rows_and_keeps_only_read_fields() {
        let rows = vec![
            json!({
                "id": 105513071, "blueprint_id": 16, "game_id": 5, "quantity": 3, "price_cents": 250,
                "price_currency": "EUR", "name_en": "Pikachu", "description": "  mint  ", "graded": false,
                "user_data_field": "pokoin:9f8b7c6d-5e4f-4a3b-2c1d-0e9f8a7b6c5d", "tag": "BOX-1",
                "properties_hash": {"condition": "Slightly Played", "pokemon_language": "jp", "pokemon_reverse": true, "collector_number": "025/102"},
                "expansion": {"id": 1, "code": "bs", "name_en": "Base Set"},
                "uploaded_images": [{"url": "https://example.test/a.jpg", "variants": ["x".repeat(4096)]}],
            }),
            json!({"id": null, "blueprint_id": 17, "quantity": 1}),
            json!({"id": 4.0, "blueprint_id": 18, "quantity": 1}),
            json!(7),
            json!(["not", "a", "product"]),
            json!({"id": "42", "blueprintId": "19", "qty": "2", "price": 1.5, "properties": {"pokemon_number": "7"}, "expansion_name": "Jungle"}),
        ];
        let body = serde_json::to_vec(&rows).unwrap();
        let export = ProductsExport::from_reader(body.as_slice()).unwrap();
        assert_eq!(
            (export.products.len(), export.unparsed_rows, export.rows()),
            (2, 4, 6)
        );

        // Streaming yields exactly what normalize_product gives the full row.
        let full: Vec<NormalizedProduct> = rows
            .iter()
            .map(normalize_product)
            .filter(|p| is_ct_product_id(&p.id))
            .collect();
        assert_eq!(format!("{:?}", export.products), format!("{full:?}"));
        assert_eq!(
            format!("{:?}", ProductsExport::from_rows(&rows).products),
            format!("{full:?}")
        );

        let first = &export.products[0];
        assert_eq!(
            (
                first.id.as_str(),
                first.blueprint_id.as_str(),
                first.quantity
            ),
            ("105513071", "16", 3)
        );
        assert_eq!(
            (first.condition, first.language, first.reverse),
            ("SP", "JP", true)
        );
        assert_eq!(
            (
                first.collector_number.as_str(),
                first.expansion_name.as_str()
            ),
            ("025/102", "Base Set")
        );
        assert_eq!(first.price_pkn, Some(500.0));
        assert!(first.pokemon_properties);
        let second = &export.products[1];
        assert_eq!(
            (
                second.id.as_str(),
                second.quantity,
                second.collector_number.as_str(),
                second.expansion_name.as_str()
            ),
            ("42", 2, "7", "Jungle")
        );

        // The sample keeps read keys only: no images, no tag.
        assert_eq!(export.sample.len(), 6);
        assert!(
            export.sample[0].get("uploaded_images").is_none()
                && export.sample[0].get("tag").is_none()
        );
        assert_eq!(
            export.sample[0]["properties_hash"]["collector_number"],
            "025/102"
        );
        assert_eq!(export.sample[3], Value::Null);
    }

    #[test]
    fn export_parser_never_coerces_a_non_array() {
        for body in [
            "",
            "{}",
            "null",
            "{\"products\": []}",
            "[{\"id\": 1}",
            "[] trailing",
            "[{\"id\": 1},]",
        ] {
            assert!(
                ProductsExport::from_reader(body.as_bytes()).is_err(),
                "{body:?}"
            );
        }
        let empty = ProductsExport::from_reader(" [ ] ".as_bytes()).unwrap();
        assert_eq!(empty.rows(), 0);
    }

    #[test]
    fn settled_sold_out_listings_are_not_removed_again() {
        // 2026-10-10: the seller's 400 sold_out listings were removed again
        // on every run (orders refetched, rows rewritten). Settled = sold out
        // at zero with the link already missing_from_ct.
        let products = vec![product("1", "100", 1, 2.0)];
        let listings = vec![
            listing("present", "200", 1, "ct:1", "active"),
            listing("vanished", "202", 2, "ct:2", "active"), // newly gone: remove
            listing("settled", "204", 0, "ct:3", "sold_out"), // gone, settled last run
            listing("webhook-sold", "206", 0, "ct:4", "sold_out"), // sold out by the webhook, link not yet missing
            listing("restocked", "208", 1, "ct:5", "sold_out"), // link missing but stock is back: not settled
            listing("paused", "210", 0, "ct:6", "paused"), // link missing, not sold out: not settled
        ];
        let link_missing: HashMap<String, bool> =
            [("3", true), ("4", false), ("5", true), ("6", true)]
                .into_iter()
                .map(|(id, missing)| (id.to_string(), missing))
                .collect();
        let plan = plan_inventory_reconcile(
            &ProductsExport::from_rows(&products),
            &rows(&listings),
            &link_missing,
            true,
            true,
        );
        assert!(plan.allow_destructive);
        assert_eq!(
            removed_ids(&plan),
            vec!["paused", "restocked", "vanished", "webhook-sold"]
        );
        assert_eq!(plan.summary["removed"], json!(4));

        // The next run, once those settled: only the sold-out ones settle
        // (delisted ones become inactive and are no longer loaded).
        let next: Vec<Value> = vec![
            listing("present", "200", 1, "ct:1", "active"),
            listing("vanished", "202", 0, "ct:2", "sold_out"),
            listing("settled", "204", 0, "ct:3", "sold_out"),
            listing("webhook-sold", "206", 0, "ct:4", "sold_out"),
        ];
        let settled: HashMap<String, bool> = ["2", "3", "4"]
            .into_iter()
            .map(|id| (id.to_string(), true))
            .collect();
        let plan = plan_inventory_reconcile(
            &ProductsExport::from_rows(&products),
            &rows(&next),
            &settled,
            true,
            true,
        );
        assert_eq!(removes(&plan), 0);
        assert_eq!(plan.summary["removed"], json!(0));
        assert_eq!(plan.gate_reason, "complete_ok");

        // A settled listing whose product is back in the export is updated.
        let back = vec![product("3", "102", 2, 2.0)];
        let plan = plan_inventory_reconcile(
            &ProductsExport::from_rows(&back),
            &rows(&next[2..3]),
            &settled,
            true,
            true,
        );
        assert!(
            matches!(&plan.actions[..], [PlannedAction::UpdateQty { listing_id, quantity: 2, .. }] if listing_id == "settled")
        );
    }

    #[test]
    fn settled_listings_do_not_dilute_the_mass_removal_guard() {
        // 150 live linked listings vanish at once next to 900 settled ones:
        // still most of what is live, so the guard must hold.
        let mut listings: Vec<Value> = (1..=150)
            .map(|i| listing(&format!("live{i}"), "200", 1, &format!("ct:{i}"), "active"))
            .collect();
        listings.extend((1000..1900).map(|i| {
            listing(
                &format!("gone{i}"),
                "200",
                0,
                &format!("ct:{i}"),
                "sold_out",
            )
        }));
        let link_missing: HashMap<String, bool> =
            (1000..1900).map(|i| (i.to_string(), true)).collect();
        let products = vec![product("99999", "100", 1, 2.0)];
        let plan = plan_inventory_reconcile(
            &ProductsExport::from_rows(&products),
            &rows(&listings),
            &link_missing,
            true,
            true,
        );
        assert_eq!(
            (plan.gate_reason, plan.allow_destructive, removes(&plan)),
            ("mass_removal_guard", false, 0)
        );
        assert_eq!(plan.summary["massRemovalBlocked"], json!(150));
    }

    #[test]
    fn sale_orders_are_slim_and_pairs_skip_the_item_list() {
        let order = json!({
            "id": 55, "code": "A1", "state": "paid", "order_as": "seller",
            "buyer": {"id": 1, "email": "b@x.test"}, "order_shipping_address": {"street": "x"},
            "order_items": [
                {"id": 1, "product_id": 7, "quantity": 2, "name": "Pikachu", "created_at": "2026-10-01T00:00:00.000Z",
                 "seller_price": {"cents": 100, "currency": "EUR"}, "properties": {"condition": "Near Mint"}, "mkm_id": "9"},
                {"id": 2, "product_id": 8, "quantity": 1},
            ],
        });
        let slim = slim_sale_order(order);
        assert!(
            slim.get("buyer").is_none()
                && slim.get("order_shipping_address").is_none()
                && slim.get("order_as").is_none()
        );
        assert_eq!(slim["order_items"][0]["seller_price"]["cents"], 100);
        assert!(
            slim["order_items"][0].get("properties").is_none()
                && slim["order_items"][0].get("mkm_id").is_none()
        );
        let sales = sale_items_by_product(&[slim]);
        let (header, item) = &sales["7"][0];
        assert_eq!(
            (header["id"].clone(), header["code"].clone()),
            (json!(55), json!("A1"))
        );
        assert!(header.get("order_items").is_none());
        assert_eq!(item["quantity"], 2);
        assert_eq!(sales["8"].len(), 1);
    }

    #[test]
    fn numeric_cardtrader_ids_keep_every_linked_listing() {
        // The real /products/export sends ids as JSON numbers (2026-10-09
        // incident: as_str() emptied them and 12,918 listings were removed).
        let products: Vec<Value> = (1..=150)
            .map(|i| {
                json!({
                    "id": i, "blueprint_id": 100 + i, "game_id": 5, "quantity": 1,
                    "price": 2.0, "price_currency": "EUR",
                    "properties": {"condition": "Near Mint", "pokemon_language": "en"},
                })
            })
            .collect();
        let first = normalize_product(&products[0]);
        assert_eq!(
            (first.id.as_str(), first.blueprint_id.as_str()),
            ("1", "101")
        );
        let listings: Vec<Value> = (1..=150)
            .map(|i| {
                listing(
                    &format!("l{i}"),
                    &((100 + i) * 2).to_string(),
                    1,
                    &format!("ct:{i}"),
                    "active",
                )
            })
            .collect();
        let plan = plan_of(&products, &listings, true);
        assert_eq!(removes(&plan), 0);
        assert_eq!(plan.gate_reason, "complete_ok");
    }

    #[test]
    fn unparsed_exports_and_mass_removals_never_remove() {
        let listings: Vec<Value> = (1..=150)
            .map(|i| listing(&format!("l{i}"), "200", 1, &format!("ct:{i}"), "active"))
            .collect();
        let garbage = vec![json!({"unexpected": true})];
        let plan = plan_of(&garbage, &listings, true);
        assert_eq!(
            (plan.gate_reason, plan.allow_destructive, removes(&plan)),
            ("unparsed_export", false, 0)
        );

        let few: Vec<Value> = (1..=10)
            .map(|i| product(&i.to_string(), "100", 1, 2.0))
            .collect();
        let plan = plan_of(&few, &listings, true);
        assert_eq!(
            (plan.gate_reason, plan.allow_destructive, removes(&plan)),
            ("mass_removal_guard", false, 0)
        );
        assert_eq!(plan.summary["massRemovalBlocked"], json!(140));
    }

    fn numeric_product(id: Value, blueprint: i64, game: i64) -> Value {
        json!({
            "id": id, "blueprint_id": blueprint, "game_id": game, "quantity": 1,
            "price": 2.0, "price_currency": "EUR",
            "properties": {"condition": "Near Mint", "pokemon_language": "en"},
        })
    }

    #[test]
    fn partially_unread_export_never_removes() {
        // specs/tla/ct-reconcile bugs/empty-ids-partial.cfg: one row's id is
        // unreadable, the other is fine. Before the fix the unreadable row's
        // listing was "absent" and got deactivated.
        let listings = vec![
            listing("l1", "202", 1, "ct:1", "active"),
            listing("l2", "204", 1, "ct:2", "active"),
        ];
        let products = vec![
            numeric_product(json!(null), 101, 5),
            numeric_product(json!(2), 102, 5),
        ];
        let plan = plan_of(&products, &listings, true);
        assert_eq!(
            (plan.gate_reason, plan.allow_destructive, removes(&plan)),
            ("unparsed_export", false, 0)
        );
        assert_eq!(plan.summary["unparsedRows"], json!(1));
    }

    #[test]
    fn non_integer_ids_are_unparsed_not_new_products() {
        // bugs/alien-ids.cfg: an id read in another format ("1.0") is neither
        // the linked product nor a new one to import.
        let listings = vec![
            listing("l1", "202", 1, "ct:1", "active"),
            listing("l2", "204", 1, "ct:2", "active"),
        ];
        let products = vec![
            numeric_product(json!(1.0), 101, 5),
            numeric_product(json!(2), 102, 5),
        ];
        let plan = plan_of(&products, &listings, true);
        assert_eq!((plan.gate_reason, removes(&plan)), ("unparsed_export", 0));
        assert_eq!(plan.summary["imported"], json!(0));
        assert!(
            is_ct_product_id("42")
                && !is_ct_product_id("")
                && !is_ct_product_id("4.0")
                && !is_ct_product_id("-4")
        );
    }

    #[test]
    fn skipped_game_products_are_still_present() {
        // bugs/nogame-not-seen.cfg: a product whose game is not supported is
        // skipped, but it is in the export, so its linked listing stays.
        let listings = vec![
            listing("l1", "202", 1, "ct:1", "active"),
            listing("l2", "204", 1, "ct:2", "active"),
        ];
        let products = vec![
            numeric_product(json!(1), 101, 2),
            numeric_product(json!(2), 102, 5),
        ];
        let plan = plan_of(&products, &listings, true);
        assert_eq!(plan.summary["skippedNonPokemon"], json!(1));
        assert_eq!(removes(&plan), 0);
        assert!(plan.allow_destructive);
    }

    #[test]
    fn planned_imports_do_not_dilute_the_mass_removal_guard() {
        // bugs/guard-dilution.cfg: every id misread as a different (valid)
        // number. 150 linked listings vanish and 150 "new" products would be
        // imported; dividing by linked+imports (300) let all 150 go.
        let listings: Vec<Value> = (1..=150)
            .map(|i| {
                listing(
                    &format!("l{i}"),
                    &((100 + i) * 2).to_string(),
                    1,
                    &format!("ct:{i}"),
                    "active",
                )
            })
            .collect();
        let products: Vec<Value> = (1..=150)
            .map(|i| numeric_product(json!(10_000 + i), 100 + i, 5))
            .collect();
        let plan = plan_of(&products, &listings, true);
        assert_eq!(
            (plan.gate_reason, plan.allow_destructive, removes(&plan)),
            ("mass_removal_guard", false, 0)
        );
        assert_eq!(plan.summary["massRemovalBlocked"], json!(150));
    }

    #[test]
    fn plan_imports_updates_links_and_removes() {
        let products = vec![
            product("1", "100", 3, 2.0), // import: no listing matches
            product("2", "101", 5, 2.0), // already linked, qty changed 2 → 5
            product("3", "102", 7, 2.0), // facet-matches an unlinked pokoin listing
            product("4", "103", 1, 2.0), // matches nothing and blueprint unmapped? no — import
        ];
        let listings = vec![
            listing("l2", "202", 2, "ct:2", "active"),
            listing("l4", "208", 2, "ct:9", "active"), // linked but absent from export → removed
            listing("l3", "204", 7, "", "active"),     // unlinked, facet == card 204 NM EN
        ];
        let plan = plan_of(&products, &listings, true);
        assert!(plan.allow_destructive);
        assert_eq!(plan.summary["imported"], 2);
        assert_eq!(plan.summary["alreadyLinked"], 1);
        assert_eq!(plan.summary["updated"], 1);
        assert_eq!(plan.summary["matchedExisting"], 1);
        assert_eq!(plan.summary["removed"], 1);
        assert!(plan
            .actions
            .iter()
            .any(|a| matches!(a, PlannedAction::Remove { product_id, .. } if product_id == "9")));
        assert!(
            !plan.pokoin_only_ids.contains(&"l3".to_string()),
            "facet-matched listing leaves pokoin-only set"
        );
    }

    #[test]
    fn plan_never_removes_without_complete_export() {
        let products = vec![product("1", "100", 3, 2.0)];
        let listings = vec![listing("l4", "208", 2, "ct:9", "active")];
        let plan = plan_of(&products, &listings, false);
        assert!(!plan.allow_destructive);
        assert_eq!(plan.gate_reason, "incomplete_snapshot");
        assert!(!plan
            .actions
            .iter()
            .any(|a| matches!(a, PlannedAction::Remove { .. })));
    }

    #[test]
    fn ambiguous_facet_match_stays_unresolved() {
        let products = vec![product("1", "100", 1, 2.0)];
        let listings = vec![
            listing("la", "200", 1, "", "active"),
            listing("lb", "200", 1, "", "active"),
        ];
        let plan = plan_of(&products, &listings, true);
        assert_eq!(plan.summary["unresolved"], 1);
        let unresolved = plan.summary["unresolvedItems"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["ctProductId"] == "1")
            .unwrap()
            .clone();
        assert_eq!(unresolved["reason"], "ambiguous_facet_match");
    }

    #[test]
    fn non_supported_game_is_skipped() {
        let products = vec![product("1", "100", 1, 2.0)];
        let mut products = products;
        products[0]["game_id"] = json!(2); // unsupported game id
        let plan = plan_of(&products, &[], true);
        assert_eq!(plan.summary["skippedNonPokemon"], 1);
        assert_eq!(plan.summary["supportedInventory"], 0);
    }

    #[test]
    fn vanished_classification_needs_sale_evidence() {
        let mut sales: HashMap<String, Vec<(Value, Value)>> = HashMap::new();
        sales.insert(
            "7".into(),
            vec![(
                json!({"id": 55, "state": "paid"}),
                json!({"product_id": "7", "quantity": 1, "created_at": "2026-10-01T00:00:00.000Z"}),
            )],
        );
        // Sold: linked before the sale.
        assert!(matches!(
            classify_vanished_product(
                "7",
                Some(crate::time_util::ms_from_iso("2026-09-01T00:00:00.000Z").unwrap()),
                Some(&sales)
            ),
            VanishedVerdict::Sold { .. }
        ));
        // Delisted: sale happened before the listing existed.
        assert_eq!(
            classify_vanished_product(
                "7",
                Some(crate::time_util::ms_from_iso("2026-10-05T00:00:00.000Z").unwrap()),
                Some(&sales)
            ),
            VanishedVerdict::Delisted
        );
        // Unknown: no order data (API failure) — take it down, claim nothing.
        assert_eq!(
            classify_vanished_product("7", None, None),
            VanishedVerdict::Unknown
        );
        // No sale at all.
        assert_eq!(
            classify_vanished_product("8", None, Some(&HashMap::new())),
            VanishedVerdict::Delisted
        );
    }

    #[test]
    fn order_state_filtering() {
        assert!(order_is_sale(&json!({"state": "paid"})));
        assert!(!order_is_sale(&json!({"state": "pending"})));
        assert!(!order_is_sale(&json!({"state": "canceled"})));
        assert!(!order_is_sale(
            &json!({"state": "request_for_cancel_accepted"})
        ));
        let orders = vec![json!({
            "state": "paid",
            "order_items": [{"product_id": "1", "quantity": 2}, {"product_id": "", "quantity": 1}]
        })];
        let sales = sale_items_by_product(&orders);
        assert_eq!(sales.len(), 1);
        assert_eq!(sales["1"].len(), 1);
    }

    #[test]
    fn one_day_ready_totals_skip_empty_stacks() {
        let rows = vec![
            json!({"quantity": 3, "pricePkn": 10.0}),
            json!({"quantity": 0, "pricePkn": 99.0}),
            json!({"quantity": 2, "pricePkn": 0.0}),
        ];
        let totals = one_day_ready_totals(&rows);
        assert_eq!(totals["products"], 2);
        assert_eq!(totals["cards"], 5);
        assert_eq!(totals["pricedCards"], 3);
        assert_eq!(totals["valuePkn"], 30.0);
    }

    #[test]
    fn quantity_visible_subtracts_holds() {
        assert_eq!(quantity_visible_after_sync(5, 2), 3);
        assert_eq!(quantity_visible_after_sync(1, 5), 0);
        assert_eq!(quantity_visible_after_sync(-3, 0), 0);
    }

    #[test]
    fn link_refresh_avoids_rewrite_noise() {
        let link = json!({"listing_id": "l1", "blueprint_id": "9", "last_ct_quantity": 4, "missing_from_ct": false});
        assert!(!product_link_needs_refresh(
            Some(&link),
            "l1",
            "9",
            4,
            false
        ));
        assert!(product_link_needs_refresh(Some(&link), "l1", "9", 5, false));
        assert!(product_link_needs_refresh(Some(&link), "l2", "9", 4, false));
        assert!(product_link_needs_refresh(None, "l1", "9", 4, false));
    }

    #[test]
    fn marketplace_game_mapping() {
        assert_eq!(marketplace_game_by_cardtrader_id(5), "pokemon");
        assert_eq!(marketplace_game_by_cardtrader_id(1), "magic");
        assert_eq!(marketplace_game_by_cardtrader_id(15), "one_piece");
        assert_eq!(marketplace_game_by_cardtrader_id(99), "");
    }

    /// specs/logika/ReconcilePlan.sc: a product whose user_data_field names a
    /// listing already linked to another CardTrader product must not re-link
    /// it. Origin planned Link(222 -> L) and Remove(111 -> L) in one run, so
    /// L was linked to a product that is for sale and then zeroed/delisted.
    #[test]
    fn user_data_field_never_relinks_a_listing_linked_elsewhere() {
        let l = "9f8b7c6d-5e4f-4a3b-2c1d-0e9f8a7b6c5d";
        let mut dup = product("222", "16", 2, 3.0);
        dup["user_data_field"] = json!(format!("pokoin:{l}"));
        let listings = [listing(l, "32", 2, "ct:111", "active")];
        let plan = plan_of(&[dup.clone()], &listings, true);
        let linked: Vec<&String> = plan
            .actions
            .iter()
            .filter_map(|a| match a {
                PlannedAction::Link { listing_id, .. } => Some(listing_id),
                _ => None,
            })
            .collect();
        assert!(
            !(linked.contains(&&l.to_string()) && removed_ids(&plan).contains(&l.to_string())),
            "one plan links and removes {l}"
        );
        assert!(linked.is_empty(), "{l} stays linked to ct:111: {linked:?}");
        assert!(plan.actions.iter().any(|a| matches!(a, PlannedAction::Unresolved { product_id, reason: "listing_linked_elsewhere" } if product_id == "222")));
        // The vanished product still settles its own listing.
        assert_eq!(removed_ids(&plan), vec![l.to_string()]);

        // Both products present: no flip of the link between them.
        let plan = plan_of(&[product("111", "16", 2, 3.0), dup], &listings, true);
        assert!(!plan
            .actions
            .iter()
            .any(|a| matches!(a, PlannedAction::Link { .. })));
        assert_eq!(removes(&plan), 0);
    }

    /// Two products naming the same pokoin-only listing link it once.
    #[test]
    fn a_listing_is_linked_at_most_once_per_plan() {
        let l = "9f8b7c6d-5e4f-4a3b-2c1d-0e9f8a7b6c5d";
        let mut a = product("301", "16", 1, 3.0);
        a["user_data_field"] = json!(format!("pokoin:{l}"));
        let mut b = product("302", "16", 1, 3.0);
        b["user_data_field"] = json!(format!("pokoin:{l}"));
        let plan = plan_of(&[a, b], &[listing(l, "32", 1, "", "active")], true);
        let links = plan
            .actions
            .iter()
            .filter(|x| matches!(x, PlannedAction::Link { .. }))
            .count();
        assert_eq!(links, 1);
    }
}
