//! The statements this crate sends, and nothing else. The schema name is the only
//! identifier put into SQL text, and [`crate::db::Db::open`] has already matched it;
//! every value is a bind parameter, and the nine columns come from
//! [`crate::derive::nine`] rather than being written out again here.
//!
//! A statement that locks ends with `for update`, which only a run that is going to
//! write asks for: a dry run's transaction is read only, and a lock there would fail
//! the whole run instead of refusing one card.

use crate::derive;

/// `for update`, appended to the two rows the run locks before it writes them.
const LOCK: &str = " for update";

/// The source row as it is now: its name, its set id and the name of the set it is in.
pub fn source_read(source: &str, lock: bool) -> String {
    let held = match lock {
        true => LOCK,
        false => "",
    };
    format!(
        r#"select b.name, b.expansion_id, b.expansion ->> 'name' as old_set
  from {source} b
 where b.id = $1{held}"#
    )
}

/// The nine columns the candidate row holds.
pub fn candidate_read(candidates: &str, lock: bool) -> String {
    let held = match lock {
        true => LOCK,
        false => "",
    };
    format!(
        r#"select c.name, c.source_name, c.display_name, c.canonical_name, c.set_name,
       c.name_prefix, c.set_prefix, c.expansion_name, c.search_text
  from {candidates} c
 where c.ct_id = $1{held}"#
    )
}

/// The slug the address row holds now, which is what the group counts are keyed by.
pub fn address_read(card_urls: &str) -> String {
    format!(
        r#"select u.canonical_slug
  from {card_urls} u
 where u.ct_id = $1"#
    )
}

/// The nine columns over the source row as it is now, with the rarity keys bound at
/// `$1` and the card at `$2`.
pub fn derived_sql(source: &str) -> String {
    let nine = derive::nine("b", "$1");
    format!(
        r#"select {nine}
  from {source} b
 where b.id = $2"#
    )
}

/// A source row of this database that is in the set the card takes, the newest first.
/// The name the list gave has to be the one it carries, when the list gave one.
pub fn donor_read(source: &str) -> String {
    format!(
        r#"select d.id, d.expansion ->> 'name' as name
  from {source} d
 where d.id <> $1
   and d.expansion_id = $2
   and ($3 = '' or d.expansion ->> 'name' = $3)
 order by d.imported_at desc nulls last, d.id desc
 limit 1"#
    )
}

/// A name correction: `name` and `blueprint.name`, and nothing else in the row.
pub fn name_write(source: &str) -> String {
    format!(
        r#"update {source} b
   set name = $2,
       blueprint = jsonb_set(b.blueprint, '{{name}}', to_jsonb($2::text), false)
 where b.id = $1"#
    )
}

/// A set correction: `expansion_id`, `expansion` copied whole from another source row
/// of this database, and `blueprint.expansion_id`.
pub fn set_write(source: &str) -> String {
    format!(
        r#"update {source} b
   set expansion_id = $2::integer,
       expansion = (select d.expansion from {source} d where d.id = $3),
       blueprint = jsonb_set(b.blueprint, '{{expansion_id}}', to_jsonb($2::integer), false)
 where b.id = $1"#
    )
}

/// Both on one card, as one statement so the row is touched once. `create_missing` is
/// `false` throughout, so a `blueprint` key the row does not hold stays absent.
pub fn both_write(source: &str) -> String {
    format!(
        r#"update {source} b
   set name = $2,
       expansion_id = $3::integer,
       expansion = (select d.expansion from {source} d where d.id = $4),
       blueprint = jsonb_set(
         jsonb_set(b.blueprint, '{{name}}', to_jsonb($2::text), false),
         '{{expansion_id}}', to_jsonb($3::integer), false
       )
 where b.id = $1"#
    )
}

/// The candidate row: exactly the nine columns of the projection, computed from the
/// source row as it is now, and `projected_at`. The rarity keys are bound at `$1` and
/// the card at `$2`.
pub fn candidate_write(candidates: &str, source: &str) -> String {
    let nine = derive::nine("b", "$1");
    format!(
        r#"update {candidates} c
   set name = d.name,
       source_name = d.source_name,
       display_name = d.display_name,
       canonical_name = d.canonical_name,
       set_name = d.set_name,
       name_prefix = d.name_prefix,
       set_prefix = d.set_prefix,
       expansion_name = d.expansion_name,
       search_text = d.search_text,
       projected_at = now()
  from (
         select {nine}
           from {source} b
          where b.id = $2
       ) d
 where c.ct_id = $2"#
    )
}

