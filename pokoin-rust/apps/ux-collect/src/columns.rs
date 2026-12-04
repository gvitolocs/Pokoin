//! Every table the archive reads, and what happens to each of its columns.
//!
//! This is the only place that decides it. A column listed here is exported,
//! keyed or dropped as written; a column that exists on the database but not
//! here falls back to the name rules below, and a column no rule explains is an
//! error — a new column has to be classified before it can be archived.

/// What `collect` writes for one column.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Policy {
    /// The database text, after the value rules of `redact::text`.
    Keep,
    /// As `u_<16 hex>` of the keyed value; the raw value is never written.
    Replace,
    /// Not selected at all.
    Drop,
    /// A request or article path: through `redact::path`, so a url that names a
    /// person is written as the route table says.
    Path,
    /// Free-form JSON: `redact::json` keeps the keys of `JsonSpec::fields` and
    /// rewrites every one of them by its shape. A column with no spec here is refused.
    Json(JsonSpec),
}

/// Which json object a column holds, so its keys can be classified.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JsonSpec {
    /// The `metadata` of `marketplace_card_events`, whose keys the cart journey writes.
    CardEvent,
}

/// One surviving key of a json column, and the shape that decides whether a value
/// of it is written at all. The classes are the ones `redact` knows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct JsonField {
    pub name: &'static str,
    pub shape: JsonShape,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JsonShape {
    /// A lowercase catalogue word: `set`, `type`, `rarity`, `itemKind`.
    Word,
    /// A numeric card, set or dex id: `number`, `resultRank`, `resultCount`.
    Num,
    /// A card or set slug.
    Slug,
    /// Catalogue text as printed: capitals, spaces and punctuation, at most 160 characters,
    /// under the value rules: `name`, `rarity`.
    Text,
    /// A collector number, written as the number it is or as printed (`025/165`): `number`.
    NumText,
    /// A request path, so the path rules of `redact`: `path`.
    Path,
    /// Free text a visitor typed, clipped: `query`.
    Search,
    /// A card image url, kept only when it is a plain pokoin cdn path: `imageUrl`.
    Image,
    /// An account or session reference: `sessionId`, `visitorId`.
    Account,
}

pub const CARD_EVENT_JSON: &[JsonField] = &[
    JsonField {
        name: "set",
        shape: JsonShape::Word,
    },
    JsonField {
        name: "name",
        shape: JsonShape::Text,
    },
    JsonField {
        name: "type",
        shape: JsonShape::Word,
    },
    JsonField {
        name: "number",
        shape: JsonShape::NumText,
    },
    JsonField {
        name: "rarity",
        shape: JsonShape::Text,
    },
    JsonField {
        name: "source",
        shape: JsonShape::Word,
    },
    JsonField {
        name: "productType",
        shape: JsonShape::Word,
    },
    JsonField {
        name: "itemKind",
        shape: JsonShape::Word,
    },
    JsonField {
        name: "imageUrl",
        shape: JsonShape::Image,
    },
    JsonField {
        name: "resultRank",
        shape: JsonShape::Num,
    },
    JsonField {
        name: "resultCount",
        shape: JsonShape::Num,
    },
    JsonField {
        name: "sessionId",
        shape: JsonShape::Account,
    },
    JsonField {
        name: "visitorId",
        shape: JsonShape::Account,
    },
    JsonField {
        name: "path",
        shape: JsonShape::Path,
    },
    JsonField {
        name: "query",
        shape: JsonShape::Search,
    },
];

impl JsonSpec {
    /// The keys of this object that survive, and what each one goes through.
    pub fn fields(self) -> &'static [JsonField] {
        match self {
            JsonSpec::CardEvent => CARD_EVENT_JSON,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Table {
    pub name: &'static str,
    /// Day filter column, or `None` for a whole-table copy.
    pub time_column: Option<&'static str>,
    pub columns: &'static [(&'static str, Policy)],
}

/// A column whose name says it holds a person, an account or a secret is never
/// exported, whatever the list says about its neighbours.
pub const DROP_IF_CONTAINS: [&str; 6] = ["email", "name", "phone", "token", "photo", "address"];

