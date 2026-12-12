# Portfolio segments (one graph per slice of the collection)

`GET /api/marketplace-portfolio-history` prices the whole collection into one
daily series. A **segment** is a slice of that collection the seller dashboard can
draw as its own graph on the same days: a Pokémon era, sealed product, graded
slabs, or one set of another game. Every existing response field stays, and stored
days keep the value they were written with; segments are added beside them.

Code: `pokoin-rust/crates/accounts/src/domain/portfolio_segments.rs` (the table
and the rules), `.../domain/portfolio_history.rs` (days and freezing),
`.../handlers/portfolio.rs` (read, store, respond).

## The keys

A key is an opaque string. Nothing parses it back; it only travels from the
server to the client and back again.

| Shape | Holds |
| --- | --- |
| `pokemon:era:<id>` | The Pokémon holdings of one era band (`vintage`, `mid`, `xy`, `sm`, `swsh`, `sv`, `post-sv`, `other`). |
| `pokemon:sealed`, `pokemon:graded` | Sealed / graded Pokémon, cutting across the bands. |
| `game:<game id>` | Everything listed under that game (`game:pokemon` is the whole Pokémon collection). |
| `all:sealed`, `all:graded` | Sealed / graded of **every** game. |
| `<game>:sealed`, `<game>:graded` | Sealed / graded of one game, for every game the days carry. |
| `<game>:set:<slug>` | One set of a non-Pokémon game (`riftbound:set:dawn-of-a-new-era`). |

The era bands partition the Pokémon holdings, so their values add up to
`game:pokemon`. Sealed and graded cut across them: one sealed Booster Box is in
`pokemon:era:sv`, `pokemon:sealed`, `all:sealed`, `game:pokemon`. Pokémon is cut
by era and gets no set keys; every other game is cut by set instead of by era,
because a Riftbound collection has no Scarlet & Violet band to fall in.

*Sealed* means the listing says so (`sealed`) or the catalog product type is not a
loose single (`card`, `jumbo`, `accessory`). *Graded* is the row's own `graded`
flag, the same truthiness the price slices use.

## Sets of another game

A non-Pokémon game's sets come from its own catalog (see the next section), slug
lower-cased: every run outside `[a-z0-9]` becomes one `-`, `-` trimmed from both
ends, twenty-four characters at most. A name that leaves no ASCII letter at all
(`拡張パック`) is slugged `s` plus the first eight hex digits of its FNV-1a 32 hash,
so two Japanese sets of one game draw two lines; only a row with no set name is
`unknown`, and that line is labelled `Unknown set`.

Only the **four games whose sellers hold the most cards** are cut by set at all;
every other game keeps its `game:`, `<game>:sealed` and `<game>:graded` lines.
Inside one of those four, only the **six sets with the most cards held** get a key
of their own; the rest of the game's sets share `<game>:set:other`, labelled
`Other sets`. Ties break on the slug, so the cut is the same on every request. Four
games and six sets keeps a seller with a scattergun collection to lines a screen can
actually show, and keeps the stored document inside its budget.

The slug is not the set's name, so the handler stores a `segmentLabels` map
(key → set name) next to `segmentsRevision` in the Firestore document. It is
merged over the stored map on every recompute, so a day frozen under an old cut
still answers with the label it was drawn with, and a set that dropped out of the
six keeps its name for as long as its frozen days carry it.

## How another game is priced

Every listing lives in the Pokémon database, and the join that names a blueprint
there answers with a Pokémon card of the same id. So the holdings query carries
the public `card_id` and each non-Pokémon game is priced out of **its own**
database (`game_db`, one pool per game): its `marketplace_search_candidates` rows
say which CardTrader blueprint, set and product type a held card is, and its
`cardtrader_sold_daily` says what that blueprint sold for. CardTrader blueprint
ids are unique across games, so every game's sold prices join one shared price
book.

At most **eight** games are priced this way — the ones the seller holds the most
cards in, biggest first. A game whose id the platform's own game table
(`domain/marketplace_game.rs`) does not know is called `unknown` and is never
priced, because `normalize_game` answers Pokémon for a name it cannot place and
reading the Pokémon catalog for a foreign card is exactly what must not happen;
same for an id that would collide with the key scheme's reserved words (`all`,
`game`). Every game is named by the table's id, so a listing written `one-piece`
or `One Piece` finds the `one_piece` database.

A game that is not priced — past the cap, or `unknown` — is treated like a game
whose database failed: its rows go through `apply_catalog_rows` with an empty
answer, so their blueprint id, set name and product type are cleared rather than
keeping what the Pokémon join matched. Every non-Pokémon row is therefore either
priced by its own game or held unpriced; nothing is priced, called sealed, or
given a set line from a Pokémon card.

A game whose database is not configured, has no catalog table, or answers with an
error is logged once with its id and its cards stay **held and unpriced**: their
blueprint id is cleared, so they count in `cardsHeld` and in their game's line at
0 rather than being priced by a colliding Pokémon blueprint. One broken game
never fails the series or another game.

What is *not* here: the other games' CardTrader **1-Day Ready stock** is still not
imported, so only what the seller lists themselves is priced and held.

## The stored document's budget

A Firestore document is capped at 1 MiB, and a segments day is a map of long keys,
so a collection spread over enough games and sets could outgrow it. Before the
write, `fit_segments_budget(days, 600_000)` estimates the stored size —
`key len + 1 + 27` bytes per entry, 16 bytes per day — and while the series is over
budget it drops keys from the **oldest** days first, in this order:

1. `<game>:set:*` keys, oldest day first;
2. then the non-Pokémon `<game>:sealed` / `<game>:graded` keys;
3. then the non-Pokémon `game:<id>` keys.