/// The address row: the name, the set, the slug and the path the projection would
/// write for the candidate row as it is now, and the times. The slug and the path are
/// computed in a common table expression first, so the update never reads the value it
/// is writing.
pub fn address_write(candidates: &str, card_urls: &str) -> String {
    format!(
        r#"with fresh as (
       select c.card_id, c.name, c.set_name, c.projected_at,
              'card-' || public.marketplace_url_slug_part(c.name) || '-'
                   || public.marketplace_url_slug_part(
                        public.marketplace_card_url_collector_number(c.card_number, c.card_id))
                   || '-' || public.marketplace_url_slug_part(c.set_name) as canonical_slug
         from {candidates} c
        where c.ct_id = $1
     ),
     paths as (
       select f.card_id, f.name, f.set_name, f.projected_at, f.canonical_slug,
              '/marketplace/en/cards/' || f.card_id::text || '/' || f.canonical_slug
                as canonical_path
         from fresh f
     )
     update {card_urls} u
        set name = p.name,
            set_name = p.set_name,
            canonical_slug = p.canonical_slug,
            canonical_slug_normalized = public.marketplace_search_compact(p.canonical_slug),
            canonical_path = p.canonical_path,
            canonical_path_normalized = lower(p.canonical_path),
            source_projected_at = p.projected_at,
            updated_at = now()
       from paths p
      where u.ct_id = $1"#
    )
}

/// `is_unique` and `duplicate_group_size` for every address row that shares the old or
/// the new slug, so a card that moved away from a slug is not left holding its count.
pub fn groups_write(card_urls: &str) -> String {
    format!(
        r#"with groups as (
       select canonical_slug, count(*) as cards
         from {card_urls}
        where canonical_slug = any($1::text[])
        group by canonical_slug
     )
     update {card_urls} u
        set is_unique = (g.cards = 1),
            duplicate_group_size = g.cards::integer
       from groups g
      where u.canonical_slug = g.canonical_slug"#
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const SOURCE: &str = "marketplace_one_piece.cardtrader_blueprints";
    const CANDIDATES: &str = "public.marketplace_search_candidates";
    const CARD_URLS: &str = "public.marketplace_card_urls";

    #[test]
    fn a_dry_run_does_not_lock_and_a_run_that_writes_does() {
        let dry = source_read(SOURCE, false);
        assert!(!dry.contains("for update"), "{dry}");
        assert!(dry.ends_with("where b.id = $1"), "{dry}");
        let held = source_read(SOURCE, true);
        assert!(held.ends_with("where b.id = $1 for update"), "{held}");
        assert!(!candidate_read(CANDIDATES, false).contains("for update"));
        assert!(candidate_read(CANDIDATES, true).ends_with("where c.ct_id = $1 for update"));
        assert!(!address_read(CARD_URLS).contains("for update"));
    }

    #[test]
    fn the_source_row_write_names_only_the_columns_the_list_names() {
        let name = name_write(SOURCE);
        assert!(name.contains("set name = $2"), "{name}");
        let in_place = "jsonb_set(b.blueprint, '{name}', to_jsonb($2::text), false)";
        assert!(name.contains(in_place), "{name}");
        assert!(!name.contains("expansion_id"), "{name}");
        let set = set_write(SOURCE);
        assert!(set.contains("set expansion_id = $2::integer"), "{set}");
        assert!(set.contains("to_jsonb($2::integer)"), "{set}");
        assert!(!set.contains("set name"), "{set}");
        let both = both_write(SOURCE);
        assert!(both.contains("set name = $2"), "{both}");
        assert!(both.contains("expansion_id = $3::integer"), "{both}");
        assert_eq!(both.matches("jsonb_set(").count(), 2, "{both}");
    }

    #[test]
    fn the_expansion_is_copied_and_never_built_here() {
        for sql in [set_write(SOURCE), both_write(SOURCE)] {
            assert!(
                sql.contains("expansion = (select d.expansion from"),
                "the JSON is copied from another row of this database: {sql}"
            );
            assert!(!sql.contains("jsonb_build_object"), "{sql}");
            assert!(!sql.contains("||"), "the JSON is not built by hand: {sql}");
        }
    }

    #[test]
    fn the_candidate_row_gets_the_nine_columns_and_the_time() {
        let sql = candidate_write(CANDIDATES, SOURCE);
        for column in [
            "name = d.name",
            "source_name = d.source_name",
            "display_name = d.display_name",
            "canonical_name = d.canonical_name",
            "set_name = d.set_name",
            "name_prefix = d.name_prefix",
            "set_prefix = d.set_prefix",
            "expansion_name = d.expansion_name",
            "search_text = d.search_text",
            "projected_at = now()",
        ] {
            assert!(sql.contains(column), "{column} is missing from {sql}");
        }
        assert!(sql.contains("unnest($1::text[])"), "{sql}");
    }

    #[test]
    fn the_group_counts_cover_the_old_and_the_new_slug() {
        let sql = groups_write(CARD_URLS);
        assert!(
            sql.contains("where canonical_slug = any($1::text[])"),
            "{sql}"
        );
        assert!(sql.contains("is_unique = (g.cards = 1)"), "{sql}");
        assert!(
            sql.contains("duplicate_group_size = g.cards::integer"),
            "{sql}"
        );
    }
}
