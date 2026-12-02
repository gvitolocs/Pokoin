-- Pokémon's sold graph belongs to `pokoin-cardtrader-sold`
-- (`pokoin-rust/apps/cardtrader-sold`, docs/CARDTRADER_DAILY_DUMP.md "Sold graph") from
-- now on, so the Oracle SQL rebuild must stop overwriting the days the engine priced.
--
-- Two things happen here, both additive:
--
--   1. `cardtrader_sold_daily_owner` is the ownership ledger. The engine inserts one row
--      per removed day in the same transaction that writes that day's rows.
--   2. `refresh_cardtrader_sold_daily` is renamed to
--      `refresh_cardtrader_sold_daily_oracle` — its body is untouched, whatever version
--      071/086/087/101/102 left live — and a guard of the same name and signature takes
--      its place. The guard returns 0 for a day the ledger claims and otherwise calls the
--      preserved original, so the nightly `finalize_cardtrader_daily_market_refresh`
--      (`cardtrader-listing-qty-diff.sql:942` hop) keeps working for the days the engine
--      has not reached yet and never rebuilds a day the engine owns.
--
-- A full rebuild (`refresh_cardtrader_sold_daily(null)`, which truncates the whole table)
-- REFUSES rather than silently skipping days: the sanitizer scripts that call it with no
-- argument now have to call `refresh_cardtrader_sold_daily_oracle(null)` and accept that
-- the engine will price its own days again the next night.
--
-- Apply on the nezopt writer to `pokoin_marketplace` only — no other game database runs
-- this SQL as a job — as pokoin_migrator:
--
--   docker exec -i pokoin-marketplace-postgres-15t \
--     psql -U pokoin_migrator -d pokoin_marketplace -v ON_ERROR_STOP=1 \
--     < scripts/sql/150_cardtrader_sold_engine_ownership.sql
begin;

create table if not exists public.cardtrader_sold_daily_owner (
    observed_day date NOT NULL,
    writer text DEFAULT 'pokoin-cardtrader-sold' NOT NULL,
    owned_at timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT cardtrader_sold_daily_owner_pkey PRIMARY KEY (observed_day)
);

-- 124's default privileges cover a table pokoin_migrator creates; the grants are explicit
-- too, mirroring 131, for a database where the owner differs.
do $$
begin
  if exists (select 1 from pg_roles where rolname = 'pokoin_jobs') then
    grant select, insert, update, delete on public.cardtrader_sold_daily_owner to pokoin_jobs;
  end if;
  if exists (select 1 from pg_roles where rolname = 'pokoin_api_read') then
    grant select on public.cardtrader_sold_daily_owner to pokoin_api_read;
  end if;
  if exists (select 1 from pg_roles where rolname = 'pokoin_api_write') then
    grant select on public.cardtrader_sold_daily_owner to pokoin_api_write;
  end if;
end $$;

do $$
declare
  proc oid;
  args text;
  rettype text;
  definer boolean;
  owner name;
  holder record;
begin
  select p.oid, pg_get_function_identity_arguments(p.oid), p.prorettype::regtype::text,
         p.prosecdef, r.rolname
    into proc, args, rettype, definer, owner
    from pg_proc p
    join pg_roles r on r.oid = p.proowner
   where p.proname = 'refresh_cardtrader_sold_daily'
     and p.pronamespace = 'public'::regnamespace;
  if proc is null then
    raise notice 'no public.refresh_cardtrader_sold_daily here: nothing to guard';
    return;
  end if;
  -- The signature is what the guard below is written against. A different one — an
  -- overload, a parameter this file has never seen, or a return type the nightly caller
  -- would have to be re-read for — stops the migration rather than leaving two plausible
  -- writers of the same table.
  if (select count(*) from pg_proc
       where proname = 'refresh_cardtrader_sold_daily'
         and pronamespace = 'public'::regnamespace) <> 1 then
    raise exception 'public.refresh_cardtrader_sold_daily is overloaded: decide which writer this guard replaces before applying';
  end if;
  if args <> 'target_day date' then
    raise exception 'unexpected signature public.refresh_cardtrader_sold_daily(%): rewrite this guard for it', args;
  end if;
  if rettype <> 'integer' then
    raise exception 'public.refresh_cardtrader_sold_daily(%) returns %: this guard returns integer, so it would change what the caller reads', args, rettype;
  end if;
  if to_regprocedure('public.refresh_cardtrader_sold_daily_oracle(date)') is not null then
    raise notice 'already guarded: refresh_cardtrader_sold_daily_oracle(date) exists, leaving it alone';
    return;
  end if;
  raise notice 'guarding refresh_cardtrader_sold_daily(%) — security definer: %, owner: %', args, definer, owner;
  alter function public.refresh_cardtrader_sold_daily(target_day date)
    rename to refresh_cardtrader_sold_daily_oracle;

  create or replace function public.refresh_cardtrader_sold_daily(
    target_day date default null
  )
  returns integer
  language plpgsql
  set search_path = public
  set statement_timeout = 0
  as $guard$
  declare
    claimed integer;
  begin
    if target_day is not null then
      select count(*) into claimed
        from public.cardtrader_sold_daily_owner
       where observed_day = target_day;
      if claimed > 0 then
        return 0;
      end if;
      return public.refresh_cardtrader_sold_daily_oracle(target_day);
    end if;
    select count(*) into claimed from public.cardtrader_sold_daily_owner;
    if claimed > 0 then
      raise exception 'pokoin-cardtrader-sold owns % day(s) of cardtrader_sold_daily; rebuild every day over them with select public.refresh_cardtrader_sold_daily_oracle(null)', claimed;
    end if;
    return public.refresh_cardtrader_sold_daily_oracle(null);
  end;
  $guard$;

  -- Whatever rights the nightly job had on the old name, it has on the guard.
  execute format('alter function public.refresh_cardtrader_sold_daily(target_day date) %s',
                 case when definer then 'security definer' else 'security invoker' end);
  execute format('alter function public.refresh_cardtrader_sold_daily(target_day date) owner to %I', owner);
  for holder in
    select q.rolname
      from pg_proc p
      join aclexplode(p.proacl) a on true
      join pg_roles q on q.oid = a.grantee
     where p.oid = proc
       and a.privilege_type = 'EXECUTE'
       and q.rolname <> 'PUBLIC'
  loop
    execute format('grant execute on function public.refresh_cardtrader_sold_daily(target_day date) to %I', holder.rolname);
  end loop;
end $$;

commit;
