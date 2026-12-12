#!/usr/bin/env python3
"""Summarize the daily CardTrader stages without changing their import result."""
import argparse
import datetime as dt
import hashlib
import json
import os
import pathlib
import subprocess
import sys

DEFAULT_NOTIFIER = "/home/nez/Projects/Startup/Pokoin/tcgprices/notify_flareon.py"
ANALYTICS_SQL = """
select json_build_object(
  'dumpDay', observed_day, 'sourceTimestamp', max(refreshed_at),
  'printings', count(*)
)
from public.cardtrader_blueprint_daily_analytics
where observed_day = (
  select observed_day from public.cardtrader_blueprint_daily_analytics
  order by observed_day desc limit 1
)
group by observed_day;
"""


def timestamp(value):
    try:
        parsed = dt.datetime.fromisoformat(str(value).replace("Z", "+00:00"))
        if parsed.tzinfo is None:
            return None
        return parsed.astimezone(dt.timezone.utc)
    except (ValueError, TypeError):
        return None


def read_report(path):
    try:
        report = json.loads(path.read_text())
        return report if isinstance(report, dict) else {}
    except (OSError, ValueError):
        return {}


def count(value):
    return value if isinstance(value, int) and not isinstance(value, bool) and value >= 0 else 0


def probe_analytics(started_at):
    """Read the newest daily bucket on the local writer, with bounded locks/time."""
    command = [
        "docker", "exec", "-e", "PGOPTIONS=-c statement_timeout=5000 -c lock_timeout=1000",
        "pokoin-marketplace-postgres-15t", "psql", "-X", "-At",
        "-U", "pokoin_marketplace", "-d", "pokoin_marketplace",
        "-v", "ON_ERROR_STOP=1", "-c", ANALYTICS_SQL,
    ]
    try:
        result = subprocess.run(command, capture_output=True, text=True, timeout=12)
        if result.returncode:
            return {"state": "unknown"}
        if not result.stdout.strip():
            return {"state": "missing"}
        row = json.loads(result.stdout)
        state = analytics_state(row, started_at)
        if state == "unknown":
            return {"state": "unknown"}
        row["state"] = state
        return row
    except (OSError, ValueError, AttributeError, subprocess.TimeoutExpired):
        return {"state": "unknown"}


def analytics_state(row, started_at):
    """fresh: refreshed during this run. expected: the previous night's bucket.

    The analytics come from the Oracle market refresh (01:00 UTC, done ~02:40), after
    this notifier runs (~00:55), so a healthy night still shows the previous night's
    bucket here. Anything older means a refresh was missed (14 Oct 2026) and stays stale.
    """
    source_time = timestamp(row.get("sourceTimestamp"))
    run_time = timestamp(started_at)
    try:
        dump_day = dt.date.fromisoformat(str(row.get("dumpDay")))
    except ValueError:
        dump_day = None
    if not source_time or not run_time:
        return "unknown"
    if source_time >= run_time:
        return "fresh"
    if dump_day and dump_day >= run_time.date() - dt.timedelta(days=1):
        return "expected"
    return "stale"


def catalogue_gaps(catalog, stages):
    """(expected games the catalogue never reached, whether an older report shows an unfinished run).

    Since 2026-12 status.json carries `expected`, so a run killed part way can still name the games
    it never reached: those in none of games, errors or skipped. An older file has no `expected`,
    and only a non-zero catalogue stage with no `finishedAt` can say the run did not finish.
    """
    expected = catalog.get("expected")
    if isinstance(expected, list):
        reached = set()
        for key in ("games", "errors", "skipped"):
            rows = catalog.get(key)
            if isinstance(rows, list):
                reached.update(row["database"] for row in rows
                               if isinstance(row, dict) and isinstance(row.get("database"), str))
        return sorted({name for name in expected if isinstance(name, str) and name} - reached), False
    if stages.get("catalog", 0) != 0 and not catalog.get("finishedAt"):
        return [], True
    return [], False


