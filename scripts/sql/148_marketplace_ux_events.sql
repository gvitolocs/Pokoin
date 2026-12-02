-- scripts/sql/148_marketplace_ux_events.sql
-- db: writer
-- phase: expand
--
-- One visitor's journey across the site: what they did, in which order. The
-- existing `marketplace_card_events` answers "how much attention did this card
-- get" and its rows are keyed on a card, so a step that is about a person and
-- not about a card — an account created, a first listing published, a phone
-- paired, a checkout finished — has nowhere to go there. This table is that
-- place: one row per step, ordered by a session and a visitor key that the
-- browser mints for itself.
--
-- Nothing here identifies an account or a person. `signed_in` records only
-- that a verifiable bearer came with the request, so a journey can be split
-- into signed-out and signed-in legs; the uid, the email and the seller name
-- are not sent to this route, are not stored in it, and are not derivable from
-- the two id columns. The ids are random 128-bit values held by the browser
-- (`sessionStorage` per tab, `localStorage` per device) — a sign-in neither
-- links them to an account nor resets them. No client IP, no user agent.
--
-- `metadata` is what the endpoint kept after its own pass: the event names are
-- allowlisted, unknown keys dropped, every string cut to a limit and the search
-- query cut to 80 characters. Free text cannot reach this table by any other
-- route.
--
-- Reads it answers, and only these: "show me this visitor's steps in order"
-- (the `(visitor_id, occurred_at)` index) and "what happened in the last N days
-- / how many sessions did a step reach" (the `occurred_at` index). Nothing
-- joins it to a card, a listing or an order: `card_id` is a hint the client had
-- already resolved for a step about one card, and it is nullable because most
-- journey steps have no card at all.
--
-- Retention is not defined by this file. The table only ever grows, and the
-- query that prunes it (an age cap, or a roll to a daily summary) is a separate
-- decision with its own contract — see the report for what is deliberately not
-- done here.
--
-- Apply on the nezopt writer, pokoin_marketplace database. Idempotent; the API
-- writes it and nothing reads it yet, so this may run before or after the code
-- that fills it. The Pi replica follows by physical replication.
--
--   docker exec -i pokoin-marketplace-postgres-15t psql -U pokoin_marketplace \
--     -d pokoin_marketplace -v ON_ERROR_STOP=1 < scripts/sql/148_marketplace_ux_events.sql

create table if not exists public.marketplace_ux_events (
    -- Insert order doubles as the tie-breaker for two rows stamped in the same
    -- transaction instant, which a journey read otherwise has no way to order.
    id bigserial primary key,
    -- Server receive time, not browser time: a client clock a few minutes off
    -- must not move a step outside the window a report counts.
    occurred_at timestamptz not null default now(),
    -- One of the endpoint's allowlisted step names (page_view, signup_started,
    -- …). Deliberately unchecked here: a new step is the endpoint's business,
    -- and a check would make every added step a migration.
    event_type text not null,
    -- This tab session's random id, as the browser sent it. Null when the
    -- client sent no usable one.
    session_id text,
    -- This device's random id. Null when the browser asked not to be tracked
    -- (globalPrivacyControl / Do Not Track, or a build with keying off), which
    -- is why the journey read groups on it but never requires it.
    visitor_id text,
    -- True when a verifiable bearer arrived with the request. Not an account
    -- reference: no uid, no email, nothing the token's claims carried.
    signed_in boolean not null default false,
    -- The ROUTE PATTERN the step happened on (`/marketplace/:lang/cards/:cardId`),
    -- never a pathname: the username, handle, invite code and location of a URL
    -- have no way to reach this table. Null when the client sent something that
    -- was not a route at all.
    path text,
    -- The card a step happened to be about, when there was one. Never resolved
    -- or validated against the catalogue: an unknown id stays an unknown id.
    card_id bigint,
    -- The endpoint's surviving keys for that step (query, resultCount,
    -- zeroResults, type, code, tab). Shape only, capped on the way in.
    metadata jsonb not null default '{}'::jsonb,
    constraint marketplace_ux_events_event_type_present check (event_type <> '')
);

comment on table public.marketplace_ux_events is
  'Site journey steps, one row per step: what a browser session did on the site and in which order. Carries no account identifier — signed_in is a boolean, the two id columns are random values the browser mints, and no ip, user agent, email or name is stored.';
comment on column public.marketplace_ux_events.occurred_at is
  'Server receive time. The client sends no timestamp, so a skewed browser clock cannot reorder a journey.';
comment on column public.marketplace_ux_events.signed_in is
  'Whether the request carried a token the verifier accepted. The token''s contents — uid, email, name — are never read into this table.';
comment on column public.marketplace_ux_events.path is
  'The router''s own pattern for the page, with a person-shaped segment left as its `:name` placeholder. Null means the client sent something that was not a route.';
comment on column public.marketplace_ux_events.card_id is
  'Hint only: the card the step was about when it was about one. Not a foreign key, not resolved against the catalogue, null for most steps.';

-- The journey read: one visitor's steps oldest-first (or newest-first within a
-- window). `visitor_id` first so the equality picks the few rows, `occurred_at`
-- next so reading them in order is an index scan rather than a sort.
create index if not exists marketplace_ux_events_visitor_occurred_idx
    on public.marketplace_ux_events (visitor_id, occurred_at);

-- Time-first reads: what happened in a window, and how far back the table has
-- to be kept. Without it every such query is a full sequential scan of a table
-- that only ever grows.
create index if not exists marketplace_ux_events_occurred_idx
    on public.marketplace_ux_events (occurred_at);

-- Least-privilege roles (124), where they exist on this database: the API writes
-- as pokoin_api_write and reads as pokoin_api_write / pokoin_api_read, an
-- operator's report query reads through the replica role. `bigserial` also needs
-- the sequence, which 124's default privileges cover only for tables the owner
-- role creates.
do $$
begin
  if exists (select 1 from pg_roles where rolname = 'pokoin_api_write') then
    grant select, insert on public.marketplace_ux_events to pokoin_api_write;
    -- The serial's own sequence, only when this table really is serial-keyed.
    if to_regclass('public.marketplace_ux_events_id_seq') is not null then
      execute 'grant usage, select on sequence public.marketplace_ux_events_id_seq to pokoin_api_write';
    end if;
  end if;
  if exists (select 1 from pg_roles where rolname = 'pokoin_api_read') then
    grant select on public.marketplace_ux_events to pokoin_api_read;
  end if;
  if exists (select 1 from pg_roles where rolname = 'pokoin_jobs') then
    grant select on public.marketplace_ux_events to pokoin_jobs;
  end if;
end $$;
