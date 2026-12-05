-- scripts/sql/153_cardtrader_sold_engine_ownership.sql
-- db: writer
-- phase: contract
-- destructive: the rename has no window in which a caller loses the function — the guard is
--   created under the old name, with the same signature, the same return type and the same
--   privileges copied from the original's pg_proc.proacl, in the same transaction as the
--   rename — so every caller keeps what it called, and the only behaviour that changes is
--   that a day the engine claimed answers 0 instead of rebuilding.
--
-- Pokémon's sold graph belongs to `pokoin-cardtrader-sold`
-- (`pokoin-rust/apps/cardtrader-sold`, docs/CARDTRADER_DAILY_DUMP.md "Sold graph") from now
-- on, so the Oracle SQL rebuild must stop overwriting the days the engine priced.
--
-- Two things happen here, both additive to the schema:
--
--   1. `cardtrader_sold_daily_owner` is the ownership ledger. The engine inserts one row per
--      night it prices, in the same transaction that writes that night's rows
--      (`src/db.rs:write_rows`).
--   2. `refresh_cardtrader_sold_daily` is renamed to `refresh_cardtrader_sold_daily_oracle` —
--      its body is untouched, whatever version 071/086/087/101/102 left live, and its ACL is
--      carried by the rename — and a guard of the same name and signature takes its place. The
--      guard claims a ledger day before it does anything else and returns 0 for it; otherwise
--      it calls the preserved original, so the nightly
--      `finalize_cardtrader_daily_market_refresh` (`cardtrader-listing-qty-diff.sql:942` hop)
--      keeps working for the days the engine has not reached yet and never rebuilds a day the
--      engine owns.
--
-- The two writers are serialized by an advisory lock on the day, not by the ledger read: a
-- re-derive of one day and an engine write of the same day could otherwise both find the day
-- unclaimed, and the engine's insert would then raise a unique violation inside the Oracle
-- transaction. Both take `pg_advisory_xact_lock(20260150, target_day - date '2000-01-01')`
-- before they look at the ledger, the engine in `src/db.rs` (`SOLD_DAY_LOCK_CLASS`, the same
-- expression so both sides name the same key), the guard here. A nightly run that is already
-- mid-transaction therefore blocks on the lock instead of racing it.
--
-- A full rebuild (`refresh_cardtrader_sold_daily(null)`, which truncates the whole table)
-- REFUSES rather than silently skipping days: the sanitizer scripts that call it with no
-- argument now have to call `refresh_cardtrader_sold_daily_oracle(null)` and accept that the
-- engine will price its own days again the next night.
--
-- Seven released sanitizers re-create the guarded name and truncate the table, so running one
-- of them after this file silently replaces the guard and wipes the days the engine priced:
-- sanitize-cheap25-inferred-sales.sql:33, sanitize-lazy-en-and-sep11-cutover.sql:140,
-- sanitize-listed-median-sales.sql:20, sanitize-listing-id-rotated-sales.sql:61,
-- sanitize-same-stack-still-listed-inferred-sales.sql:99,
-- sanitize-sep12-complete-book-cutover.sql:31, sanitize-still-listed-inferred-sales.sql:34
-- (all under scripts/sql/). Each must now `create or replace function
-- public.refresh_cardtrader_sold_daily_oracle` instead. They cannot say so in their own
-- headers: scripts/check-migrations.sh rule (a) forbids editing any file that was already in
-- scripts/sql at its baseline c22f9f67, which is why the list is here.
--
-- Apply on the nezopt writer to `pokoin_marketplace` only — no other game database runs this
-- SQL as a job — as the database's owning role (this writer has `pokoin_marketplace`,
-- `pokoin_replicator` and `pokoin_scan_language`; there is no `pokoin_migrator` here):
--
--   docker exec -i pokoin-marketplace-postgres-15t \
--     psql -U pokoin_marketplace -d pokoin_marketplace -v ON_ERROR_STOP=1 \
--     < scripts/sql/153_cardtrader_sold_engine_ownership.sql
--
-- Undo: scripts/sql-reverts/153_cardtrader_sold_engine_ownership.revert.sql
begin;

create table if not exists public.cardtrader_sold_daily_owner (
    observed_day date NOT NULL,
    writer text DEFAULT 'pokoin-cardtrader-sold' NOT NULL,
    owned_at timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT cardtrader_sold_daily_owner_pkey PRIMARY KEY (observed_day)
);

-- The engine's own role has to be able to claim a day, and the nightly job has to be able to
-- read the ledger through the guard. Grants are conditional because the role set differs per
-- database: this writer owns the schema as `pokoin_marketplace`, and the service roles from
-- migration 124 may or may not be there.
do $$
declare
    reader text;