def import_check_lines(catalog):
    """What CardTrader corrected since we imported it, and what a new set still lacks.

    The catalogue stage writes `check: {drift, differences, coverage}` per game (or
    `{error}`). A malformed entry is ignored, as every other report field here is, and
    none of these lines changes the status of the run.
    """
    games = catalog.get("games")
    if not isinstance(games, list):
        return []
    totals = dict.fromkeys(("set", "name", "number", "identity"), 0)
    identity_ids, new_sets, thin_days, failed, difference_files = [], [], [], [], []
    for game in games:
        if not isinstance(game, dict):
            continue
        database = game.get("database")
        if not isinstance(database, str) or not database:
            database = "unknown game"
        check = game.get("check")
        if not isinstance(check, dict):
            continue
        error = check.get("error")
        if isinstance(error, str) and error:
            failed.append(database)
            continue
        drift = check.get("drift")
        if isinstance(drift, dict):
            for kind in totals:
                bucket = drift.get(kind)
                totals[kind] += count(bucket.get("count")) if isinstance(bucket, dict) else 0
            identity = drift.get("identity")
            if isinstance(identity, dict) and isinstance(identity.get("examples"), list):
                identity_ids += [str(item["id"]) for item in identity["examples"]
                                 if isinstance(item, dict) and isinstance(item.get("id"), (str, int))
                                 and not isinstance(item.get("id"), bool)]
        if count(check.get("differences")) > 0:
            difference_files.append(database)
        coverage = check.get("coverage")
        if isinstance(coverage, list):
            for row in coverage:
                if not isinstance(row, dict):
                    continue
                cards = row.get("cards")
                if not isinstance(cards, int) or isinstance(cards, bool) or cards < 0:
                    continue
                name = row.get("set")
                new_sets.append((cards, name if isinstance(name, str) and name else "unknown set", database, row))
                days = row.get("thinDays")
                if isinstance(days, list):
                    thin_days += [day for day in days if isinstance(day, str) and day]
    lines = []
    if any(totals.values()):
        changed = (f"Changed at CardTrader since we imported: {totals['set']} sets, "
                   f"{totals['name']} names, {totals['number']} numbers")
        if totals["identity"]:
            changed += f"; {totals['identity']} may now be a different card ({', '.join(identity_ids[:3])})"
        lines.append(changed + ".")
        # The catalogue stage wrote every difference of these games into the run folder;
        # the counts above are only a summary of it.
        if difference_files:
            named = sorted(difference_files)
            tail = f" and {len(named) - 6} more" if len(named) > 6 else ""
            lines.append("Full list: <database>-differences.tsv in the run folder, for "
                         + ", ".join(named[:6]) + tail + ".")
    for cards, name, database, row in sorted(new_sets, key=lambda item: (-item[0], item[1], item[2]))[:6]:
        line = f"New set {name} ({database}): {cards} cards, {count(row.get('withoutPicture'))} without a picture"
        if row.get("withSale") is None:
            lines.append(line + ". No sale history yet.")
            continue
        sales = count(row.get("withSale"))
        line += (f", {sales} with a near-mint sale, {count(row.get('withWeek'))} with a week figure, "
                 f"{count(row.get('withMonth'))} with a month figure")
        day = row.get("firstMonthDay")
        if sales == 0:
            line += ". No sale history yet."
        elif count(row.get("withMonth")) == 0 and isinstance(day, str) and day:
            line += f". First month figure possible {day}."
        else:
            line += "."
        lines.append(line)
    if thin_days:
        days = sorted(set(thin_days))[:5]
        lines.append(f"Sales data looks incomplete on {', '.join(days)}: the figures above may be too low.")
    if failed:
        lines.append("Import check failed for: " + ", ".join(failed) + ".")
    return lines


