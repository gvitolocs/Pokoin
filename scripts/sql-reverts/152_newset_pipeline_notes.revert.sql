-- Written with the migration (SP-C003, 2026-12-05); never run on production, at most on a throwaway copy.
-- reverts: scripts/sql/152_newset_pipeline_notes.sql
-- db: writer
-- destructive: drops public.marketplace_card_pipeline_notes and every pipeline note in it; artist, OCR and layout rows are untouched.

-- Reverting loses the memory of what was already tried, not any card data. The
-- nightly work lists stop skipping noted cards: `worklist ocr` asks the GPU for
-- the same blueprints it once reported as having no picture, and `artists`
-- re-lists the singles whose credit no rule could name, so one run repeats work
-- a previous run had already refused. `pokoin-newset` then refuses to run at all
-- with `--apply`, on any subcommand, until the migration is applied again — its
-- error names scripts/sql/152_newset_pipeline_notes.sql — while a read still
-- works and treats every card as un-noted. Re-applying 152 restores the table;
-- the notes that were dropped are re-observed by the next runs, one per
-- (blueprint, facet), and nothing else in the schema is involved.

begin;
set local lock_timeout = '3s';

do $$ begin
  if pg_is_in_recovery() then raise exception 'refusing to run on a replica'; end if;
end $$;

drop table if exists public.marketplace_card_pipeline_notes;

commit;