/// A column whose name says it identifies an account or a visitor is keyed.
pub const REPLACE_IF_CONTAINS: [&str; 2] = ["_uid", "uid_"];
pub const REPLACE_IF_EQUALS: [&str; 5] = [
    "holder_key",
    "visitor",
    "session_id",
    "listing_id",
    "debug_id",
];

/// Free-form JSON holds anything a browser or a seller typed, so only the one
/// column the journey actually needs survives; the rest are dropped.
pub const DROP_JSON: [&str; 6] = [
    "items",
    "saved",
    "cart_items",
    "defaults",
    "payload",
    "metadata",
];

const fn keep(column: &'static str) -> (&'static str, Policy) {
    (column, Policy::Keep)
}

const fn replace(column: &'static str) -> (&'static str, Policy) {
    (column, Policy::Replace)
}

const fn drop(column: &'static str) -> (&'static str, Policy) {
    (column, Policy::Drop)
}

const fn path(column: &'static str) -> (&'static str, Policy) {
    (column, Policy::Path)
}

const fn json(column: &'static str, spec: JsonSpec) -> (&'static str, Policy) {
    (column, Policy::Json(spec))
}

pub const TABLES: &[Table] = &[
    Table {
        name: "marketplace_card_events",
        time_column: Some("occurred_at"),
        columns: &[
            keep("id"),
            keep("card_id"),
            replace("user_uid"),
            keep("event_type"),
            keep("weight"),
            json("metadata", JsonSpec::CardEvent),
            keep("occurred_at"),
            keep("ct_id"),
        ],
    },
    Table {
        name: "marketplace_user_listing_events",
        time_column: Some("occurred_at"),
        columns: &[
            keep("id"),
            replace("listing_id"),
            keep("card_id"),
            replace("seller_uid"),
            keep("event_type"),
            keep("quantity_before"),
            keep("quantity_after"),
            keep("status_before"),
            keep("status_after"),
            keep("price_pkn"),
            keep("occurred_at"),
        ],
    },
    Table {
        name: "scan_sessions",
        time_column: Some("created_at"),
        columns: &[
            replace("id"),
            replace("seller_uid"),
            replace("batch_id"),
            keep("status"),
            keep("end_reason"),
            keep("paused"),
            drop("phone_token_hash"),
            drop("phone_label"),
            drop("phone_connected_at"),
            drop("phone_last_seen_at"),
            drop("phone_scans"),
            keep("last_scan_at"),
            keep("last_activity_at"),
            keep("version"),
            keep("created_at"),
            keep("ended_at"),
        ],
    },
    Table {
        name: "news_events",
        time_column: Some("created_at"),
        columns: &[
            keep("id"),
            keep("created_at"),
            keep("event_type"),
            keep("article_id"),
            path("article_path"),
            replace("pv"),
            replace("visitor"),
            keep("source"),
            keep("position"),
            keep("depth"),
            keep("seconds"),
        ],
    },
    // The persisted browser log (the route the API does keep in a table); the
    // request log and `/api/client-error` are journald only, so there is
    // nothing of theirs to archive.
    Table {
        name: "flutter_debug_logs",
        time_column: Some("received_at"),
        columns: &[
            keep("id"),
            keep("received_at"),
            keep("client_timestamp"),
            replace("session_id"),
            replace("debug_user_uid"),
            replace("client_user_id"),
            path("route_path"),
            drop("browser_url"),
            drop("event_name"),
            keep("category"),
            drop("payload"),
        ],
    },
    Table {
        name: "marketplace_user_recents",
        time_column: None,
        columns: &[
            replace("user_uid"),
            keep("game"),
            keep("card_ids"),
            keep("updated_at"),
        ],
    },
    Table {
        name: "marketplace_user_carts",
        time_column: None,
        columns: &[
            replace("user_uid"),
            drop("items"),
            drop("saved"),
            keep("gift"),
            keep("card_ids"),
            keep("rev"),
            keep("updated_at"),
        ],
    },
    Table {
        name: "marketplace_buy_orders",
        time_column: None,
        columns: &[
            replace("id"),
            replace("buyer_uid"),
            drop("buyer_name"),
            keep("marketplace_game"),
            keep("card_id"),
            keep("condition"),
            keep("language"),
            keep("reverse"),
            keep("first_edition"),
            keep("price_pkn"),
            keep("quantity"),
            keep("expires_at"),
            keep("status"),
            drop("card_name"),
            keep("card_image_url"),
            drop("set_name"),
            keep("collector_number"),
            keep("created_at"),
            keep("updated_at"),
        ],
    },
    Table {
        name: "poko_user_personal_snapshot",
        time_column: None,
        columns: &[
            replace("firebase_uid"),
            keep("watchlist_card_ids"),
            drop("cart_items"),
            keep("desk_card_id"),
            drop("desk_card_name"),
            drop("desk_set_name"),
            keep("updated_at"),
        ],
    },
];