def build_summary(root, started_at, exit_code, stages, analytics, code=None):
    listing = read_report(root / "listing-dump-status.json")
    catalog = read_report(root / "status.json")
    total = count(listing.get("totalExpansions"))
    completed = count(listing.get("completed"))
    run_time = timestamp(started_at)
    listing_start = timestamp(listing.get("startedAt"))
    listing_finish = timestamp(listing.get("finishedAt"))
    current_report = bool(run_time and listing_start and listing_finish
                          and listing_start >= run_time and listing_finish >= listing_start)
    raw_complete = bool(current_report and total > 0 and completed == total
                        and isinstance(listing.get("errors"), list) and not listing["errors"]
                        and stages.get("dump") == 0)
    not_reached, catalogue_unfinished = catalogue_gaps(catalog, stages)
    failed_stages = [name for name, code in stages.items() if code != 0]
    status = "complete" if raw_complete and not failed_stages and exit_code == 0 \
        and not not_reached and not catalogue_unfinished \
        and analytics.get("state") in ("fresh", "expected") else "partial" if raw_complete else "failed"
    lines = [f"CardTrader daily update: {status} ({root.name})."]
    if raw_complete:
        lines.append(f"Raw listing dump complete: {completed}/{total} expansions, "
                     f"{count(listing.get('listings'))} listings. Finished {listing['finishedAt']}.")
    elif current_report:
        lines.append(f"Raw listing dump incomplete: {completed}/{total} expansions; "
                     f"{len(listing.get('errors', [])) if isinstance(listing.get('errors'), list) else 'unknown'} errors.")
    else:
        lines.append("Raw listing dump completion is unverified (missing, incomplete or stale report).")
    if listing.get("stoppedAtDeadline") is True:
        seconds = listing.get("maxSeconds")
        limit = (f"{round(seconds / 3600, 1)} h "
                 if isinstance(seconds, (int, float)) and not isinstance(seconds, bool) and seconds > 0 else "")
        lines.append(f"Raw listing dump stopped at its {limit}deadline after {completed}/{total} expansions.")
    state = analytics.get("state", "unknown")
    if state in ("fresh", "expected", "stale"):
        label = {"fresh": "fresh", "expected": "previous night's bucket (tonight's is built by the "
                 "Oracle market refresh at 01:00 UTC)", "stale": "BEHIND, a nightly refresh was missed"}[state]
        lines.append(f"Pokemon daily price analytics: {label}; source refresh "
                     f"{analytics['sourceTimestamp']}, dump bucket {analytics.get('dumpDay', 'unknown')}, "
                     f"{count(analytics.get('printings'))} printings.")
    elif state == "missing":
        lines.append("Pokemon daily price analytics: no daily rows found.")
    else:
        lines.append("Pokemon daily price analytics: freshness unknown (writer probe unavailable).")
    if code and code.get("commit"):
        undeployed = code.get("undeployed")
        lines.append(f"Job code {code['commit']}" + (
            f"; {undeployed} newer job-script commits on origin/main are not deployed "
            "(scripts/deploy-cardtrader-daily-checkout.sh)." if isinstance(undeployed, int) and undeployed > 0
            else "."))
    if failed_stages:
        lines.append("Failed stages: " + ", ".join(failed_stages) + ".")
    errors = catalog.get("errors")
    if isinstance(errors, list) and errors:
        games = sorted({str(row.get("database", "unknown game")) for row in errors if isinstance(row, dict)})
        lines.append("Catalogue failures: " + ", ".join(games) + ".")
    if not_reached:
        lines.append("Catalogue games not reached: " + ", ".join(not_reached)
                     + ". No new listing book for them tonight.")
    elif catalogue_unfinished:
        lines.append("Catalogue run did not finish; games after the last finished one were not reached.")
    deferred = catalog.get("deferred")
    if isinstance(deferred, list) and deferred:
        parts = []
        for row in deferred:
            if not isinstance(row, dict):
                continue
            ids = [str(item.get("id")) for item in row.get("expansions", []) if isinstance(item, dict)]
            parts.append(f"{row.get('database', 'unknown game')} {', '.join(ids)}")
        if parts:
            lines.append("New expansions deferred to the next run (CardTrader export not ready): "
                         + "; ".join(parts) + ".")
    lines.extend(import_check_lines(catalog))
    if status == "complete":
        lines.append("Catalogue, pictures and artwork stages completed.")
    lines.append("Daily prices are listing asks; inferred sold prices remain separate.")
    return {
        "source": "cardtrader", "status": status, "message": "\n".join(lines)[:3500],
        "eventKey": f"cardtrader:{root.name}:{started_at}",
        "importExitCode": exit_code, "stages": stages,
        "rawDumpComplete": raw_complete, "analytics": analytics, "code": code or {},
    }


def write_json(path, payload):
    path.parent.mkdir(parents=True, exist_ok=True)
    temporary = path.with_suffix(".part")
    temporary.write_text(json.dumps(payload, indent=2) + "\n")
    temporary.replace(path)


def send_summary(summary, notifier):
    try:
        result = subprocess.run([
            sys.executable, notifier, "--source", summary["source"],
            "--status", summary["status"], "--message", summary["message"],
            "--event-key", summary["eventKey"],
        ], capture_output=True, text=True, timeout=30)
        return result.returncode == 0
    except (OSError, subprocess.TimeoutExpired):
        return False


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--run-root", required=True, type=pathlib.Path)
    parser.add_argument("--started-at", required=True)
    parser.add_argument("--exit-code", required=True, type=int)
    parser.add_argument("--stage-result", action="append", default=[])
    parser.add_argument("--code-commit", default="")
    parser.add_argument("--code-undeployed", default="")
    parser.add_argument("--notifier", default=os.environ.get("POKOIN_PRICE_NOTIFIER", DEFAULT_NOTIFIER))
    args = parser.parse_args(argv)
    stages = {}
    for value in args.stage_result:
        name, code = value.split("=", 1)
        stages[name] = int(code)
    code = {"commit": args.code_commit,
            "undeployed": int(args.code_undeployed) if args.code_undeployed.isdigit() else None}
    summary = build_summary(args.run_root, args.started_at, args.exit_code, stages,
                            probe_analytics(args.started_at), code)
    # Retain the exact payload before delivery, even if the shared notifier is missing.
    event_hash = hashlib.sha256(summary["eventKey"].encode()).hexdigest()
    event_path = args.run_root / "notification-outbox" / (event_hash + ".json")
    write_json(event_path, summary)
    delivered = send_summary(summary, args.notifier)
    summary["delivery"] = "delivered" if delivered else "pending"
    write_json(event_path, summary)
    write_json(args.run_root / "notification-status.json", summary)
    print(summary["message"])
    print(f"CardTrader notification {summary['delivery']}; update status {summary['status']}.")
    return 0 if delivered else 1


if __name__ == "__main__":
    raise SystemExit(main())
