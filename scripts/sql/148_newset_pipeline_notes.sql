-- scripts/sql/148_newset_pipeline_notes.sql
-- db: writer
-- phase: expand
--
-- Why a new card is not ready yet. The nightly new-set pipeline (`pokoin-newset`,
-- pokoin-rust/apps/newset) has three waits that are invisible in the catalog:
-- a blueprint with no stored picture, a single whose OCR has not run or came
-- back without a credit line, and a credit that no rule can name. None of them
-- is an error, and all of them repeat: without a record the next run asks for
-- the same GPU work and the report cannot tell "not yet tried" from "tried and
-- the human has to look".
--
-- One row per (blueprint, facet): the facet is the step, the reason is what
-- stopped it, `detail` is the free text a human needs (the cleaned credit for
-- `artist / unknown_name`). A facet has at most one live answer because the
-- next attempt replaces the note rather than stacking a second one — `facet`
-- and `reason` are the whole state, `noted_at` only says when it was last true.
--
-- The `ocr` facet is written for a blueprint that has no picture at all (it
-- cannot be OCR'd); the `artist` facet is written for a single that has an OCR
-- row but no usable name, or no picture. Both work lists skip a card whose facet
-- is noted, which is what makes the nightly idempotent instead of a retry storm.
--
-- Rows die with the blueprint (`on delete cascade`): a removed catalog card has
-- nothing to explain. The tool deletes a note when the condition it recorded is
-- gone — an `artist` note disappears the run after the card gains an artist row.
--
-- `layout` and `cm_link` are reserved for the two steps that do not write notes
-- yet, so the check list is the full set of facets and not only today's two.
--
-- Apply on the nezopt writer, pokoin_marketplace database. Idempotent.

create table if not exists public.marketplace_card_pipeline_notes (
    -- The leftover blueprint id (`pokoin_pokemon_blueprints.id`, the ct_id the
    -- catalog and the CDN keys use), not the public card id.
    blueprint_id bigint not null
        references public.pokoin_pokemon_blueprints (id) on delete cascade,
    -- The pipeline step this row speaks for.
    facet text not null check (facet in ('ocr', 'artist', 'layout', 'cm_link')),
    -- Why that step did not produce a row: `no_picture`, `no_ocr`,
    -- `no_illus_line`, `unknown_name`. Short and stable, so it can be counted.
    reason text not null,
    -- Whatever a human has to see: the cleaned credit that no printing agreed
    -- with, the object key that was missing. Empty when the reason says it all.
    detail text not null default '',
    -- The last run that observed this state; a note kept across runs is
    -- refreshed, so an old `noted_at` means the card left the work list.
    noted_at timestamptz not null default now(),
    primary key (blueprint_id, facet)
);

comment on table public.marketplace_card_pipeline_notes is
  'One row per (blueprint, facet): why the nightly new-set pipeline left this card alone, from pokoin-newset. The work lists skip a card whose facet is noted, so a failed OCR or an unnamed credit is recorded once instead of re-asked every night.';
comment on column public.marketplace_card_pipeline_notes.blueprint_id is
  'The ct_id (pokoin_pokemon_blueprints.id); the public card id is twice this. Not the public id: the artists, OCR and layout work is blueprint-keyed.';
comment on column public.marketplace_card_pipeline_notes.reason is
  'Machine-stable: no_picture, no_ocr, no_illus_line, unknown_name. Counted by pokoin-newset report, never free text — that is what detail is for.';
comment on column public.marketplace_card_pipeline_notes.noted_at is
  'The last run that saw this state. pokoin-newset only writes it when reason or detail changed, so a moved value means the answer changed, not that the job ran.';

-- Explicit grants for the least-privilege roles, where they exist (124): the
-- nightly runs as pokoin_jobs and is the only writer; the API and its read
-- pools only ever show a note.
do $$
begin
  if exists (select 1 from pg_roles where rolname = 'pokoin_jobs') then
    grant select, insert, update, delete on public.marketplace_card_pipeline_notes
      to pokoin_jobs;
  end if;
  if exists (select 1 from pg_roles where rolname = 'pokoin_api_read') then
    grant select on public.marketplace_card_pipeline_notes to pokoin_api_read;
  end if;
  if exists (select 1 from pg_roles where rolname = 'pokoin_api_write') then
    grant select on public.marketplace_card_pipeline_notes to pokoin_api_write;
  end if;
end $$;