begin
    for reader in
        select unnest(array['pokoin_marketplace', 'pokoin_jobs', 'pokoin_api_read',
                            'pokoin_api_write'])
    loop
        if exists (select 1 from pg_roles where rolname::text = reader) then
            if reader in ('pokoin_api_read', 'pokoin_api_write') then
                execute format('grant select on public.cardtrader_sold_daily_owner to %I', reader);
            else
                execute format('grant select, insert, update, delete on public.cardtrader_sold_daily_owner to %I', reader);
            end if;
        end if;
    end loop;
end $$;

do $$
declare
    proc oid;
    args text;
    rettype text;
    definer boolean;
    func_owner name;
    original aclitem[];
    grantee name;
    grantor name;
    holder record;
begin
    select p.oid, pg_get_function_identity_arguments(p.oid), p.prorettype::regtype::text,
           p.prosecdef, r.rolname, p.proacl
      into proc, args, rettype, definer, func_owner, original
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
    raise notice 'guarding refresh_cardtrader_sold_daily(%) — security definer: %, owner: %, acl entries: %',
        args, definer, func_owner, coalesce(array_length(original, 1), 0);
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
            -- The lock first, so a concurrent engine write of this day is ordered against
            -- this read of the ledger rather than racing it (see the header).
            perform pg_advisory_xact_lock(20260150, (target_day - date '2000-01-01')::int);
            select count(*) into claimed
                from public.cardtrader_sold_daily_owner
                where observed_day = target_day;
            if claimed > 0 then
                return 0;
            end if;
            return public.refresh_cardtrader_sold_daily_oracle(target_day);
        end if;
        perform pg_advisory_xact_lock(20260150, (current_date - date '2000-01-01')::int);
        select count(*) into claimed from public.cardtrader_sold_daily_owner;
        if claimed > 0 then
            raise exception 'pokoin-cardtrader-sold owns % day(s) of cardtrader_sold_daily; rebuild every day over them with select public.refresh_cardtrader_sold_daily_oracle(null)', claimed;
        end if;
        return public.refresh_cardtrader_sold_daily_oracle(null);
    end;
    $guard$;

    -- Security definer only when the original was: an invoker guard still reaches the
    -- renamed original because the rename carried its privileges to that name, and the
    -- caller had them there before this file ran.
    execute format('alter function public.refresh_cardtrader_sold_daily(target_day date) %s',
                   case when definer then 'security definer' else 'security invoker' end);
    begin
        execute format('alter function public.refresh_cardtrader_sold_daily(target_day date) owner to %I', func_owner);
    exception when insufficient_privilege then
        -- Applying role is not a member of the function's owner role (this writer's function
        -- may be owned by postgres). The guard still works owned by the applying role; the
        -- notice says who has to run the ALTER.
        raise warning 'guard stays owned by current_user: run "alter function public.refresh_cardtrader_sold_daily(target_day date) owner to %" as %',
            func_owner, func_owner;
    end;

    -- The guard's EXECUTE privileges are the original function's, exactly: the captured
    -- proacl is replayed onto it, grant for grant, and PUBLIC is revoked first so a version
    -- that still grants PUBLIC execute by default cannot leak a privilege the original
    -- withheld. A NULL proacl means the defaults, which for a fresh function this owner
    -- reproduces by granting PUBLIC.
    revoke all on function public.refresh_cardtrader_sold_daily(target_day date) from public;
    if original is null then
        grant execute on function public.refresh_cardtrader_sold_daily(target_day date) to public;
    else
        for holder in select * from aclexplode(original) loop
            continue when holder.privilege_type <> 'EXECUTE';
            if holder.grantee = 0 then
                execute 'grant execute on function public.refresh_cardtrader_sold_daily(target_day date) to public'
                    || case when holder.is_grantable then ' with grant option' else '' end;
                continue;
            end if;
            select r.rolname into grantee from pg_roles r where r.oid = holder.grantee;
            if grantee is null then
                raise warning 'acl entry for role % is not in pg_roles: nothing to replay', holder.grantee;
                continue;
            end if;
            select r.rolname into grantor from pg_roles r where r.oid = holder.grantor;
            begin
                execute format('grant execute on function public.refresh_cardtrader_sold_daily(target_day date) to %I%s',
                               grantee, case when holder.is_grantable then ' with grant option' else '' end);
            exception when insufficient_privilege then
                -- An ACL entry the current role cannot replay (a grant some third role made)
                -- is reported rather than skipped quietly: the guard would then be callable
                -- by someone the nightly job is not.
                raise warning 'could not replay EXECUTE on public.refresh_cardtrader_sold_daily to % (grantor %): run that grant as %',
                    grantee, coalesce(grantor, 'the table owner'), coalesce(grantor, 'the table owner');
            end;
        end loop;
    end if;
end $$;

commit;