pub fn table(name: &str) -> Option<&'static Table> {
    TABLES.iter().find(|spec| spec.name == name)
}

/// The policy of one live column. `None` means nobody has decided yet, which is
/// a refusal to export rather than a default.
pub fn policy(spec: &Table, column: &str) -> Option<Policy> {
    if let Some((_, found)) = spec.columns.iter().find(|(name, _)| *name == column) {
        return Some(*found);
    }
    if DROP_IF_CONTAINS
        .iter()
        .any(|needle| column.contains(needle))
    {
        return Some(Policy::Drop);
    }
    if DROP_JSON.contains(&column) {
        return Some(Policy::Drop);
    }
    if REPLACE_IF_CONTAINS
        .iter()
        .any(|needle| column.contains(needle))
        || REPLACE_IF_EQUALS.contains(&column)
    {
        return Some(Policy::Replace);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    const NAMED_TABLES: [&str; 9] = [
        "marketplace_card_events",
        "marketplace_user_listing_events",
        "scan_sessions",
        "news_events",
        "flutter_debug_logs",
        "marketplace_user_recents",
        "marketplace_user_carts",
        "marketplace_buy_orders",
        "poko_user_personal_snapshot",
    ];

    #[test]
    fn every_archived_table_is_listed_once_with_the_day_it_filters_on() {
        for name in NAMED_TABLES {
            let spec = table(name).unwrap_or_else(|| panic!("{name} is not in TABLES"));
            assert_eq!(
                TABLES.iter().filter(|spec| spec.name == name).count(),
                1,
                "{name}"
            );
            assert!(!spec.columns.is_empty(), "{name} classifies nothing");
        }
        // The four day tables carry a time column; the four copies do not.
        for name in [
            "marketplace_card_events",
            "marketplace_user_listing_events",
            "scan_sessions",
            "news_events",
            "flutter_debug_logs",
        ] {
            assert!(
                table(name).expect("table").time_column.is_some(),
                "{name} needs a day filter"
            );
        }
        for name in [
            "marketplace_user_recents",
            "marketplace_user_carts",
            "marketplace_buy_orders",
            "poko_user_personal_snapshot",
        ] {
            assert_eq!(
                table(name).expect("table").time_column,
                None,
                "{name} is a full copy"
            );
        }
        assert!(table("nope").is_none());
    }

    #[test]
    fn a_time_column_is_classified_like_any_other() {
        for spec in TABLES {
            if let Some(column) = spec.time_column {
                assert_eq!(
                    policy(spec, column),
                    Some(Policy::Keep),
                    "{}.{column} is the day filter and must be exported",
                    spec.name
                );
            }
        }
    }

    #[test]
    fn every_account_column_of_every_table_is_keyed_or_dropped() {
        for spec in TABLES {
            for (column, declared) in spec.columns {
                let lower = column.to_lowercase();
                let speaks_of_a_person = ["email", "phone", "token", "photo", "address"]
                    .iter()
                    .any(|needle| lower.contains(needle));
                if speaks_of_a_person {
                    assert_eq!(
                        *declared,
                        Policy::Drop,
                        "{}.{column} names a person",
                        spec.name
                    );
                }
            }
        }
    }

    #[test]
    fn a_name_rule_decides_a_column_nobody_mentioned() {
        let spec = table("news_events").expect("table");
        for column in [
            "visitor_email",
            "phone_label",
            "access_token",
            "photo_url",
            "home_address",
            "display_name",
        ] {
            assert_eq!(policy(spec, column), Some(Policy::Drop), "{column}");
        }
        for column in [
            "holder_key",
            "visitor",
            "session_id",
            "listing_id",
            "debug_id",
            "buyer_uid",
            "uid_seller",
        ] {
            assert_eq!(policy(spec, column), Some(Policy::Replace), "{column}");
        }
    }

    #[test]
    fn a_column_nobody_classified_has_no_policy_rather_than_a_default() {
        let spec = table("news_events").expect("table");
        for column in ["secret", "ip", "customer", "referrer", "cookie", "raw_ua"] {
            assert_eq!(policy(spec, column), None, "{column} silently decided");
        }
    }

    #[test]
    fn free_json_survives_only_as_an_allowlist_of_keyed_shapes() {
        let events = table("marketplace_card_events").expect("table");
        assert_eq!(
            policy(events, "metadata"),
            Some(Policy::Json(JsonSpec::CardEvent))
        );
        for spec in TABLES {
            for (column, declared) in spec.columns {
                if DROP_JSON.contains(column) && *declared != Policy::Json(JsonSpec::CardEvent) {
                    assert_eq!(
                        *declared,
                        Policy::Drop,
                        "{}.{column} is free text from a browser",
                        spec.name
                    );
                }
            }
        }
        // Every other table's `metadata` is dropped, so nothing unclassified is read.
        for name in ["news_events", "flutter_debug_logs", "scan_sessions"] {
            assert_eq!(
                policy(table(name).expect("table"), "metadata"),
                Some(Policy::Drop)
            );
        }
    }

    #[test]
    fn every_json_key_has_one_shape_and_the_person_keys_among_them_are_keyed() {
        let fields = JsonSpec::CardEvent.fields();
        assert_eq!(fields.len(), 15);
        for field in fields {
            let lower = field.name.to_lowercase();
            match field.shape {
                // The two references the reviewer asked to keep are account or session
                // references, so they leave as `u_…` and never as the browser wrote them.
                JsonShape::Account => assert!(
                    lower.contains("session") || lower.contains("visitor"),
                    "{} names neither",
                    field.name
                ),
                JsonShape::Search => assert_eq!(field.name, "query"),
                JsonShape::Path => assert_eq!(field.name, "path"),
                JsonShape::Image => assert!(lower.ends_with("url"), "{} is not a url", field.name),
                _ => {}
            }
            // A secret or a contact address never appears in the surviving keys.
            for needle in ["email", "phone", "token", "secret", "ctid", "trainer"] {
                assert!(
                    !lower.contains(needle),
                    "{} would keep a {needle}",
                    field.name
                );
            }
        }
        let names = fields
            .iter()
            .map(|field| field.name)
            .collect::<std::collections::HashSet<_>>();
        assert_eq!(names.len(), fields.len(), "a key is listed twice");
    }

    #[test]
    fn a_path_column_is_read_as_a_url_and_never_as_plain_text() {
        assert_eq!(
            policy(table("news_events").expect("table"), "article_path"),
            Some(Policy::Path)
        );
        assert_eq!(
            policy(table("flutter_debug_logs").expect("table"), "route_path"),
            Some(Policy::Path)
        );
        for spec in TABLES {
            for (column, declared) in spec.columns {
                if column.ends_with("_path") {
                    assert_eq!(
                        *declared,
                        Policy::Path,
                        "{}.{column} is a url and would keep one raw",
                        spec.name
                    );
                }
            }
        }
    }

    #[test]
    fn the_explicit_list_wins_over_the_name_rules() {
        let spec = table("flutter_debug_logs").expect("table");
        // `route_path` would be dropped by no rule and kept by no rule: it is written here.
        assert_eq!(policy(spec, "route_path"), Some(Policy::Path));
        assert_eq!(policy(spec, "client_user_id"), Some(Policy::Replace));
        assert_eq!(policy(spec, "payload"), Some(Policy::Drop));
    }
}
