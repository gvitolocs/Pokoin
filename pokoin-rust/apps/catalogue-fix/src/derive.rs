//! The nine columns the nightly projection writes for a source row, as the
//! projection's own SQL.
//!
//! `search_text` is the only one of the nine that depends on a list of rarity keys,
//! and two lists were in use; which one a row was projected with is decided by
//! comparing the stored row with both, and the list that matches is the one used for
//! the new text.

use sqlx::postgres::PgRow;
use sqlx::Row;

/// The rarity keys the satellite games were projected with: the default of
/// `refresh_multigame_marketplace_projections(raw_schema, card_category_ids,
/// rarity_keys)`.
pub const SATELLITE_RARITY_KEYS: [&str; 2] = ["onepiece_rarity", "riftbound_rarity"];

/// The rarity keys every other game was projected with
/// (`scripts/refresh-all-cardtrader-catalogues.cjs:56`): the game's own key, then
/// the two the Pokémon projection also reads.
pub fn game_rarity_keys(schema: &str) -> Vec<String> {
    let game = match schema.strip_prefix(crate::db::MARKETPLACE_PREFIX) {
        Some(rest) => rest,
        None => schema,
    };
    vec![
        format!("{game}_rarity"),
        "rarity".to_string(),
        "pokemon_rarity".to_string(),
    ]
}

/// The nine columns over `src`, the rarity keys bound at `keys`. This is the text of
/// `refresh_multigame_marketplace_projections` and of nothing else: `keys` stays a
/// bind parameter, and the schema name is the only identifier put into SQL text.
pub fn nine(src: &str, keys: &str) -> String {
    format!(
        r#"{src}.name as name,
       {src}.name as source_name,
       {src}.name as display_name,
       {src}.name as canonical_name,
       coalesce(nullif(trim({src}.expansion ->> 'name'), ''), 'Unknown') as set_name,
       left(public.marketplace_search_compact({src}.name), 3) as name_prefix,
       left(
         public.marketplace_search_compact(coalesce({src}.expansion ->> 'name', '')),
         3
       ) as set_prefix,
       public.marketplace_search_compact(
         coalesce({src}.expansion ->> 'name', '')
       ) as expansion_name,
       lower(concat_ws(
         ' ',
         {src}.name,
         {src}.version,
         {src}.expansion ->> 'name',
         {src}.blueprint -> 'fixed_properties' ->> 'collector_number',
         (
           select string_agg({src}.blueprint -> 'fixed_properties' ->> key, ' ')
           from unnest({keys}::text[]) as key
         )
       )) as search_text"#
    )
}

/// The nine values of one row: read back from the candidate table, or computed from
/// the source row by [`nine`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Nine {
    pub name: String,
    pub source_name: String,
    pub display_name: String,
    pub canonical_name: String,
    pub set_name: String,
    pub name_prefix: String,
    pub set_prefix: String,
    pub expansion_name: String,
    pub search_text: String,
}

impl Nine {
    /// One row of a query whose columns are the nine, however they were produced.
    pub fn read(row: &PgRow) -> Result<Self, String> {
        Ok(Self {
            name: text(row, "name")?,
            source_name: text(row, "source_name")?,
            display_name: text(row, "display_name")?,
            canonical_name: text(row, "canonical_name")?,
            set_name: text(row, "set_name")?,
            name_prefix: text(row, "name_prefix")?,
            set_prefix: text(row, "set_prefix")?,
            expansion_name: text(row, "expansion_name")?,
            search_text: text(row, "search_text")?,
        })
    }
}

fn text(row: &PgRow, column: &str) -> Result<String, String> {
    let value = row.try_get::<Option<String>, _>(column);
    match value {
        Ok(Some(text)) => Ok(text),
        Ok(None) => Ok(String::new()),
        Err(error) => Err(format!("cannot read {column}: {error}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_two_rarity_lists_are_the_ones_in_use() {
        assert_eq!(
            SATELLITE_RARITY_KEYS,
            ["onepiece_rarity", "riftbound_rarity"]
        );
        let one_piece = game_rarity_keys("marketplace_one_piece");
        assert_eq!(
            one_piece,
            vec!["one_piece_rarity", "rarity", "pokemon_rarity"]
        );
        let magic = game_rarity_keys("marketplace_magic");
        assert_eq!(magic, vec!["magic_rarity", "rarity", "pokemon_rarity"]);
        let bare = game_rarity_keys("magic");
        assert_eq!(bare, vec!["magic_rarity", "rarity", "pokemon_rarity"]);
    }

    #[test]
    fn the_nine_columns_are_the_projection_s_own() {
        let sql = nine("b", "$2");
        for column in [
            "as name,",
            "as source_name,",
            "as display_name,",
            "as canonical_name,",
            "as set_name,",
            "as name_prefix,",
            "as set_prefix,",
            "as expansion_name,",
            "as search_text",
        ] {
            assert!(sql.contains(column), "{column} is missing from {sql}");
        }
        // The keys stay a bind parameter: no rarity key is interpolated here, and
        // the list that matches a row is chosen by comparing, never by guessing.
        assert!(sql.contains("unnest($2::text[])"), "{sql}");
        assert!(!sql.contains("pokemon_rarity"), "{sql}");
        assert!(sql.contains("b.expansion ->> 'name'"), "{sql}");
        assert!(sql.contains("b.version"), "{sql}");
        assert!(sql.contains("b.blueprint -> 'fixed_properties'"), "{sql}");
        let prefix = "left(public.marketplace_search_compact(b.name), 3)";
        assert!(sql.contains(prefix), "{sql}");
        let set_name = "coalesce(nullif(trim(b.expansion ->> 'name'), ''), 'Unknown')";
        assert!(sql.contains(set_name), "{sql}");
    }
}