`pokemon:*`, `game:pokemon` and `all:*` keys are never dropped, so every Pokémon
era band and both cross-game cuts always survive; with a collection of only
Pokémon the estimate is far under budget and the series comes back untouched.
Whatever trimming happened is applied **before** the write and before the response
is built, so the days the client sees are exactly the days that were stored, and a
seller loses the oldest sets of the least-held games rather than the whole graph.
The budget is measured on the estimate, not the serialized document: 600 000 is
comfortably under 1 MiB (1 048 576) with the totals, labels and metadata beside it.

If the Firestore write itself fails, the handler logs it and still answers the days
it computed: a collection too large to store must not turn into a 500 that repeats
on every request. Every other error path of the recompute is unchanged.

## The era table

`BANDS` in `portfolio_segments.rs` is the only place the era split lives: id,
label, years, and the `era_for_code` names that fall in the band. Moving XY or
Black & White is a one-line change there. A unit test fails if `era_for_code` can
answer with a name no band lists, and everything unmatched (promos, subsets, an
unknown or empty set code) lands in `other`.

## What the days and the response carry

Every day gains one optional field, appended after the existing ones:

```json
{ "date": "2026-10-08", "cardsValuePkn": 25, "totalPkn": 125,
  "segments": { "game:pokemon": [25, 3, 3], "pokemon:era:sv": [5, 1, 1],
                "pokemon:era:vintage": [20, 2, 2] } }
```

Each entry is `[valuePkn, cardsPriced, cardsHeld]`. A segment with nothing held on
a day is left out; a day with no segment at all has no `segments` field. The
response gains `"segmentDefs"`, the ordered list the client draws. One game's block
comes before the next game's, Pokémon first and the others in id order:

1. `game:<id>` — that game's whole collection.
2. `all:sealed`, `all:graded` — once, before the per-game blocks.
3. per game, in the order the games were listed: Pokémon's eight era bands
   (group `era`) or that game's set lines (group `set`), `Other sets` last;
   then that game's `:sealed` and `:graded` (group `type`).

A game only appears when a day carries one of its keys, so a seller with no
Riftbound cards sees no Riftbound line. Each def is
`{ "key", "group", "label", "color" }`, plus `"game"` on another game's set and
type lines; a set line's label is the stored `segmentLabels` name when the map has
one, else the slug read back with spaces and capitalised words. A series without
segments answers `{ "ok": true, "days": [...] }` exactly as before, with no
`segmentDefs` key.

## Freezing, and when a day's segments can miss its total

