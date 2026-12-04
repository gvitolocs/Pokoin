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
Past days keep the value they were stored with, so a seller whose collection holds
another game sees one step up on the day this ships and a flat line afterwards.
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
