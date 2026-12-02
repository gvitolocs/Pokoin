//! Every table the archive reads, and what happens to each of its columns.
//!
//! This is the only place that decides it. A column listed here is exported,
//! keyed or dropped as written; a column that exists on the database but not
//! here falls back to the name rules below, and a column no rule explains is an
//! error — a new column has to be classified before it can be archived.

/// What `collect` writes for one column.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Policy {
    /// As the database text.
    Keep,
    /// As `u_<16 hex>` of the keyed value; the raw value is never written.
    Replace,
    /// Not selected at all.
    Drop,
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
pub const DROP_IF_CONTAINS: [&str; 6] =
    ["email", "name", "phone", "token", "photo", "address"];

/// A column whose name says it identifies an account or a visitor is keyed.
pub const REPLACE_IF_CONTAINS: [&str; 2] = ["_uid", "uid_"];
pub const REPLACE_IF_EQUALS: [&str; 5] =
    ["holder_key", "visitor", "session_id", "listing_id", "debug_id"];

/// Free-form JSON holds anything a browser or a seller typed, so only the one
/// column the journey actually needs survives; the rest are dropped.
pub const DROP_JSON: [&str; 6] = ["items", "saved", "cart_items", "defaults", "payload", "metadata"];

const fn keep(column: &'static str) -> (&'static str, Policy) {
    (column, Policy::Keep)
}

const fn replace(column: &'static str) -> (&'static str, Policy) {
    (column, Policy::Replace)
}

const fn drop(column: &'static str) -> (&'static str, Policy) {
    (column, Policy::Drop)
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
            keep("metadata"),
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
            keep("article_path"),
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
            keep("route_path"),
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
    if DROP_IF_CONTAINS.iter().any(|needle| column.contains(needle)) {
        return Some(Policy::Drop);
    }
    if DROP_JSON.contains(&column) {
        return Some(Policy::Drop);
    }
    if REPLACE_IF_CONTAINS.iter().any(|needle| column.contains(needle))
        || REPLACE_IF_EQUALS.contains(&column)
    {
        return Some(Policy::Replace);
    }
    None
}