The holdings query carries five more columns than the series needs (`game`,
`set_code`, `product_type`, `listed_sealed`, and the public `card_id` another
game's catalog is looked up by); the eight columns that make a row are unchanged,
and `marketplace_card_versions.card_id` is unique, so no row is duplicated.

**`cardsValuePkn` counts the other games' priced cards from now on.** A Pokémon
listing whose `card_id` matches a Riftbound card used to be priced by the Pokémon
blueprint the join answered with, or left unpriced; now its own game prices it.
Past days keep the value they were stored with until the backfill below raises them, so a
seller whose collection holds another game sees one step up — the day this ships, or the visit
that raises their past days when that backfill runs — and a flat line afterwards.
That is the intended change, not a re-pricing of history.

Past days keep their stored **totals** forever: the 1-DR table only knows today's
stock, so re-pricing yesterday would erase cards that have since sold. Segments are
frozen separately, under `SEGMENTS_REVISION` next to `seriesRevision` in the stored
document — bump it and the stored per-segment days are rebuilt while every user's
totals stay exactly as they are. `SERIES_REVISION` and `PRICE_BASIS` are unchanged,
so no history is thrown away.

A stored day therefore reuses its stored `segments` when the document is on the
current basis, series revision **and** segments revision. **A day whose totals are
frozen but which has no stored segments gets segments priced from today's holdings
under that frozen total** — for those days the segments need not add up to
`cardsValuePkn`. That is intended: rebuilding the totals of past days is what must
never happen.

## Other games on past days

Freezing a day is right for the cards it was valued with and wrong for the games that
only came to be priced later. `frozen_card_days` copies each past day unchanged, so
**every day stored before the deploy keeps a Pokémon-only total**: a seller holding
thousands of cards of a game whose prices began arriving on 2026-11-18 21:26 UTC (PR
#640) reads a graph that steps up on the first day those prices were counted, with every
day before it valuing only Pokémon. A later recompute draws that game's line on those
past days from **today's** holdings — a frozen day with no stored segments gets segments
priced from what is held now, under its frozen total — and leaves their totals exactly as
they were stored, so a past day comes to carry a valued `game:` line beside a total that
never absorbed it. The rule below repairs those days, once.

**Which days miss a game, and which games, is read off the document day by day.** A
day's own segments say what it was priced from, because every holding lands in exactly
one `game:` segment (`segment_keys`) and the rest of the keys are further cuts of those
same rows. `unpriced_frozen_days` therefore asks of each stored day, and never of the
calendar, and answers with the games that day owes:

* a day that names at least one `game:` line is judged **by its own lines and its total
  together, whatever revision its document carries**, and which games it is owed is decided
  by direction: with T the stored `cardsValuePkn`, P its `game:pokemon` line (0 when the day
  names none) and G the sum of its other `game:` lines worth more than 0.01, a day whose G
  is above 0.01 and whose T sits below P + G / 2 is owed **every other game whose line it
  stores**, valued ones as well as nought ones; otherwise it is owed only a game **whose own
  line it stores at nought**: `game:<g>` valued at 0.01 or less, while that game is worth
  more than 0.01 on that day today. Direction, not "the total differs from the lines": the
  size budget removes lines and never lowers a total, so a trimmed day's total can never sit
  below its Pokémon line plus half of its surviving valued lines — what the test can fire on
  is a day priced from Pokémon alone, its valued games' lines cut from today's holdings
  beside a total that never absorbed them. **A game the day does not name is never added at
  all**: a removed line's value is already inside that total, and adding its game again is a
  double-add that the marker then closes;
* a day that names **no** `game:` line is the only case the document decides, and the
  revision decides it: with no `segmentsRevision`, or one below the current
  `SEGMENTS_REVISION`, the days of that document were never cut by game at all and each
  one of them is due every game; on the current revision a segment-less day is not a
  candidate and is never raised.

The per-day rule does not read the revision for a day that names games because the
revision is no longer a single fact about the days beside it: a recompute that cannot
finish the backfill keeps the revision the *stored* days were written under while writing
days this very read cut, and marks nothing (below). A day's own lines and total, read
together, are the only things that still say what that day was priced from — and they say
it positively. What a day does not name is either a game nothing of was held or a line
that was taken away, and the rule stops at what the day can actually testify to.

That first case — a day that adds up yet prices one of the collection's games at nought —
is what a failed read leaves behind. Riftbound timed out, its cards were held unpriced,
and the pass wrote `game:riftbound: [0, …]` beside a Pokémon total that added up: a day
that looks complete and is not. Judging a day by whether its lines add up could not tell
*"nothing of that game was held"* from *"that game did not answer"*, and the marker then
closed the wrong history; a game valued at nought while the collection holds it says which
of the two it was. The sum still cannot say *which games to add* — which is why the lines
name them, and the total only decides which of the named games a day is owed: one that sits
below its Pokémon line plus half of its valued lines owes every other game whose line it
stores, while a missing line is no invitation to add every game there is.

**Once, on the frozen map, before the series is built.**
`add_other_games_to_frozen_days` runs in `compute_history_series`, which `recompute_series` and
the job both call, between `frozen_card_days` and `build_daily_series_with_segments`, over those
candidates only, **game by game**: a day gains `value_holdings_on(that game's holdings, book,
day)` for each game it is owed — each value added to `cardsValuePkn` with the same rounding the
series uses, each quantity added to `cardsPriced`. It is per game and not one flat list because
the verdict names exactly the games each day is owed — every one of them when the day's total
cannot explain its valued lines, the nought ones alone otherwise — and a day's own total still
cannot say which games to add by itself: that is how a degraded read's nought became permanent.
`cardsHeld` and `cardsMove` stay exactly as stored: the holdings query has no game filter, so the
day already counted those rows as held while pricing none of them, and a card that has since sold
was still held on a day it is being valued for. `totalPkn` is derived from the raised value as
always. A day nothing was added to is left byte-for-byte as it was stored. A day whose stored
`cardsHeld` did not count the other games can come out with a priced count above it: the written
row carries the sum, and the *next* read trims that count back at `cardsHeld` the way
`compact_day` always trims it — the count is what gets capped, the value is not.

**A recompute that cannot finish the backfill leaves the evidence alone**
(`Backfill::keep`, `keep_stored_days`, `stored_segments_revision`). Two histories
ended wrong *and* marked on such a visit, and both came from the same thing: a read that
priced one game and not the other rewriting what the stored document said about its days.

* A day whose `game:` lines the size budget had trimmed is not a day that priced every
  game — but the degraded read re-cut its segments from **today's** holdings under its
  frozen total, so the lines added up again, the day read as complete and the marker
  closed a day that had lost a game to the budget.
* A day that stored no `game:` line under an older `SEGMENTS_REVISION` is a day the
  revision says is owed every game — but the degraded read stored those days beside
  nought-valued lines of its own and the **current** revision over all of it, and the
  next read judged them by the numbers of a pass it never ran.

So a recompute that starts from an unmarked stored document and does not complete the
backfill writes **every frozen day back exactly as it was stored**: the same totals, the
same `segments` object or none, nothing rebuilt and nothing trimmed, and it keeps the
`segmentsRevision` those days were written under. `fit_segments_budget` does not run on
that write at all — the evidence it throws away is the evidence this rule exists to keep —
so a document that then outgrows Firestore is the existing *computed but not stored* path,
and the series stays as due as it was. A recompute that starts from **no** document has no
evidence to keep and trims as it always did; what its oldest days then lose is in the
limits below. Only today's row, any day the series starts later
than the document's, the labels of today's segments and `updatedAt` are this read's own.
No marker is written, so the next ordinary recompute reads the same evidence and finishes
the job. A recompute of a document that already carries the marker keeps working exactly
as it always did: its days were judged once, by a read that completed.

**Complete or nothing.** A game that did not answer says nothing about what a past day
held, and the recompute that raises days is the one that earns the marker over them, so
`price_other_games` reports each game it was
asked about and `GamesReport::complete` decides whether the read may touch history at
all. A game is **priced** when both of its queries ran — an empty sold book is an answer,
and those cards are simply worth nothing. It is **not priceable by design** when nothing
resolves a database for it, when its database has no `cardtrader_sold_daily` — nine games
really have no sold medians on this platform, and no later read changes that — or when it
is past `OTHER_GAME_MAX` and was never asked. A database with no
`marketplace_search_candidates` is deliberately **not** in that group, whatever that table
is called upstream: every game the platform ingests has a catalog, so one that is missing
is a database that is empty or still being restored, and it holds the backfill and the
marker back the way a failed query does. Nothing forces a refresh any more, so a verdict
that keeps failing costs that seller only the games those days never got — and a document
marked over a game whose catalog arrives next week is wrong for good.
Each of the two absences is decided by its own table's probe (`select to_regclass(…)`, run
after the query that needs it failed, never read out of an error message), and the two
tables give different verdicts: `GameTable::Sold` absent is *no prices*, `GameTable::Catalog`
absent is *no blueprint ids*. A **probe that itself fails answers nothing** and keeps the
failure a failure: an unreachable database is not a table that is missing, and on the sold
table that is the whole difference between a read that is retried and a game priced at
nought forever. None of the by-design verdicts holds the marker back. It **failed** when
its read timed out (`OTHER_GAME_TIMEOUT`), its connection or query errored, or its
database had no catalog to read from, and one failure is enough:
that recompute raises no day, marks nothing, and writes its stored days as they were
stored (above), so a later visit does the work.

**One sentence decides the marker** (`games_coverage_marker`): it is written only by a
recompute that priced every game the seller holds without a transient failure, or one that
started from a stored document which already carries it and is on the current basis and
series revision. A recompute that starts from no document at all, or from another basis or
series revision — a full rebuild, which throws the stored days away and values the
collection from today's stock — is therefore marked only when it is complete: what it
stores prices one game at nought because that game did not answer, which is the very thing
the marker promises the days beside it do not. Nothing else writes it, so an unmarked
current document is exactly a series whose days have not been judged — which is what keeps
it worth another look. A seller whose collection holds no other game is marked by the first
recompute that runs: there was no game for that read to fail.

**Nothing is forced.** `history_plan`, `stored_is_fresh` and `stored_is_current` answer as
they did before this section existed: a fresh stored series is served fresh, a current
stale one is served at once and recomputed behind the response, and anything else is
computed before the answer. An unmarked document gets no exception, because the first recompute
this plan asks for is the one the backfill runs on, for a seller the switch names — sold prices
arrive once a day, and the ordinary visit that pays for one is the one that finishes the
series — while a forced refresh would run a behind-response recompute on *every* visit of a
collection whose game database keeps failing, which is the one case in which it can never
finish. Those refreshes are bounded as they always were: one per uid in flight, so a request
that finds its uid already refreshing is simply served its stored days.

**A guarded write, for the documents that are still being repaired.** Two recomputes of
one unmarked document are not equal: one priced every game and stores the raised days
with the marker, the other failed on a game and stores them unraised without it. A
whole-document write is last-writer-wins, so the degraded one arriving second would put
back games the seller had already been given — and would do it to a document with a
fresher `updatedAt`, which is what keeps anyone from looking again. So a recompute that
started from a stored, unmarked document writes through a transaction that re-reads the
document and commits only while Firestore's own `updateTime` is the one that was read
with it; when it moved, nothing is written and the computed days still answer the
request. The comparison is to the millisecond — the guard carries the read update time as
`updated_at_ms` — so two recomputes that commit inside the same millisecond compare equal
and both write. A marked source, or no source at all, replaces the document outright as it
always did. The update time travels *beside* the JSON, in `StoredHistory`, and is never
written into the document.

**Why the revision stayed 4.** A `SERIES_REVISION` bump throws away every user's stored
totals and rebuilds history from today's stock — the one thing this must not do, since
the days being repaired hold the right Pokémon totals already. The repair adds the
missing games to those totals and nothing else, on the same basis, so the marker records
it instead of a new revision. `SEGMENTS_REVISION` stays 3 for the same reason.

**What the backfill cannot know.** It adds a game's *last sold* price as of today,
carried back to the day the way the Pokémon series carries its own prices back; the
price that card sold for on 2026-10-14 is not recoverable. A card that has left the
collection prices nothing, a game whose catalog names no blueprint prices nothing, and a
slice that never sold leaves its days untouched. The stored `segments` of past days are
not re-derived — they stay stored, or stay missing and are drawn from today's holdings
under the frozen total, as the section above describes. And a document of another basis
or revision is not repaired at all: the ordinary rebuild replaces it.

**What the day rule cannot see, stated as limits.** It reads a day's own lines, so a day
whose lines were *removed* keeps whatever the removal looks like:

* **A day whose `game:` lines the size budget trimmed is left as it is.** Its total stays
  what it was and its split no longer explains it — but the budget removes a line and never
  lowers a total, so a trimmed day's total can never sit below its Pokémon line plus half
  of its surviving valued lines: it never fires the direction test, and the rule adds
  nothing to it. The safe side of that choice is the one that never inflates a total. The
  trimmed day's value is the one thing it still gets right: the budget removes a line and
  leaves the value it carried inside the total, so what such a day under-reports is its
  per-game split, never the price the seller is shown. Trimming comes from any rebuild — the
  degraded write keeps the lines it read, but a recompute that starts from **no** document
  trims as it always did — and so a Pokémon-only day whose other-game lines were trimmed
  before this change shipped is left as it is.
* **A day whose other games are small beside a change in its Pokémon holdings can miss the
  rule and stay as it is.** The test reads the day's `game:pokemon` line as today's cut —
  those segments were drawn from today's holdings — so a seller whose Pokémon value moved
  since that day can hold a total that sits above today's Pokémon line plus half of a small
  valued line, and the day is left exactly as it was.
* **A day that stores no `game:` line under the current `SEGMENTS_REVISION` is not a
  candidate**, and is read the same way as a day that priced everything it names: as a day
  that priced everything it holds. A Pokémon-only day of that shape therefore reads as
  complete. The only other fact the document has is its marker — and a marker says that
  every game was judged somewhere in the series, never which game is inside which day's
  total.
* **A raised day keeps the `game:` lines it was stored with** when its document is on the
  current segments revision: the backfill raises `cardsValuePkn` and `cardsPriced` and
  leaves the split beside them. Such a day's total then counts a game whose own line still
  says nought — the value the seller is shown is right, that day's per-game split is stale.
  The marker landing in the same write is what keeps the game from being added twice.

The rule judges a day by its own segments, so it can only tell what a day *did* price
from what it says it priced — and a degraded read is honest about that, because the game
it could not price is the one line it leaves at nought. What the day cannot say is
whether nought was the truth or a verdict it never got: the rule answers that from the
collection as it stands on this request, which is why it adds a game only when that game
is worth something today. A day whose Riftbound line is nought because the seller sold
their last Riftbound card before it is never worth more than nought, so nothing is added
to it and the marker closes it rightly.

**`PORTFOLIO_GAMES_BACKFILL` is the off switch.** It is read once from the process environment
when `DomainState` is built (`GamesBackfill::from_process_env`, asked per seller through
`DomainState::games_backfill_enabled`) and never re-read. It takes three forms, read exactly as
written: `on` runs the backfill for every seller, `off` for nobody, and `only:<uid>,<uid>` for
the sellers it names, at most twenty of them. Nothing is trimmed or otherwise tidied, so a value
that only looks like one of them — a space or a newline on either end — is none of them and is
refused. An absent setting, or one that is empty, is the off default, said nothing about. A list
of more than twenty ids, or one entry that is empty, longer than
128 characters or holds a character outside `A-Z a-z 0-9 _ -`, refuses the whole setting rather
than part of it, and so does any other text. The process logs
that the setting was refused and which rule it broke, never the text it was given, and no user id
of the list is ever logged or repeated in an error: `Debug` of the setting prints its form and
how many ids it names. The decision is made in one place, `compute_history_series`, which
turns it into a `Backfill` plan — raise, keep, mark, guard — so that no rule below asks the
switch for itself.

**Off is the write that existed before the backfill did**: no day raised, no marker written, no
day kept back from the rebuild, `fit_segments_budget` applied, the current `SEGMENTS_REVISION`
stored beside the days and the document replaced outright rather than written under the guard.
The one thing off cannot take back is a document the backfill already raised. Its days are the
raised ones, they stay the raised ones through every recompute that follows — complete or
degraded — and its marker and its record are both carried forward. Throwing the switch back off
is not an undo, and a seller taken off the `only:` list is the same case.

**`gamesBackfill` is the way back, stored in the document**:

```
"gamesBackfill": { "at": "<ISO time of the write>",
                   "days": { "<date>": [<old cardsValuePkn>, <old cardsPriced>] } }
```

It names exactly the days that write raised and no others. A raise that changed no day has no
record of its own to store, and the record the document came with is carried forward in its
place. Every later recompute carries it forward unchanged, whichever way the switch sits; it
is dropped only when the document is rebuilt for another basis or series revision, which is the
one write that drops the days it is about. The history route never answers with it: a response
carries the days, their segments and the definitions, and the record stays server-side.
`fit_segments_budget` neither counts nor trims it. The size gate below measures the record
together with the rest of the document. At four hundred days that record costs about 11 KiB — a
field name, the moment of the write, and 27 bytes per day it names — against the 1 MiB Firestore
takes.

**A raise is given up rather than refused by Firestore** (`firestore_document_bytes`,
`GAMES_BACKFILL_MAX_BYTES`). `firestore_document_bytes` counts a document the way Firestore
publishes that it counts one: a string is its UTF-8 bytes plus one, a number is eight, a boolean
or a null is one, a map or an array is the sum of its parts, a field name is its bytes plus one,
and thirty-two more for the document and its name. `compute_history_series` builds the document
*with* its record, measures that, and past 900,000 bytes it raises nothing at all for that seller
— no day, no marker, no record — and writes its stored days back exactly as they were stored,
which is the write a recompute that could not finish the backfill already makes. One line is
logged, without the uid, and the give-up is the plan's own outcome rather than a completed
repair (`Backfill::oversize`), so it is told apart from one in the write that follows it; the
next seller's document is measured on its own bytes.

**`undo_games_backfill` is the rule that moves a value, and nothing but its tests calls it.** It
is pure over one document: every day the record names resumes the `cardsValuePkn` and
`cardsPriced` it was stored with before it was raised, the `totalPkn` derived from those moves
with them, and the marker and the record itself go. A day the record does not name is left
exactly as it is, and a document carrying no record is returned unchanged. It is kept as a rule
over the stored document rather than as a route so that the switch can never be what quietly
rewrites a seller's history: an operator who wants one series back the way it was applies this
rule to that one document.

**`job portfolio-backfill-check --limit=<n>` is the read-only count of all this.** It walks the
collection one page at a time, ordered by document name, and for every document the backfill has
not already reached it reads that seller's card book and runs the very rule above on it with the
backfill switched on, then prints one JSON line of counts. A page of 25 costs 25 Firestore reads
and the collection's total one read per started thousand of it, so that total is an aggregation
query and not a walk; `--limit` caps the documents read, is required, and is refused above 5,000.
It cannot write: the only Firestore handle it holds offers a count and a page, the state the rule
runs on has no service account so `state.firestore()` is an error on it, and every connection it
can reach refuses writes. That is why it needs three environment values or it refuses to start:
`PGOPTIONS` carrying `-c default_transaction_read_only=on` — sqlx reads that variable for every
connection whose options come from a url, so it reaches the game databases too — `RUST_LOG`
exactly `off`, because the binary installs a subscriber for every job and a database error
printed through it can carry a card id, and `MARKETPLACE_DATABASE_URL`, the one value every
game's own database url is derived from. Its counts say what a backfill would change: documents
read, already marked, unmarked and current, another basis or revision, unreadable, recomputes
complete, held back by a game that did not answer, with no card book, not raised for size, past
days judged and raised, the days a rule that raises only games stored at nought would skip, and
four counts that must be nought — `pokemon_only_days_left`, `unexplained_changes`,
`lowered_days`, `missing_days` — any one of which is printed and then exits non-zero. Nothing it
prints names a seller, a document path, a card, an amount or a date.

## Custom collections

A seller names lists of cards — a wishlist, a tournament bound, "what I would buy
back" — and sees each one valued per day as if they had held it all along. Storage
and maths live in `domain/portfolio_collections.rs`, the HTTP hop and the catalog
reads in `handlers/portfolio_collections.rs`.

```
GET  /api/marketplace-portfolio-collections
POST /api/marketplace-portfolio-collections?action=save    { "id"?, "name", "items": [...] }
POST /api/marketplace-portfolio-collections?action=delete  { "id" }
```

All three answer one body — the lists with each card priced as of the last day of
its series, `segmentDefs` in creation order, and `days` — and a `POST` answers it
*after* its write, so a save returns the list as it now is. `saved` names the id a
save wrote and is absent otherwise. `OPTIONS` and any other method are answered as
the history route answers them; the body of every answer is `private, no-store`,
which is what makes one read safe to answer from.

The lists are **Firestore only** (`portfolio_collections`, one document per list:
`uid`, `name`, `items`, `createdAt`, `updatedAt`) — no table, no migration, because
nothing here is a fact about the market. Limits are what one seller's browser can be
trusted with: 20 lists, 300 items per list, quantity ≤999, name ≤40 characters, all
four echoed in `limits`. A write's `id` is a list this seller already has or the read
of it is a 404, a name another of their lists carries is a 409, a missing name or an
over-budget list is a 400 that says which limit it hit, and an item whose `cardId` is
not a positive integer or whose quantity is out of range is a 400 naming its index.
The read asks for more documents than it answers — 64, because a write's check has to
count every list it would overwrite or evict — and the answer then values and names
only the 20 oldest of what it got: pricing a seller's whole stored history on every
request is not a thing this route does, and what falls past the ceiling is the newest,
never a hole in the middle.
A `cardId` is canonicalised before anything else reads it: the leading zeros come
off, so `0012` is stored, answered, merged and looked up as `12` rather than
becoming two lines of one card that each price. The read of a stored list merges by
the same rule a write uses: a document written before some rule existed still
answers one line per slice, with the copies added.
Every document a listing query hands back then passes the same check a read-by-id
applies — its `uid` is a string equal to the uid the token verified — on all three
paths that read a listing (the `GET`, a save's read of this seller's lists, and a
delete's). The `where_eq` is a request the store answers however its index likes, and
a document that slipped into the answer would otherwise be drawn as this seller's
list, counted against their cap, refused a name for colliding with it, and priced out
of their market reads. What fails is left out and the query logs it once, because a
store answering what it was not asked for is not something the seller can act on.
`?action=` outside those two writes is a 400 too: there is no third verb. An unknown
id and someone else's id answer byte-identically, so no read of the store can tell a
list that exists from one that does not. A name the store reserves for its own
markers — `__` on both ends, as `__namespace__` is spelled — is refused by that same
404 out of the id shape, before the store is asked about it at all.

A write's body is read strictly: JSON that cannot be parsed, or that parses to
anything but an object, is the 400 the rest of this API answers unreadable input with
— `Invalid JSON request body.`, no `code` — because `{"name":` is not a save that
forgot its name and a body of garbage is not a delete of a list that does not exist.
An absent body is not malformed input: it is the empty object, which each write then
refuses for what it actually is. Every answer of the route, refusals included, is
`private, no-store`.

The same strictness runs one level down, at the *type* of each field: a field a body
sends in another type than this route stores is refused instead of coerced, because a
coercion silently changes what the seller asked for. `game`, `condition`, `language`,
`name` and `setName` must be strings; `reverse`, `firstEdition` and `graded` booleans;
`cardId` digits in a string or a whole non-negative number; `items` a list; and the
save's `id` a string — `{"id": {}}` is a 400, never the create that would leave a
second list where the seller meant to replace one. `{"graded": "true"}` is refused
rather than stored as `false`, and `{"game": ["riftbound"]}` rather than as the game
nobody named. Absent and JSON null stay the documented defaults, and `quantity` keeps
the value rules it has always had. A card's refusal is `collection_item_invalid`
naming its position and its field; a name that is not text is the refusal a missing
name already gave. A *stored* document is still read leniently, so a line written under
an older or a wider rule keeps drawing, with one exception: a stored `game` that is not
text names no game the platform knows, so that card reads as `unknown` — held and
unpriced — instead of Pokémon, whose catalog a card id of the same number would be
looked up in.

**A write is one Firestore transaction.** Its reads — the document being replaced
and every other list of this seller — its checks (ownership, the name, the cap) and
its write commit together, so two saves that would each be legal alone cannot both
land: whichever commits second either reads the other's document or has its commit
aborted for having read a collection that has since moved, and retries from its
reads. That is also why a replace cannot bring back a list someone deleted in
between: the read that proved it existed belongs to the transaction that is aborted,
so the retry reads nothing and answers 404. The answer of a committed save is that
same read with the write applied in memory — never a second listing read after the
commit — so a store that fails one call later cannot turn a write that did happen
into an error the client would retry.

`priceBasis` is `"ct-last-sold"`, the same as `SERIES_REVISION`'s basis: the last
CardTrader sold median of the exact slice, carried forward, with the 20× outlier
filter already applied by the book. Nothing is computed twice. A collection's items
become holdings rows with an empty `since`, and `value_holdings_on` prices them out
of the one sold query the request makes. Which blueprint a `cardId` is gets resolved
**server-side only** — Pokémon through `marketplace_card_versions`, every other game
through its own catalog and its own sold book — so a client cannot name a blueprint
and price its graph off a card it does not hold, and a Riftbound card whose public
id collides with a pricey Pokémon one still answers its own game's price.

An item's facets are keys into that book, so they are stored as the book is filed.
Condition is answered and stored as one of the five the listing forms and the sold
rows use — `NM`, `SP`, `MP`, `PL`, `Poor` — and the spellings `condition_key` already
understands map onto them, so `Near Mint`, `nm`, `NM`, `mint` are one slice and
`poor`, `PO`, `damaged`, `Poor` one more. The slice key still goes through
`condition_key`, so the stored name and the sold row reach the same slice either way.
Language is answered as the code the sold rows carry: `English`, `english`, `en` and
`EN` are the one `EN` slice, `ja` and `Japanese` the one `JP`, `zh-tw` the one `ZHT`.
A `game` may be written as its id or the display name the marketplace uses. Absent
means `NM` / `EN`, Pokémon.

The two vocabularies are closed: a `condition` outside those five, a `language` that
does not come back as the two or three ASCII letters of a code, and either written
past 24 characters — counted before anything is normalised — is a
`collection_item_invalid` that names the card and the facet, because such a slice has
no sales to carry a series and a save that quietly stored it would draw a line that
can only ever read zero. The language rule is the *shape* of a code, not membership in
`normalize_language`'s own list of fourteen: the seller's picker offers `TH` and `VI`
and the sold writer files a Thai or Vietnamese listing under exactly those codes, so a
vocabulary closed to the normalizer's list would refuse a card the marketplace prices
and lock a list that already stored one out of ever being saved again. A `game` the
platform's own game table does not list is a 400 on the save for the same reason: it
has no database to price from. A list that stored
any of these before the rule existed keeps the line — held at nothing, and with a game
no longer listed the row reads as `unknown`, so it is never looked up in the Pokémon
tables by a card id that only looks alike.

**The series is not stored.** It is a question about a list, not a fact: the day a
card last sold changes under it, the seller renames or re-orders the list, and a
stored answer would need a revision bump and a rebuild per collection. So a read
walks the days itself, from the earliest priced day of any of its slices (never more
than the 400 days the main graph draws) to today; a card whose slice has never sold
counts as held, not priced, and shows no `pricePkn`. With no price anywhere in the
book the series is today alone. An empty collection keeps its `segmentDefs` entry and
appears in no day's `segments`, exactly as an empty era does.

**A price read that did not happen is reported, not drawn.** The market is down, the
query ran out its window or there is no read model at all: the answer is still a 200 with
the seller's own lists — those are Firestore data, and an outage is no reason to tell
someone their collection is gone — but it draws no series and carries
`"seriesError": "prices_unavailable"`. A line drawn beneath cards this request never
priced would be read as the seller's worth having collapsed to zero, and a client that
keeps the last good graph is the correct response to a market it cannot see. `days: []`
*without* that key still means what it always meant: nothing is held.

Half a market is not a market. When one game answered its sales and the Pokémon did not,
the rows that came back are dropped rather than used: the book prices a Riftbound card
from a Riftbound sale and a Pokémon card from nothing, which is the same collapsed line
in one colour instead of the whole list. So `seriesError` and `pricePkn` are mutually
exclusive — with the key present every card of every game answers unpriced, whatever the
request did manage to read. The same answer covers the maths dying rather than the read:
the series is computed on the blocking pool, and a task that goes down there after the
write committed would otherwise turn a save that *did* happen into a 500 the client
retries into a duplicate. It is logged, and the lists are answered without prices.

**Each game answers, is never priced here, or failed.** "Held and unpriced" for a card of
another game covers two very different facts, so the read of those games reports one of
three verdicts per game. *Priced* — its catalog and its sold medians answered; zero sold
rows is still an answer, since a card nobody traded is the market working rather than a
market missing. *Not priceable by design* — this platform never reads that game: it has no
database configured, its database has no card catalog or no sold prices table, or the
seller holds more than eight games and that game fell past the cap. *Failed* — a read that
was asked and did not answer: out of its window, its connection or its query at fault, its
task cancelled. A task that died of a *panic* answers no verdict at all: the panic is
raised again in the caller, on both routes, because it is a bug here rather than a market
condition, and a day stored from a book that quietly lost a game would be remembered as one
that covered it. A missing table is judged by asking the database for it
(`to_regclass`), never by reading an error's text — that text belongs to libpq, and a
probe nobody could answer leaves the table in place rather than pronouncing the game
unpriceable for good. Only a **failed** game makes the answer the prices-unavailable one; a
game this platform never prices does not, or every Riftbound list on a Pokémon-only
platform would draw no line. The history route keeps drawing what it drew and ignores the
verdicts for now.

**What the reads may cost.** The two Pokémon queries of one request share a single
eight-second deadline; the other games are asked **beside them**, never between them, each
inside its own four-second window, so a seller who collects several games waits on their
slowest card server rather than on all of them and the whole market read costs at most
those eight seconds. A game that runs out keeps its cards held and unpriced,
its rows losing the blueprint the Pokémon join matched on their card ids. The day-by-day
maths — every list against every day of the window, at the full allowance of 20 lists and
300 cards — runs on the blocking pool, and a slice key, being a fact about a row rather
than about a day, is built once per collection instead of once per day.

That arithmetic is what no query timeout bounds, so it has bounds of its own: at most
**four** valuations run at a time process-wide and **one per seller**, and one has **twelve
seconds** from the slot it took to the body it answered with — its market reads and its
arithmetic together, not the arithmetic alone. The slot and the seller's one-in-flight are
therefore taken **before the first read**: a valuation that finds none free does not queue and
does not query, it returns the prices-unavailable answer in the same poll, rather than spending
eight seconds of someone else's database on a result it was never going to use and then
discovering it had no room for the maths. A seller who reloads while their own collection is
being priced is answered the same way: the second read would price the same rows and take a
slot from the four someone else was waiting for. Standing behind such
a line is what a client stopped waiting for anyway. The slot is held until the arithmetic
itself ends, so a valuation that runs past its twelve seconds gives up on the request without
handing its slot to the next one, which would turn a slow computation into as many concurrent
copies of itself as there are reloads. A deadline that fires during the market reads hands the
slot to those reads instead of returning it with the call: a dropped task handle only detaches
a task, the runtime destroys each read future the next time it polls it, and until it has done
that for the last of them the rows those reads were inside are still being read on this
seller's behalf. So the slot and the seller's claim come back when the last reader is destroyed
rather than when the twelve seconds are up — which is the same rule as the arithmetic, reached
from the other half of the valuation, and the reason a request that was cut off does not lock
its seller out of the next one. What no abort reaches is the database: a query already sent is
not stopped by the application ceasing to wait for it, it runs to its end there, and the pooled
connection it holds is given back when the driver has cleaned up. That is the seventh limit
below. The seller's claim travels with the slot, so a valuation refused a slot, refused by its
own in-flight one, or cut off while it was reading the market gives that seller back once its
readers are gone and does not lock them out of the next request. Cut off while it was computing
is the other half of that sentence, and the sixth limit below names it: the claim goes back only
when the computation really ends, so that
seller's next request — and, while four such computations hold the four slots, up to three
other sellers' — answer prices-unavailable until it does. The ceiling is a bound on the *work*,
not on the input a read accepts: a stored document that holds more than 300 cards — one
written before the write cap, or made by hand — is cut at 300 after the merge, because every
number here is sized for that — and what a save then makes of the cards the answer never
showed is the fourth of the limits below.

What still grows with the data is the sold read itself. It has **no lower date bound**: it
is the same query the main graph runs (`SOLD_BY_BLUEPRINT_SQL`), every historical sold day
and every facet of each requested blueprint, and the 400-day limit is on the *output*, not
on the rows read. Trimming it to the window would need a different query from the one the
rest of the platform prices from, so it stays; it is the remaining cost of this route that
rises with the sold history rather than with what a seller holds.

**Seven limits stay, knowingly.** The first is in the client these writes inherited: it
retries a commit the transport lost or that came back retryable, and reruns the whole
transaction on a conflict, but it never asks whether a write whose acknowledgement went
missing had landed. A save Firestore stored and could not answer — or answered with a body
this side cannot decode — still reaches the seller as a 500, and the retry that follows
reads its own work back as `collection_name_taken` on a create or 404 on a delete. Nothing
here reconciles a committed outcome; `pokoin-rust/crates/accounts/src/firestore.rs`
retries, and the ambiguity is its own, older than this route.

The second is the listing read's ceiling. A query answers at most `READ_LIMIT` — 64 —
documents in Firestore's document-id order, and only *that* subset is sorted by creation
time, so a seller holding more than 64 lists has documents this route never sees: the
global name check cannot compare a name it was not shown, and the oldest-20 answer can omit
the oldest list. No save can build that state — the write cap is 20 — but a store written
under an older, looser rule, or written by hand, holds it.

The third is outside this handler. Production refuses a body before authentication and
before the accounts router ever runs: unreadable JSON as 400 `Invalid JSON request body.`,
more than `JSON_LIMIT_BYTES` (10 MB) as 413 `Request body too large.`, from
`pokoin-rust/apps/api/src/body_validation.rs`; and
`pokoin-rust/crates/api-common/src/security.rs` answers the `OPTIONS` preflight as 204 with
the CORS headers. Neither carries
`Cache-Control`, because neither response passes `collections_error`, and a structurally
invalid query value escapes the same way. Every answer this route itself gives, refusals
and the unsupported-method fallback included, is `private, no-store`; the accounts-router
tests can only speak for that half, since they mount this router alone and not the
production stack that wraps it.

The fourth is that cut reaching the write. A document holding more cards than the 300 this
route can write — one written before the cap, or made by hand — is answered as its first
300, and the answer says nothing about the rest. A save writes the whole document from what
the browser sent, so whoever opens such a list, changes one quantity, and saves loses every
card the answer never showed, permanently: the retry sends the same 300. A save of the
*complete* list is refused by that same 300, which is why this state is only ever a legacy
or a hand-made document and never one a client of this route built.

The fifth is a write that landed and an answer that did not. The games are priced before
the arithmetic this route bounds, and a game read that dies is re-raised in the request task
the way `origin/main` re-raised it, so `pokoin-rust/crates/api-common/src/panic.rs` answers
500 `{"error":"Internal server error."}` — although the transaction had already committed
and the list really is stored. A create retried against it then reads back as
`collection_name_taken`, and a delete can be stored in the same way before the pricing of
the lists it left behind fails. This is the price of not swallowing a panic, and it is not
the first limit over again: there the acknowledgement went missing, here it was received and
the answer that came after it is what broke.

The sixth is a valuation whose arithmetic outlives its deadline. The twelve seconds end the
request, not the computation: the slot and this seller's claim travel into the blocking task
and come back with it, so a seller who reloads while a computation of their own that nobody
is waiting for is still running is answered prices-unavailable, and while four such
computations overlap so is everyone else who asks. Nothing configures a maximum for that
time, and nothing leaks in it — every one of those computations ends — but how long one takes
is set by the size of the sold book it was handed, which is the paragraph above this list
about the read having no lower date bound, not by a bound of its own.

The seventh is what an end of waiting is not. The application stops waiting for a read and the
runtime destroys the future that was waiting; a query that had already been sent is not
un-sent by that, it runs to its end in the server that took it, and the connection it was
carried on returns to the pool when the driver has cleaned up rather than when the request was
answered. This route sets no statement timeout to cut the server-side half short: the eight and
four seconds and the twelve are deadlines the application holds itself to, and the rows a game
database is on its way back with are rows it will send whoever stopped asking. What that costs
is a connection and that server's time, for as long as one query of that game takes, and it is
paid whether the request that started it is still waiting or not.
