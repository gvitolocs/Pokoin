import assert from 'node:assert/strict';
import fs from 'node:fs';
import test from 'node:test';

const page = fs.readFileSync(new URL('./Card.jsx', import.meta.url), 'utf8');

// The band is the desk's Best Deal now: one strip, label line then price,
// seller line and chips. Every Best Deal assertion slices this far.
const BAND = '<h2 class="shop-label band-title">Best Deal</h2>';

test('desk theme transition is a direct color fade, not a class reset', () => {
  assert.match(page, /const pageTheme = createMemo\(\(\) => deskTheme\(themeCard\(\)\)\)/);
  assert.match(page, /rarityDeskVars\(kind\) \|\| deskThemeVars\(pageTheme\(\)\)/);
  assert.match(page, /root\.classList\.toggle\('desk-rainbow', kind === 'rainbow'\)/);
  // Between cards the tint stays; only leaving the desk clears it.
  const themeEffect = page.slice(page.indexOf('// Desk tint on <html>'), page.indexOf('// Derived desk view.'));
  assert.ok(themeEffect.length > 0);
  assert.doesNotMatch(themeEffect, /classList\.remove\('desk-tinted'\)/);
});

test('desk title, set and artist drag their own bundles without starting a tile drag', () => {
  assert.match(page, /class="species-drag"/);
  assert.match(page, /kind: 'species'/);
  assert.match(page, /kind: 'expansion'/);
  assert.match(page, /kind: 'artist'/);
  assert.match(page, /event\.stopPropagation\(\)/);
  // The drag ghost image is warm before the browser asks for it.
  assert.match(page, /onPointerDown=\{\(\) => preloadDragImage\(setLogo\(\)\)\}/);
  assert.match(page, /onPointerDown=\{\(\) => preloadDragImage\(artistCover\(\)\)\}/);
});

test('a desk not painted from a peek shows the stored copy and merges the revalidated page', () => {
  assert.match(page, /fresh: Boolean\(cached\),\n\s+onUpdate: showCard,/);
  assert.match(page, /fetchVersionSet\(cardId, \{ onUpdate: showVersionSet \}\)\.then\(showVersionSet\)/);
  // The mount read is a forced re-read, and `maxAgeMs` is how recent a warm the
  // desk adopts instead of sending one (CARD-01 P2: two minutes, so the neighbour
  // the desk just warmed answers without a `=_` request).
  assert.match(page, /fetchListings\(cardId, \{ fresh: true, maxAgeMs \}\)/);
  assert.match(page, /const PREFETCH_FRESH_MS = 120_000;/);
  assert.match(page, /maxAgeMs = 0/);
  assert.match(page, /refreshListings\(listingsSeq, PREFETCH_FRESH_MS\)/);
  assert.match(page, /includeOffers: false/);
});

test('the desk language list follows the printing nationality', () => {
  assert.match(page, /languagesForNationality/);
  // The chips are what the printing can be listed in plus what is listed here:
  // the language the desk opens on is picked from the chips, never added to them.
  assert.match(page, /const shownLang = createMemo\(\(\) => \{\n\s*const row = card\(\);\n\s*return deskLanguageChoice\(\{/);
  assert.match(page, /const allDealLangs = createMemo\(\(\) => \{\n\s*const row = card\(\);\n\s*return deskLanguageChips\(\{/);
  assert.match(page, /data: listedLangData\(\)/);
  assert.doesNotMatch(page, /\[\.\.\.listedDealLangs\(\), shownLang/);
});

test('the desk asks its languages of the game it shows, not of Pokémon alone', () => {
  assert.match(page, /return deskLanguageChoice\(\{\n\s*game: deskGame,/);
  assert.match(page, /return deskLanguageChips\(\{\n\s*game: deskGame,/);
});

test('the gold sparkles swap the desk scan to the verified reverse holo and back', () => {
  assert.match(page, /const reverseScan = createMemo\(\(\) => reverseScanUrl\(card\(\)\)\)/);
  // The toggle is keyed by card id: the next desk opens on its regular scan.
  assert.match(page, /reverseFor\(\) === String\(card\(\)\.id\)/);
  assert.match(page, /const heroArt = createMemo\(\(\) => \(reverseOn\(\) \? reverseScan\(\) : art\(\)\)\)/);
  assert.match(page, /<DeskArtFrame\n\s+card=\{card\(\)\}\n\s+art=\{heroArt\(\)\}/);
  // Shown only for printings that have one, next to the expansion marks.
  const row = page.slice(page.indexOf('class="version-shortcuts"'), page.indexOf("'more-versions-ico'"));
  // More versions is a circled plus at the end of that same row, not a text pill under it.
  const more = page.slice(page.indexOf("'more-versions-ico'"), page.indexOf("'more-versions-ico'") + 700);
  assert.match(more, /aria-label="More versions"/);
  assert.match(more, /<circle cx="12" cy="12" r="9\.6" \/>\s*<path d="M12 7\.6v8\.8M7\.6 12h8\.8" \/>/);
  assert.doesNotMatch(page, /More versions\.\.\./);
  assert.match(page, /<Show when=\{setShortcuts\(\)\.length \|\| reverseScan\(\) \|\| showMoreVersions\(\)\}>\s*<div class="version-shortcuts">/);
  assert.match(row, /<Show when=\{reverseScan\(\)\}>\s*<button\s+type="button"\s+class=\{\['set-shortcut', 'reverse-toggle'/);
  assert.match(row, /aria-pressed=\{reverseOn\(\) \? 'true' : 'false'\}/);
  assert.match(row, /<ReverseSparkles \/>/);
  // SEO and drags keep the regular printing's scan.
  assert.match(page, /image=\{art\(\)\}/);
});

test('Best Deal shows no seller line for Vault stock and names every other seller', () => {
  const deal = page.slice(page.indexOf(BAND), page.indexOf('class="deal-facets"'));
  assert.match(deal, /when=\{!isVaultOffer\(dealPick\(\)\)\}/);
  assert.doesNotMatch(deal, /Available in the Vault|VAULT_DEAL_LINE|is-vault/);
  assert.doesNotMatch(deal, /<Show\s+when=\{!isVaultOffer\(dealPick\(\)\)\}\s+fallback=/);
  // Ordinary sellers keep "Sold by" and their shop link.
  assert.match(deal, /Sold by\{' '\}/);
  assert.match(deal, /sellerHref\(dealPick\(\), lang\)/);
});

test('the hero "Sold by" line labels the seller by handle, not display name (TM-C020)', () => {
  const at = page.indexOf('class="deal-sold-by"');
  assert.ok(at > -1, 'the sold-by block is there to test');
  const deal = page.slice(at, page.indexOf('</p>', at));
  // ShopListing.jsx, BasketShelf.jsx and basket-format.js all label a seller with
  // their username, so a shop never wears two names on one page. The desk hero is
  // publicShopSellerLabel: redshakkio, never the display name RotationMotionTCG.
  assert.equal(
    (deal.match(/publicShopSellerLabel\(dealPick\(\)\) \|\| 'seller'/g) || []).length,
    2,
    'the link and its fallback both label by handle',
  );
  assert.doesNotMatch(deal, /publicListingSellerName/);
  assert.doesNotMatch(page, /publicListingSellerName/, 'no display-name label survives on the desk');
  assert.match(page, /import \{ conditionChipSrc, publicShopSellerLabel, sellerHref \} from '@market\/listing-meta\.js';/);
  // The handle-first helper is the one imported: it reads sellerUsername before anything else.
  const listingMeta = fs.readFileSync(new URL('../../../market/src/listing-meta.js', import.meta.url), 'utf8');
  assert.match(listingMeta, /export function publicShopSellerLabel\(offer\) \{\n\s*const handle = sellerHandle\(offer\);/);
  assert.match(listingMeta, /const claimed = String\(offer\?\.sellerUsername \|\| ''\)/);
  // The display-name helper would prefer sellerName / sellerDisplayName instead.
  assert.match(listingMeta, /offer\?\.sellerName \|\| offer\?\.sellerDisplayName/);
});

test('Best Deal goes price, seller line, then the chips: no grade · language text line', () => {
  const deal = page.slice(page.indexOf(BAND), page.indexOf('class="deal-facets"'));
  assert.ok(deal.includes('deal-sold-by'));
  assert.doesNotMatch(page, /deal-what/);
  assert.doesNotMatch(deal, /languageName|conditionLabel/);
});

test('Best Deal flips its two-line price: local currency large, PKN small; nothing else flips', () => {
  const deal = page.slice(page.indexOf(BAND), page.indexOf('class="deal-facets"'));
  assert.match(deal, /<PriceStack flip parts=\{buyerParts\(dealPick\(\)\?\.pricePkn/);
  const stack = fs.readFileSync(new URL('../components/PriceStack.jsx', import.meta.url), 'utf8');
  assert.match(stack, /stackOrder\(props\.parts, props\.flip\)/);
  for (const file of ['../components/CardTile.jsx', '../components/desk/ShopListing.jsx']) {
    assert.doesNotMatch(fs.readFileSync(new URL(file, import.meta.url), 'utf8'), /<PriceStack[^>]*\bflip\b/);
  }
});

test('Best Deal is one horizontal band: label and marketplace links above, price, chips, then the buy side', () => {
  const band = page.slice(page.indexOf('class="panel add-panel desk-band"'), page.indexOf('<CheapestListings'));
  assert.ok(band.length > 200, 'the band is a section of its own');
  // The compact label line keeps the SilverHead link, not a button row.
  assert.match(band, /<div class="band-head">\s*<h2 class="shop-label band-title">Best Deal<\/h2>\s*<SilverHead card=\{card\(\)\} fromPath=\{fromPath\(\)\} \/>/);
  // One wrapped row: price stack, chips, and the offer bar beside Add to cart.
  assert.match(band, /<div class="band-main">\s*<div class="band-price">/);
  assert.ok(band.indexOf('class="band-price"') < band.indexOf('class="deal-facets"'), 'price before chips');
  assert.ok(band.indexOf('class="deal-facets"') < band.indexOf('class="band-actions"'), 'chips before the buy side');
  const actions = band.slice(band.indexOf('class="band-actions"'));
  assert.ok(actions.indexOf('<OfferBar') < actions.indexOf('class="btn buy-btn"'), 'the offer bar sits left of Add to cart');
  // With no Pokoin seller the price slot shows the dash, never a sentence, and the buy side stays.
  assert.doesNotMatch(band, /class="deal-none"/);
  assert.match(band, /class="prod-px oos"[\s\S]*: 'No Pokoin seller has this card right now'\}\s*>\s*—\s*<\/div>/);
  assert.match(band, /when=\{!offersReady\(\) \|\| canBuy\(\)\}/);
  assert.doesNotMatch(band, /hero-deal|deal-actions|deal-book/);
});

test('the offer bar sits above Add to cart and its settings open in a body portal popup', () => {
  assert.match(page, /<OfferBar[\s\S]*above=\{canBuy\(\)\}/);
  const bar = fs.readFileSync(new URL('../components/desk/OfferBar.jsx', import.meta.url), 'utf8');
  assert.match(bar, /aria-label="Define offer"\s+title="Define offer"\s+aria-haspopup="dialog"/);
  assert.match(bar, /<h3 class="offer-open-head">Define offer<\/h3>/);
  assert.match(bar, /role="dialog"\s+aria-label="Define offer"/);
  assert.match(bar, /Change it in Define offer\./);
  assert.doesNotMatch(bar, /Offer settings|in the settings/);
  assert.match(bar, /<Portal mount=\{document\.body\}>/);
  assert.match(bar, /event\.key === 'Escape'/);
  assert.match(bar, /pointerdown/);
  assert.match(bar, /gear\?\.focus\(\)/);
  // The settings form is in the popup only: nothing expands inside the panel.
  assert.doesNotMatch(bar, /offer-open"/);
  // Prices go through the listing form's conversion helpers, not a second one.
  assert.match(bar, /offerPricePkn\(price\(\), cur\(\)\)/);
});

test('the Shop panel starts with the column-header filters and keeps an accessible name', () => {
  const shop = page.slice(page.indexOf('class="panel shop-panel shop-terminal"'), page.indexOf('<ShopList offers={split().shop}'));
  assert.match(shop, /aria-label="Shop"/);
  assert.match(shop, /<h2 class="sr-only">Shop<\/h2>/);
  assert.doesNotMatch(shop, /<select/);
  assert.match(shop, /<Show when=\{split\(\)\.shop\.length \|\| condition\(\) \|\| language\(\)\}>\s*<ShopHeader/);
  // The header drives the same state the three selects drove.
  assert.match(shop, /onCondition=\{setCondition\}/);
  assert.match(shop, /onLanguage=\{setLanguage\}/);
  assert.match(shop, /onSort=\{setOfferSort\}/);
  // Filters that hide every row keep the header and offer a way out.
  assert.match(shop, /No listings match these filters\./);
  assert.match(shop, /Clear filters/);
  assert.match(shop, /No Pokoin listings for this card yet\./);
});

test('an empty Vault is not a panel at any width: the row is conditional markup', () => {
  // Replaces the phone-only CSS hide: the desk's optional rows auto-place, so a
  // rendered-but-empty Vault would cost a bordered box and a gap.
  assert.match(page, /<Show when=\{split\(\)\.vault\.length\}>\s*<section class="panel shop-panel vault-panel">/);
  assert.doesNotMatch(page, /'is-empty': !split\(\)\.vault\.length/);
  assert.match(page, /<h2 class="shop-label vault-title">\s*<Ico name="vault" \/>\s*<span>Vault<\/span>\s*<\/h2>/);
  assert.match(page, /import ShopHeader, \{ Ico \} from '..\/components\/desk\/ShopHeader\.jsx'/);
  // The Seller label in the Shop header uses the same class.
  const header = fs.readFileSync(new URL('../components/desk/ShopHeader.jsx', import.meta.url), 'utf8');
  assert.match(header, /shop-hseller shop-label/);
});

test('the desk loads one buy book and hands it to the bar and the Buy offers cell', () => {
  // CARD-01 P4: the sell side does not wait for the buy side, so the book is not
  // gated on the listings landing any more.
  assert.match(page, /const buy = createBuyBook\(\{ cardId, language: shownLang \}\)/);
  assert.match(page, /<OfferBar\n\s*buy=\{buy\}/);
  assert.match(page, /<BuyOffers\n\s*buy=\{buy\}/);
  // The bar reads the book itself; only the cells need to know the listings landed.
  const barProps = page.match(/<OfferBar\n[\s\S]*?\n\s*\/>/)[0];
  assert.doesNotMatch(barProps, /ready=\{offersReady\(\)\}/);
  assert.match(page, /<CheapestListings\n[\s\S]*ready=\{offersReady\(\)\}/);
  assert.doesNotMatch(page, /fetchBuyBook/);
  // A Sell press carries the exact offer it was clicked on, not a grade the
  // popup has to pick up: the dialog is complete at click time, so it never
  // waits on a chip that may not have landed. One builder, one intent signal.
  const lib = fs.readFileSync(new URL('../lib/buy-book.js', import.meta.url), 'utf8');
  assert.match(lib, /export function sellTarget\(row\) \{/);
  // A book row aggregates several buyers, so the copies cap is the best order's
  // own remaining, never that total.
  assert.match(lib, /remaining: Math\.max\(1, Number\(row\.best_remaining \?\? row\.remaining\) \|\| 1\)/);
  assert.match(lib, /orderId = String\(row\.best_order_id \|\| row\.id \|\| ''\)/);
  assert.match(lib, /pricePkn: Number\(row\.best_price_pkn \?\? row\.price_pkn\) \|\| 0/);
  // A row that names no order is no target at all, and nothing built here carries
  // a house flag: Pokoin's starting offer is gone (PH-C072).
  assert.match(lib, /if \(!orderId\) return null;/);
  assert.doesNotMatch(lib, /\bhouse\b|HOUSE_OFFER_PKN|facets = \{\}/);
  assert.match(lib, /pickSell\(target\) \{\s*if \(!target\) \{\s*setSellPick\(null\);\s*return;\s*\}\s*sellSeq \+= 1;\s*setSellPick\(\{ \.\.\.target, seq: sellSeq \}\);\s*\}/);
  // The counter makes a second press on the same row a new intent, and closing spends it.
  assert.match(lib, /let sellSeq = 0;/);
  assert.match(lib, /closeSell\(\) \{\s*setSellPick\(null\);\s*\}/);
  // An empty Buy offers cell names no condition, so it asks for the popup alone.
  assert.match(lib, /askOffer\(\) \{\s*setOfferAsk\(offerAsk\(\) \+ 1\);\s*\}/);
  const bar = fs.readFileSync(new URL('../components/desk/OfferBar.jsx', import.meta.url), 'utf8');
  // The Define offer popup stays the buyer's side of the trade: selling never
  // opens it, so nothing here reads a sell intent or posts a sale.
  assert.doesNotMatch(bar, /buy\.sellPick|sellPick\b/);
  assert.doesNotMatch(bar, /<SellNowForm|<QuickSellDialog|from '.*SellNowForm/);
  assert.doesNotMatch(bar, /sellToHouse|sellIntoBuyOrder/);
  assert.match(bar, /createEffect\(buy\.offerAsk, \(ask\) => \{\s*if \(!ask\) return;\s*openPopup\(\);/);
  assert.doesNotMatch(bar, /fetchBuyBook/);
  // What a sell intent opens instead, on the desk.
  assert.match(page, /import QuickSellDialog from '\.\.\/components\/buysell\/QuickSellDialog\.jsx'/);
  assert.match(page, /<Show when=\{buy\.sellPick\(\)\} keyed>/);
  // `keyed` because every intent is a new target: the same row twice is a fresh
  // dialog, and a keyed Show hands the value itself, not an accessor.
  assert.match(page, /<QuickSellDialog\n\s+target=\{pick\}/);
  assert.match(page, /card=\{sellCard\(\)\}\n\s+pinned=\{pinnedCurrency\(\)\}\n\s+preview=\{buy\.preview\}\n\s+fromPath=\{fromPath\(\)\}\n\s+onClose=\{buy\.closeSell\}\n\s+onDone=\{\(\) => buy\.reload\(\{ fresh: true \}\)\}/);
  // The book names nobody: the desk never passes a buyer name it does not have.
  assert.doesNotMatch(page.slice(page.indexOf('<QuickSellDialog'), page.indexOf('<QuickSellDialog') + 800), /buyerName=/);
});

test('the two listing cells are the third desk row, capped by the viewport and wired to the Shop', () => {
  assert.ok(!fs.existsSync(new URL('../components/deal/DealBook.jsx', import.meta.url)), 'the measured book is gone');
  const cheap = page.slice(page.indexOf('<CheapestListings'), page.indexOf('<BuyOffers'));
  const offers = page.slice(page.indexOf('<BuyOffers'), page.indexOf('own stock gets its own row'));
  assert.ok(cheap.length > 40 && offers.length > 40);
  assert.ok(page.indexOf('<CheapestListings') < page.indexOf('<BuyOffers'), 'listings first, then offers');
  // Both read the desk's own listings and the one book; neither fetches.
  assert.match(cheap, /rows=\{nativeLive\(\)\}/);
  assert.match(cheap, /marketPrice=\{salesSeries\(\)\?\.lastMedianPkn\}/);
  assert.match(cheap, /onCart=\{addListingToCart\}/);
  for (const block of [cheap, offers]) {
    assert.match(block, /max=\{deskRows\(\)\}/);
    assert.doesNotMatch(block, /fetch/i);
  }
  assert.match(offers, /condition=\{shownCond\(\)\}/);
  assert.match(offers, /language=\{shownLang\(\)\}/);

  // The cap is a viewport count, not a CSS hide, so See all counts what is cut.
  assert.match(page, /const deskRows = \(\) => dealBookRows\(deskWidth\(\)\)/);
  assert.match(page, /window\.addEventListener\('resize', onResize, \{ passive: true \}\)/);
  // PH-C072: the strip gates on sellIntoProblem (a buyer's own offer), so the desk
  // imports only the row cap from the deal book.
  assert.match(page, /import \{ dealBookRows \} from '@market\/deal-book\.js'/);
  // The chips are the desk's one selection: every one can be pressed, a pressed
  // one is kept even with nothing listed, and the sold graph plots what they pick.
  assert.doesNotMatch(page, /class=\{\['deal-chip'[^\n]*\n(?:[^\n]*\n){0,6}[^\n]*disabled=\{dim\(\)\}/);
  assert.match(page, /if \(condPinned\(\)\) return wanted;/);
  assert.match(page, /createEffect\(\(\) => \[pickedCond\(\), pickedLang\(\), dealReverse\(\)\]/);
  // Pressing the ringed chip again lets go of it: any condition, or any language.
  assert.match(page, /const pickedCond = \(\) => \(condAny\(\) \? '' : shownCond\(\)\);/);
  assert.match(page, /const pickedLang = \(\) => \(langAny\(\) \? '' : shownLang\(\)\);/);
  assert.match(page, /onClick=\{\(\) => \(on\(\) \? setCondAny\(true\) : pickDealCond\(row\.value\)\)\}/);
  assert.match(page, /onClick=\{\(\) => \(on\(\) \? setLangAny\(true\) : pickDealLang\(code, true\)\)\}/);
  assert.match(page, /matchDeal\(dealRows\(\), pickedLang\(\), pickedCond\(\), card\(\)\)/);
  // The graph's axis is in the visitor's currency, like its tooltip.
  assert.match(page, /axisFactor=\{graphAxisFactor\(\)\}/);
  assert.match(page, /class=\{\['deal-chip', 'deal-chip-reverse', \{ 'is-on': dealReverse\(\) \}\]\}/);
  assert.match(page, /linkedLabel=\{graphScope\(\)\}/);
  const graph = fs.readFileSync(new URL('../components/desk/SoldPriceGraph.jsx', import.meta.url), 'utf8');
  assert.match(graph, /<Show when=\{!props\.linkedLabel\}>\s*<SoldGraphFilter/);
  // 1st Ed. and Graded are chips in the band's line, not toggles above the plot.
  assert.match(page, /class=\{\['deal-chip', 'deal-chip-flag', \{ 'is-on': salesFirstEdition\(\) \}\]\}/);
  assert.match(page, /class=\{\['deal-chip', 'deal-chip-flag', \{ 'is-on': salesGraded\(\) \}\]\}/);
  assert.match(graph, /<Show when=\{props\.chips\.graded && !props\.linkedLabel\}>/);
  assert.match(graph, /<Show when=\{props\.chips\.firstEdition && !props\.linkedLabel\}>/);
  assert.match(graph, /const bare = \(\) => Boolean\(props\.linkedLabel\);/);
  // The sell strip is the same one line signed in or out; the form opens from it.
  assert.match(page, /sellNowNote=\{sellNowNote\(\)\}/);
  assert.match(page, /onSellNow=\{sellNowTarget\(\) \? \(\) => buy\.pickSell\(sellNowTarget\(\)\) : undefined\}/);
  // The strip sells into this facet's best buyer offer, and the row owns its own
  // facets: the target is built at click time from the offer, not read later.
  assert.match(page, /const sellNowTarget = \(\) => sellTarget\(sellNowRow\(\)\);/);
  assert.match(page, /const sellNowBid = \(\) => selectionBid\(buy\.book\(\), \{ condition: shownCond\(\), language: shownLang\(\) \}\);/);
  assert.doesNotMatch(page, /onSellNow=\{sellNowRow\(\) \? \(\) => buy\.pickSell\(shownCond/);
  const form = fs.readFileSync(new URL('../components/desk/ListingForm.jsx', import.meta.url), 'utf8');
  assert.match(form, /const collapsed = \(\) => !isEditing\(\) && !opened\(\);/);
  assert.match(form, /onClick=\{\(\) => setOpened\(false\)\}/);

  // Rows, price, quantity and cart are the Shop's own components.
  const rows = fs.readFileSync(new URL('../components/deal/CheapestListings.jsx', import.meta.url), 'utf8');
  assert.match(rows, /import ShopListingRow from '..\/desk\/ShopListing\.jsx'/);
  assert.match(rows, /cheapestRows\(\{ rows: props\.rows, max: props\.max \}\)/);
  assert.match(rows, /seeAllListings\(\{ rows: props\.rows, shown: rows\(\) \}\)/);
  assert.match(rows, /<ShopListingRow[\s\S]*compact[\s\S]*showCard=\{false\}/);
  assert.match(rows, /See all \$\{count\(\)\} listings/);
  assert.match(rows, /aria-expanded=\{props\.open \? 'true' : 'false'\}/);
  assert.match(rows, /No listings yet\./);
  // See all lives in the one-line title, not in a footer row under the rows.
  assert.match(rows, /<h2 class="cell-title">[\s\S]*cell-more[\s\S]*<\/h2>/);
  assert.doesNotMatch(rows.slice(rows.indexOf('</h2>')), /cell-more/);

  const cells = fs.readFileSync(new URL('../components/deal/BuyOffers.jsx', import.meta.url), 'utf8');
  assert.match(cells, /deskOfferRows\(book\(\), \{ language: props\.language, max: props\.max \}\)/);
  // The visitor's own offer is deleted with the red cross in its row.
  assert.match(cells, /class="deal-offer-cancel"[\s\S]*onClick=\{\(\) => cancelOffer\(row\.best_order_id\)\}/);
  assert.match(cells, /props\.buy\.pickSell\(sellTarget\(row\)\)/);
  // PH-C072: no offers is one line that says there are none and opens the Define
  // offer popup. The cell names no price and no Sell there: Pokoin's starting
  // offer is not a buyer, so the desk never claims the card is bought.
  assert.match(cells, /No buy offers yet\./);
  assert.doesNotMatch(cells, /Pokoin buys/);
  assert.doesNotMatch(cells, /HOUSE_OFFER_PKN|sellTarget\(\{ house: true \}/);
  // PH-C072: the strip sells into an offer of a buyer and nothing else. The 1 PKN
  // starting offer names no order, so it is never a target and never a sentence.
  // A book read that failed says it is unavailable instead of that nobody offered,
  // and a book that has not answered says nothing at all (PH-R152).
  assert.match(page, /const sellNowPending = \(\) => !buy\.known\(\) && !buy\.error\(\);/);
  assert.match(page, /const sellNowProblem = \(\) => \(sellNowPending\(\) \? '' : buy\.error\(\) \|\| sellIntoProblem\(sellNowBid\(\), buy\.mine\(\)\)\);/);
  assert.match(page, /const sellNowRow = \(\) => \(sellNowProblem\(\) \? null : sellNowBid\(\)\);/);
  assert.doesNotMatch(page, /withHouseOffer/);
  const bar = fs.readFileSync(new URL('../components/desk/OfferBar.jsx', import.meta.url), 'utf8');
  // Selling is not a popup setting: no house-only form, no direct house sale here.
  assert.doesNotMatch(bar, /canSellNow|sellToHouse/);
  assert.match(bar, /const cur = \(\) => offerUnit\(unitChoice\(\), currency\(\)\);/);
  assert.match(cells, /props\.buy\.askOffer\(\)/);
  // The cell is on the page from the first paint. Since CARD-01 P4 the book it
  // paints into is never nothing — an unknown book is an empty one, and the
  // empty branch says nobody has offered — so the three-slot skeleton
  // below is the fallback for a book that is not a row list at all.
  assert.match(cells, /<Show\s+when=\{Array\.isArray\(book\(\)\)\}\s+fallback=\{\(/);
  assert.match(cells, /class="panel desk-cell cell-offers is-loading"[\s\S]*class="cell-rows cell-skel"/);
  // The bar too: always mounted, a skeleton price and waiting buttons while loading.
  const steadyBar = fs.readFileSync(new URL('../components/desk/OfferBar.jsx', import.meta.url), 'utf8');
  assert.doesNotMatch(steadyBar, /<Show when=\{book\(\)\}>/);
  assert.match(steadyBar, /const loading = \(\) => !buy\.known\(\);/);
  assert.match(steadyBar, /disabled=\{busy\(\) \|\| loading\(\)\}/);
  // A reload paints the book this device last saw, then asks again.
  const bookLib = fs.readFileSync(new URL('../lib/buy-book.js', import.meta.url), 'utf8');
  assert.match(bookLib, /createSignal\(first \|\| \[\]\)/);
  assert.match(bookLib, /writeBookCache\(id, rows\);/);
  // The graph never shows another grade's sales under the picked one.
  assert.match(page, /series=\{graphSeries\(\)\}/);
  assert.match(page, /return \{ \.\.\.series, days: \[\], soldQty: 0, sampleCount: 0 \};/);
});

test('the sold graph overlays every facet the visitor picks, each removable on its own', () => {
  // Every concrete pick (condition, language, Reverse) joins the set once; "any" adds nothing.
  assert.match(page, /const \[graphPicks, setGraphPicks\] = createSignal\(\[\]\);/);
  assert.match(page, /if \(list\.some\(\(facet\) => facetKey\(facet\) === key\)\) return;/);
  assert.match(page, /\.slice\(-GRAPH_PICKS_MAX\)\);/);
  // The current pick is the graph's own series; all the others are overlays.
  assert.match(page, /\.filter\(\(facet\) => facetKey\(facet\) !== now\)/);
  // A facet that never sold falls back to every grade in the sales view: that is not its line.
  assert.match(page, /&& Boolean\(view\.flags\?\.reverse\) === Boolean\(facet\.reverse\);/);
  assert.match(page, /const removeGraphPick = \(key\) => setGraphPicks\(graphPicks\(\)\.filter\(\(facet\) => facetKey\(facet\) !== key\)\);/);
  assert.match(page, /overlays=\{graphOverlays\(\)\}\s*color=\{graphColor\(\)\}\s*dashed=\{Boolean\(currentFacet\(\)\?\.reverse\)\}\s*pickedLabel=\{graphPickedLabel\(\)\}\s*onRemoveOverlay=\{removeGraphPick\}\s*hideUnits/);
  const graph = fs.readFileSync(new URL('../components/desk/SoldPriceGraph.jsx', import.meta.url), 'utf8');
  // All series share one scale and one date range, and the overlays are drawn first (underneath).
  assert.match(graph, /const every = \[\.\.\.rows, \.\.\.others\.flatMap\(\(row\) => row\.days\)\];/);
  assert.ok(graph.indexOf('<For each={geo().others}>') < graph.indexOf('<polygon points={geo().area} class="sold-graph-fill" />'));
  // In the overlay view there is no fill under the current line: lines only.
  assert.match(graph, /<Show when=\{!geo\(\)\.others\.length\}>\s*<polygon points=\{geo\(\)\.area\} class="sold-graph-fill" \/>\s*<\/Show>/);
  // Each overlay has its own legend entry with a remove button.
  assert.match(graph, /class="sold-graph-key-x"[\s\S]*onClick=\{\(\) => props\.onRemoveOverlay\?\.\(row\.key\)\}/);
  // A series is carried flat to both edges of the range, as its own dashed segments: dots stay on real sales.
  assert.match(graph, /lead: first\[0\] > pad\.l \+ 0\.5 \? join\(\[\[pad\.l, first\[1\]\], first\]\) : '',/);
  assert.match(graph, /tail: last\[0\] < pad\.l \+ plotW - 0\.5 \? join\(\[last, \[pad\.l \+ plotW, last\[1\]\]\]\) : '',/);
  assert.match(graph, /class="sold-graph-line sold-graph-carry"/);
  // No unit counts on the desk graph: not under it and not in the tooltip.
  assert.match(graph, /unitsLabel=\{props\.hideUnits \? '' : unitsLabel\(\)\}/);
  assert.match(graph, /when=\{!props\.hideUnits && Number\(active\(\)\?\.soldQty \|\| active\(\)\?\.sampleCount\) > 0\}/);
});

test("See all opens the full Shop in place, as the desk's last row", () => {
  assert.match(page, /const \[shopOpen, setShopOpen\] = createSignal\(false\)/);
  assert.match(page, /<Show when=\{shopOpen\(\)\}>\s*<section class="panel shop-panel shop-terminal"/);
  assert.match(page, /onSeeAll=\{scrollShop\}/);
  assert.match(page, /<CheapestListings[\s\S]*open=\{shopOpen\(\)\}/);
  const scroll = page.match(/function scrollShop\(\) \{[\s\S]*?\n  \}/)[0];
  assert.match(scroll, /const open = !shopOpen\(\);/);
  assert.match(scroll, /setShopOpen\(open\)/);
  // Collapsing must not scroll to a panel that is being removed.
  assert.match(scroll, /if \(!open\) return;/);
  assert.match(scroll, /document\.querySelector\('\.card-desk \.shop-terminal'\)/);
  assert.match(scroll, /scrollIntoView\(\{ behavior: 'smooth', block: 'start' \}\)/);
  assert.match(scroll, /querySelector\('\.shop-header'\)\?\.focus\(\)/);
});

test('every price source is a line inside the graph the desk already had', () => {
  const graph = fs.readFileSync(new URL('../components/desk/SoldPriceGraph.jsx', import.meta.url), 'utf8');
  const css = fs.readFileSync(new URL('../../../market/src/styles.css', import.meta.url), 'utf8');
  // The keys and the range buttons share the plot's own top line; the panel's
  // size rules are the ones it has always had, and the new line is positioned.
  assert.match(css, /\.desk-graph \.sold-graph \{[^}]*min-height: 12rem;[^}]*\}/);
  assert.match(css, /\.sold-graph-topline \{\s*position: absolute;/);
  assert.doesNotMatch(css, /\.sold-graph-topline \{[^}]*height:/);
  assert.match(graph, /<div\s+class="sold-graph-topline"/);
  // Four windows, never scrolling, each saying which one is drawn.
  assert.match(graph, /<For each=\{PRICE_SOURCE_RANGES\}>\s*\{\(row\) => \(\s*<button\s+type="button"\s+class="sold-graph-range"/);
  assert.match(graph, /onClick=\{\(\) => props\.onRange\(row\.key\)\}/);
  // One key per source: pressed says the line is on, and a source with nothing
  // in this window cannot be pressed at all.
  assert.match(graph, /<For each=\{sourceKeys\(\)\}>/);
  assert.match(graph, /'sold-graph-key',\s*'is-source',/);
  assert.match(graph, /aria-pressed=\{String\(Boolean\(shown\(row\.key\) && row\.hasData\)\)\}/);
  assert.match(graph, /disabled=\{!row\.hasData\}/);
  assert.match(graph, /No \$\{row\.label\} data in this range/);
  // The choice is this browser's, remembered under one key, and storage is optional.
  assert.match(graph, /const SOURCE_STATE_KEY = 'pokoin\.graph\.sources';/);
  assert.match(graph, /function readSourceState\(\) \{\s*try \{/);
  assert.match(graph, /function writeSourceState\(state\) \{\s*try \{/);
  // Every new prop is optional: without them the plot is the sold median alone.
  assert.match(graph, /Array\.isArray\(props\.sources\) \? props\.sources : \[\]/);
  assert.match(graph, /Number\(props\.nowPoint\) > 0 \? Number\(props\.nowPoint\) : 0/);
  assert.match(graph, /const bounds = createMemo\(\(\) => soldGraphRangeBounds\(props\.range\)\);/);
  // A source with no sale of its own still draws: the empty message waits for both.
  assert.match(graph, /<Show when=\{!hasLines\(\) && props\.series != null\}>/);
  // Sources are thinner than sold lines, break where they stopped quoting, and
  // bridge the hole dotted. Today's Pokoin price ends the line and is never a
  // marker: the plot draws no dot for it and no stub pointing at one.
  assert.match(graph, /soldGraphGapSegments\(row\.days, row\.gapDays\)/);
  assert.match(graph, /class="sold-graph-gap"/);
  // A series that stopped being priced while TCGplayer went on answering is
  // carried flat to the day it was last seen, on that same dotted bridge, and the
  // range it is drawn for holds the day.
  assert.match(graph, /soldGraphTailBridge\(row\.days, row\.lastObservedDay, bounds\(\)\)/);
  assert.ok(graph.includes('if (pair) every.push(pair[1]);'),
    'the day a line is carried to is inside the range every series shares');
  assert.doesNotMatch(graph, /sold-graph-now/);
  assert.doesNotMatch(graph, /now: nowPt|geo\(\)\.now/);
  // The hover lists every visible line, and the helper caps the rows.
  assert.match(graph, /soldGraphHoverRows\(tipLines\(\), hoverDay\(\)/);
  // The hover answers for the window that is drawn: it is handed the same bounds
  // the bridge is clipped to, so it never explains a day the picture leaves out.
  assert.match(graph, /soldGraphHoverRows\(tipLines\(\), hoverDay\(\), \{[\s\S]*?bounds: bounds\(\),\s*\}\)/);
  // A carried day answers with the listing the source still has, as a second line
  // of its own row: the helper needs the tail to decide, and nothing else does.
  assert.match(graph, /lastObservedDay: row\.lastObservedDay,\s*lastListing: row\.lastListing,/);
  assert.match(graph, /class="sold-graph-tip-sub"/);
});

test('the desk reads the other sources with the sales, one window at a time', () => {
  assert.match(page, /const \[graphRange, setGraphRange\] = createSignal\(PRICE_HISTORY_DEFAULT_RANGE\);/);
  // With the sales, never after the hero and idle: the graph is drawn once.
  const history = page.slice(page.indexOf('const graphHistoryKey'), page.indexOf('const graphRangeProps'));
  assert.ok(page.indexOf('const [graphRange') < page.indexOf('fetchCardSales(cardId, { slices: true })'));
  assert.ok(page.indexOf('askGraphHistory(PRICE_HISTORY_DEFAULT_RANGE)') < page.indexOf('fetchCardSales(cardId, { slices: true })'));
  assert.match(history, /fetchCardPriceHistory\(cardId, bounds\)/);
  // One read per card, window and facet, kept for the next visit: a fields=graph
  // answer holds the TCGplayer series, the Cardmarket trend and the Cardmarket
  // grade floor of the facet it was read for.
  assert.match(page, /const graphAskKey = \(range, reverse, facet\) => `\$\{cardId\}\|\$\{range\}\|\$\{reverse \? 'r' : 'n'\}\|\$\{facet\.condition\}\.\$\{facet\.language\}`;/);
  assert.match(page, /const graphHistoryKey = \(\) => graphAskKey\(graphRange\(\), salesReverse\(\), graphFacet\(\)\);/);
  assert.match(history, /const bounds = \{\n\s*\.\.\.priceHistoryRange\(range, new Date\(\)\.toISOString\(\)\.slice\(0, 10\)\),\n\s*reverse,\n\s*cmCondition: options\.condition,\n\s*cmLanguage: options\.language,\n\s*pkCondition: options\.condition,\n\s*pkLanguage: options\.language,\n\s*\};/);
  assert.match(history, /saveCardPriceHistory\(cardId, range, entry, options\);/);
  // A late answer for a card or window nobody asked for anymore is dropped, and
  // what is already drawn stays until the new window answers.
  assert.match(history, /if \(disposed \|\| untrack\(graphHistoryKey\) !== askedFor\) return;/);
  assert.match(page, /const entry = priceHistory\(\);\s*return entry \? \{ key: entry\.range/);
  assert.match(page, /sources=\{graphSources\(\)\}\s*nowPoint=\{graphNowPoint\(\)\}\s*range=\{graphRangeProps\(\)\}\s*onRange=\{accountSilver\(\) \? setGraphRange : undefined\}/);
  // Pokoin's price right now is the listing the desk sells at: the cheapest live
  // one of the picked grade, language and finish, not the cheapest of any of them.
  assert.match(page, /const graphNowPoint = \(\) => \(graphDrawn\(\) && accountSilver\(\) \? Number\(dealPick\(\)\?\.pricePkn\) \|\| 0 : 0\);/);
  assert.doesNotMatch(page, /const graphNowPoint[\s\S]{0,160}nativeLive\(\)\[0\]/);
  // Cardmarket quotes foil and normal in one product: the graph's own Reverse decides.
  assert.match(page, /priceSourceSeries\(priceHistory\(\)\?\.history, \{\n\s*reverse: salesReverse\(\),/);
  // and every grade in one table: the line is named from the facet that was asked.
  assert.match(page, /cmCondition: priceHistory\(\)\?\.condition,\n\s*cmLanguage: priceHistory\(\)\?\.language,/);
});

test('the card graph draws once, complete: no sold line alone while the history loads', () => {
  // PH-03: the history read left the hero and idle gate, so the sold line drew
  // a second before the other sources rewrote the same panel.
  const history = page.slice(
    page.indexOf('// The other price sources join the graph'),
    page.indexOf('fetchCardSales(cardId, { slices: true })'),
  );
  assert.ok(history.length > 200, 'the history read is one block, beside the sales');
  assert.doesNotMatch(history, /whenIdle|afterHero|holdForHero/);
  assert.match(history, /askGraphHistory\(PRICE_HISTORY_DEFAULT_RANGE\);/);
  // The panel gets nothing at all until both reads are in, so no key, scale or
  // line arrives after the first draw.
  assert.match(page, /const graphSeries = \(\) => \{\n\s*if \(!graphDrawn\(\)\) return null;/);
  assert.match(page, /const graphOverlays = \(\) => \{\n\s*if \(!graphDrawn\(\)\) return \[\];/);
  assert.match(page, /const graphRangeProps = \(\) => \{\n\s*if \(!graphDrawn\(\) \|\| !accountSilver\(\)\) return null;/);
  assert.match(page, /const graphSources = createMemo\(\(\) => \(graphDrawn\(\)/);
});

test('an uncached graph waits for both reads, at most 1.5s after the sales', () => {
  assert.match(page, /const GRAPH_HISTORY_WAIT_MS = 1500;/);
  assert.match(page, /const \[graphDrawn, setGraphDrawn\] = createSignal\(\n\s*Boolean\(untrack\(priceHistory\) && untrack\(salesSlices\) != null\),\n\s*\);/);
  assert.match(page, /const timer = window\.setTimeout\(\(\) => setGraphDrawn\(true\), GRAPH_HISTORY_WAIT_MS\);/);
  assert.match(page, /return \(\) => window\.clearTimeout\(timer\);/);
});

test('the other price sources are Silver only: nothing asked or cached without them', () => {
  // PH-10: the desk has one Silver signal, the account store's (the header and
  // /extension gate on it too): cached session at the first paint, confirmed
  // profile afterwards.
  assert.match(page, /import \{ accountSilver \} from '\.\.\/stores\/account\.js';/);
  // The read is the gate's own: a visitor without Silver sends this desk's
  // graph to no /api/marketplace-card-price-history at all.
  assert.match(page, /function askGraphHistory\(range\) \{\n\s*if \(!untrack\(accountSilver\)\) return;/);
  assert.equal((page.match(/fetchCardPriceHistory\(/g) || []).length, 1, 'the one history read is the gated one');
  // Neither is its cache: no peek before the gate, and the write lives inside
  // the read the gate guards.
  assert.match(page, /untrack\(accountSilver\) \? readGraphHistory\(PRICE_HISTORY_DEFAULT_RANGE\) : null/);
  const asked = page.slice(page.indexOf('function askGraphHistory'), page.indexOf('askGraphHistory(PRICE_HISTORY_DEFAULT_RANGE);'));
  assert.ok(asked.indexOf('if (!untrack(accountSilver)) return;') < asked.indexOf('readGraphHistory(range)'), 'the cache peek sits behind the gate');
  assert.ok(asked.indexOf('if (!untrack(accountSilver)) return;') < asked.indexOf('saveCardPriceHistory(cardId'), 'the cache write sits behind the gate');
  // What SoldPriceGraph takes for the sources is Silver's alone; without these
  // four props it draws the sold median, its overlays and its tooltip only.
  assert.match(page, /const graphSources = createMemo\(\(\) => \(graphDrawn\(\) && accountSilver\(\)/);
  assert.match(page, /const graphNowPoint = \(\) => \(graphDrawn\(\) && accountSilver\(\)/);
  assert.match(page, /const graphRangeProps = \(\) => \{\n\s*if \(!graphDrawn\(\) \|\| !accountSilver\(\)\) return null;/);
  assert.match(page, /onRange=\{accountSilver\(\) \? setGraphRange : undefined\}/);
  // The sold line and its overlays never depended on the sources: they stay.
  assert.match(page, /const graphSeries = \(\) => \{\n\s*if \(!graphDrawn\(\)\) return null;/);
  assert.match(page, /const graphOverlays = \(\) => \{\n\s*if \(!graphDrawn\(\)\) return \[\];/);
});

test('Silver turning on later asks then; without it the graph waits for nothing', () => {
  const gate = page.slice(
    page.indexOf('askGraphHistory(PRICE_HISTORY_DEFAULT_RANGE);'),
    page.indexOf('fetchCardSales(cardId, { slices: true })'),
  );
  // The cached session can say Silver at the first paint and the confirmed
  // profile can arrive after it: the window is read at that moment and its
  // lines join the graph in one draw.
  assert.match(gate, /createEffect\(accountSilver, \(silver\) => \{\n\s*if \(silver\) askGraphHistory\(untrack\(graphRange\)\);/);
  // 'sold' is the state nobody but Silver is in: the graph draws with the
  // sales, not 1.5s after them waiting for a read that is never coming.
  assert.match(gate, /if \(!accountSilver\(\)\) return 'sold';/);
  assert.match(gate, /if \(state !== 'history'\) \{\n\s*setGraphDrawn\(true\);/);
});

test('the desk peeks the persisted history cache, stale included, and redraws only on new data', () => {
  const history = page.slice(page.indexOf('const graphHistoryKey'), page.indexOf('const graphRangeProps'));
  assert.match(page, /import \{ peekCardPriceHistory, rememberStaleCardPriceHistory, saveCardPriceHistory \} from '@market\/price-history-cache\.js';/);
  // The window is read for the facet the desk plots: a `fields=graph` answer
  // holds the TCGplayer series, the Cardmarket trend, the Cardmarket grade floor
  // and the Pokoin listings of that facet only.
  assert.match(history, /const readGraphHistory = \(range\) => \{\n\s*const reverse = untrack\(salesReverse\);\n\s*const facet = untrack\(graphFacet\);\n\s*const options = \{ reverse, condition: facet\.condition, language: facet\.language \};\n\s*return peekCardPriceHistory\(cardId, range, options\)\n\s*\|\| rememberStaleCardPriceHistory\(cardId, range, options\);\n\s*\};/);
  assert.match(page, /const \[priceHistory, setPriceHistory\] = createSignal\(\n\s*untrack\(accountSilver\) \? readGraphHistory\(PRICE_HISTORY_DEFAULT_RANGE\) : null,\n\s*\);/);
  assert.match(history, /const known = readGraphHistory\(range\);/);
  // A range button or the Reverse chip is the same read: cached paints at once,
  // uncached keeps the lines that are drawn until it answers. The facet is part
  // of the key, so the window is the part before it.
  assert.match(page, /createEffect\(graphHistoryKey, \(key\) => \{\n\s*if \(key\) askGraphHistory\(key\.slice\(cardId\.length \+ 1\)\.split\('\|'\)\[0\]\);/);
  // Identical data does not re-render a graph the cache already drew.
  assert.match(page, /setPriceHistory\(\(prev\) => \(prev && JSON\.stringify\(prev\) === JSON\.stringify\(entry\) \? prev : entry\)\);/);
});

test('the desk facet is asked for, keyed and named by one selection', () => {
  const block = page.slice(
    page.indexOf('const graphFacet'),
    page.indexOf('askGraphHistory(PRICE_HISTORY_DEFAULT_RANGE);'),
  );
  // The chips decide what is asked. `salesCondition`/`salesLanguage` are the two
  // signals the desk keeps in step with `pickedCond()`/`pickedLang()` — read
  // here because the history is drawn above the chips, where declaring the pick
  // would put it after the effect that must read it.
  assert.match(page, /const graphFacet = \(\) => pkOfferFacet\(\n\s*\(condAny\(\) \|\| salesCondition\(\)\) \? salesCondition\(\) : undefined,\n\s*\(langAny\(\) \|\| salesLanguage\(\)\) \? salesLanguage\(\) : undefined,\n\s*\);/);
  // An empty mirror is the desk before its chip effect has run, not a released
  // chip: the first frame is the default selection, the window the warm stored.
  assert.match(page, /const \[condAny, setCondAny\] = createSignal\(false\);/);
  assert.match(page, /setSalesCondition\(cond\);\n\s*setSalesLanguage\(code\);/);
  assert.match(page, /import \{\n\s*PRICE_HISTORY_DEFAULT_RANGE,\n\s*fetchCardPriceHistory,\n\s*pkOfferFacet,/);
  assert.ok(
    page.indexOf('const graphFacet') < page.indexOf('createEffect(graphHistoryKey'),
    'the facet is declared before the effect that reads it (Solid 2: TDZ)',
  );
  assert.doesNotMatch(block, /pickedCond\(\)|pickedLang\(\)/);
  // One facet through the read: the key, the request, the cache and the entry.
  assert.match(block, /const graphAskKey = \(range, reverse, facet\) => `\$\{cardId\}\|\$\{range\}\|\$\{reverse \? 'r' : 'n'\}\|\$\{facet\.condition\}\.\$\{facet\.language\}`;/);
  assert.match(block, /const options = \{ reverse, condition: facet\.condition, language: facet\.language \};/);
  assert.match(block, /const bounds = \{\n\s*\.\.\.priceHistoryRange\(range, new Date\(\)\.toISOString\(\)\.slice\(0, 10\)\),\n\s*reverse,\n\s*cmCondition: options\.condition,\n\s*cmLanguage: options\.language,\n\s*pkCondition: options\.condition,\n\s*pkLanguage: options\.language,\n\s*\};/);
  assert.match(block, /saveCardPriceHistory\(cardId, range, entry, options\);/);
  assert.match(block, /condition: options\.condition,\n\s*language: options\.language,/);
  // Pressing a grade or a language chip is another window on the one path the
  // range buttons already use: the guard asks once per window, a cached window
  // paints at once and is still re-read, and the lines drawn stay until it
  // answers. Nothing here is a second read, a second cache or a second draw.
  assert.match(block, /if \(disposed \|\| graphHistoryAsked === askedFor\) return;/);
  assert.match(block, /const known = readGraphHistory\(range\);/);
  // Silver owns all of it: without the gate the facet asks nothing and writes
  // nothing, exactly as the window and the foil facet already did.
  assert.match(block, /if \(!untrack\(accountSilver\)\) return;/);
  assert.equal((page.match(/fetchCardPriceHistory\(/g) || []).length, 1, 'the one history read is the gated one');
});

test('a sold re-read that changed nothing does not re-plot the graph', () => {
  // PH-R034 P6: every desk visit re-reads the sold slices, and writing a fresh
  // array for the answer that is already drawn recomputed `soldGraphView` and
  // re-rendered the whole SVG. This is the history write's own rule, on the sold
  // line: the desk keeps the array it painted when the new one plots the same.
  assert.match(page, /import \{ sameSoldSlices, soldGraphView, soldTraitsForGraphDay \} from '@market\/sold-sales\.js';/);
  const guard = page.slice(page.indexOf('function showSalesSlices('), page.indexOf('fetchCardSales(cardId, { slices: true })'));
  assert.match(guard, /setSalesSlices\(\(prev\) => \(sameSoldSlices\(prev, slices\) \? prev : slices\)\);/);
  assert.equal((page.match(/setSalesSlices\(/g) || []).length, 1, 'the signal is written from the guard alone');
  // Every arrival path goes through it, and none of them stops the revalidation:
  // the answer is still stored, only the redraw stands down.
  const read = page.slice(page.indexOf('fetchCardSales(cardId, { slices: true })'), page.indexOf('function showVersionSet'));
  assert.doesNotMatch(read, /setSalesSlices\(/);
  assert.match(read, /if \(!peekCardSales\(cardId\)\) showSalesSlices\(\[\]\);/);
  assert.ok(read.indexOf('saveCardSales(cardId, data.slices)') < read.indexOf('showSalesSlices(data.slices)'), 'stored, then painted');
  assert.match(read, /showSalesSlices\(stale\?\.slices \?\? \[\]\);/);
  // P6 stops at the plot: the draw-once rule, its cap and the Silver gate belong
  // to the history path and an equality guard must not reach them.
  assert.doesNotMatch(guard, /graphDrawn|accountSilver|GRAPH_HISTORY_WAIT_MS|priceHistory/);
});

test('a cached window is still re-read: the cache paints the first frame, not the data', () => {
  const asked = page.slice(
    page.indexOf('function askGraphHistory'),
    page.indexOf('askGraphHistory(PRICE_HISTORY_DEFAULT_RANGE);'),
  );
  const between = asked.slice(asked.indexOf('readGraphHistory(range)'), asked.indexOf('fetchCardPriceHistory('));
  assert.ok(between.length > 20, 'the cache read and the API read sit in the same call');
  // No early return between them: a card seen once keeps drawing, but never
  // keeps showing what it knew for the next 15 days.
  assert.doesNotMatch(between, /\breturn\b/);
  assert.match(between, /setPriceHistory\(known\);/);
  assert.match(asked, /fetchCardPriceHistory\(cardId, bounds\)/);
  // One read per card and window per page view, whether or not it was cached.
  assert.match(asked, /if \(disposed \|\| graphHistoryAsked === askedFor\) return;/);
  // PH-R009 round 2: the first call runs in the component scope, where Solid 2
  // refuses a signal write (WRITE_OWNED_SCOPE), and its cached entry is exactly
  // what the signal was initialised with: only a different window ever sets.
  assert.match(
    asked,
    /if \(known && known !== untrack\(priceHistory\) && untrack\(graphHistoryKey\) === askedFor\) setPriceHistory\(known\);/,
  );
  const firstWrite = between.slice(between.indexOf('const known'));
  assert.ok(!/setPriceHistory\((?!known\))/.test(firstWrite), 'nothing else is written before the fetch');
});

test('long windows read their dates with the year', () => {
  const graph = fs.readFileSync(new URL('../components/desk/SoldPriceGraph.jsx', import.meta.url), 'utf8');
  // The drawn window decides: past 300 days, or first and last day across New Year.
  assert.match(graph, /const withYear = soldGraphSpansYears\(start, end\);/);
  assert.match(graph, /withYear,\s*firstLabel: formatSoldDayWithYear\(firstDay\.day, dateLocale, withYear\),\s*lastLabel: formatSoldDayWithYear\(lastDay\.day, dateLocale, withYear\),/);
  // Both tooltips name the year the same way.
  assert.match(graph, /formatSoldDayWithYear\(active\(\)\?\.day, geo\(\)\.dateLocale, geo\(\)\.withYear\)/);
  assert.match(graph, /<strong>\{formatSoldDayWithYear\(day\(\), geo\(\)\.dateLocale, geo\(\)\.withYear\)\}<\/strong>/);
});

test('tooltip rows: Pokoin only on the last day, and every row in the visitor currency', () => {
  const graph = fs.readFileSync(new URL('../components/desk/SoldPriceGraph.jsx', import.meta.url), 'utf8');
  const rows = fs.readFileSync(new URL('../../../market/src/sold-graph.js', import.meta.url), 'utf8');
  // A Pokoin value with no line of its own quotes today only: its row joins when
  // the guide stands on the last day of the drawn range, left out before that.
  // With a line the one source row already is the Pokoin row, so there is never
  // a second one.
  assert.match(graph, /const now = nowLine\(\) && nowOn\(\) && hoverDay\(\) && String\(hoverDay\(\)\) === String\(tipEndDay\(\)\)/);
  assert.match(graph, /\{ \.\.\.POKOIN_SOURCE, kind: 'now', value: nowValue\(\) \}/);
  // The rows format through the desk's row formatter when the desk gives one.
  assert.match(graph, /props\.formatRowPrice \? props\.formatRowPrice\(pkn\) \|\| formatValue\(pkn\) : formatValue\(pkn\)/);
  assert.match(page, /formatRowPrice=\{graphRowPrice\}/);
  // The desk gives it the buyer's own parts and currency; the shared formatter says
  // every positive price in the visitor's currency, the whole PKN number as the
  // desk's bracket only.
  assert.match(page, /const graphRowPrice = \(pkn\) => soldGraphRowPrice\(/);
  assert.match(page, /buyerParts\(pkn, true, pinnedCurrency\(\)\),\n\s*buyerCurrency\(pinnedCurrency\(\)\),/);
  assert.match(rows, /const whole = formatPkn\(Math\.round\(pkn\)\);/);
  assert.match(rows, /if \(parts\?\.local && parts\?\.pkn && local\) return `\$\{local\} \(\$\{whole\}\)`;/);
  assert.match(rows, /return local \|\| whole;/);
});

test('Pokoin is one line: its own history, with today as the last point', () => {
  const graph = fs.readFileSync(new URL('../components/desk/SoldPriceGraph.jsx', import.meta.url), 'utf8');
  const history = fs.readFileSync(new URL('../../../market/src/price-history.js', import.meta.url), 'utf8');
  // One key, labelled Pokoin, drawn from pokoin.days like every other source.
  assert.match(history, /export const POKOIN_SOURCE = \{\n\s*key: 'pokoin',\n\s*label: 'Pokoin',\n\s*short: 'PK',\n\s*color: 'var\(--yellow\)',\n\s*dashed: false,\n\s*gapDays: 3,/);
  assert.match(history, /pokoin: pokoinFacetMatches\(history\?\.pokoin, mine, foil\) \? pokoinAskDays\(history\?\.pokoin\) : \[\],/);
  assert.deepEqual(
    (history.match(/key: 'pokoin'/g) || []).length,
    1,
    'Pokoin is one source, not a line and a fourth key beside it',
  );
  assert.doesNotMatch(graph, /POKOIN_NOW_SOURCE|pokoin_now|Pokoin now/);
  // Today's value is that line's last point when the line stops today or
  // yesterday: one more plain segment in the line's own stroke…
  assert.match(graph, /const reachesNow = nowPt && bounds\(\) && pokoinLine\n\s*\? soldGraphNearDay\(pokoinLine\.days, bounds\(\)\.to, 1\)/);
  assert.match(graph, /const nowJoin = reachesNow \? join\(\[place\(reachesNow\), \[nowPt\.x, nowPt\.y\]\]\) : '';/);
  assert.match(graph, /join: row\.key === POKOIN_SOURCE\.key \? nowJoin : '',/);
  assert.match(graph, /<Show when=\{row\.join\}><polyline points=\{row\.join\} \/><\/Show>/);
  // …and where it does not reach, and with no Pokoin line at all, the drawing ends
  // with the line: no point geometry for today is returned, so nothing is drawn.
  assert.doesNotMatch(graph, /now: nowPt|joined:|now\(\)\.(x|y|joined)/);
  // Today's price is a plotted value, so the scale holds it and no key appears
  // twice: the value's own key is there only while there is no Pokoin line.
  assert.match(graph, /if \(nowOn\(\)\) values\.push\(nowValue\(\) \* factor\);/);
  assert.match(graph, /const nowLine = createMemo\(\(\) => \(nowValue\(\) && !sourceLines\(\)\.some\(\(row\) => row\.key === POKOIN_SOURCE\.key\)/);
  assert.match(graph, /const nowOn = createMemo\(\(\) => nowValue\(\) > 0 && shown\(POKOIN_SOURCE\.key\)\);/);
  // The desk hands the line over through the props the Silver gate guards: the
  // plot never reads the history, the cache or the live listings of its own, so
  // without Silver there is no Pokoin line, key or row either.
  assert.doesNotMatch(graph, /fetchCardPriceHistory|peekCardPriceHistory|priceSourceSeries|nativeLive/);
});

/**
 * PK-C056: the yellow line follows the desk's own selection. One pair of words —
 * the grade and the language the chips hold, which is what the headline price is
 * the cheapest listing of — is the key, the request, the cache entry and the facet
 * the drawn line is checked against. The labels stay `Pokoin`: the chips above the
 * plot already say what is picked.
 */
test('the Pokoin line is read for, keyed by and checked against the desk selection', () => {
  const graph = fs.readFileSync(new URL('../components/desk/SoldPriceGraph.jsx', import.meta.url), 'utf8');
  const block = page.slice(page.indexOf('const graphFacet'), page.indexOf('askGraphHistory(PRICE_HISTORY_DEFAULT_RANGE);'));
  const sources = page.slice(page.indexOf('const graphSources'), page.indexOf('const graphNowPoint'));
  // One selection through the read: the window key, the Pokoin params of the ask,
  // the entry it is stored under and the facet the entry is written with.
  assert.match(block, /const options = \{ reverse, condition: facet\.condition, language: facet\.language \};/);
  assert.match(block, /pkCondition: options\.condition,\n\s*pkLanguage: options\.language,\n\s*\};/);
  assert.match(block, /saveCardPriceHistory\(cardId, range, entry, options\);/);
  assert.match(block, /condition: options\.condition,\n\s*language: options\.language,/);
  // Pressing a chip is another window on the one path the range buttons use, so
  // the graph refetches exactly the way the Cardmarket offers line already does.
  assert.match(page, /createEffect\(graphHistoryKey, \(key\) => \{/);
  // The line is drawn from the answer's own facet, not from wherever the chips
  // moved while it loaded: a stale window keeps its other lines and is no Pokoin
  // line, and the words beside it are still the one word `Pokoin`.
  assert.match(sources, /pkCondition: priceHistory\(\)\?\.condition,\n\s*pkLanguage: priceHistory\(\)\?\.language,/);
  assert.match(graph, /label: String\(row\.label \|\| row\.key\)/);
  // The last point is the headline listing of the pick, and no listing of the
  // pick is no last point — the 0 the plot already draws nothing for.
  assert.match(page, /const dealPick = createMemo\(\(\) => \(offersReady\(\) \? matchDeal\(dealRows\(\), pickedLang\(\), pickedCond\(\), card\(\)\) : null\)\);/);
  assert.match(page, /const graphNowPoint = \(\) => \(graphDrawn\(\) && accountSilver\(\) \? Number\(dealPick\(\)\?\.pricePkn\) \|\| 0 : 0\);/);
  assert.match(graph, /const nowValue = createMemo\(\(\) => \(Number\(props\.nowPoint\) > 0 \? Number\(props\.nowPoint\) : 0\)\);/);
});

test('on a narrow panel the keys span it and drop the picked key without overlays', () => {
  const graph = fs.readFileSync(new URL('../components/desk/SoldPriceGraph.jsx', import.meta.url), 'utf8');
  const css = fs.readFileSync(new URL('../../../market/src/styles.css', import.meta.url), 'utf8');
  // The panel's measured width decides, like the short key labels do.
  assert.match(graph, /'is-narrow': narrow\(\)/);
  assert.match(css, /\.sold-graph\.is-narrow \.sold-graph-topline \{ left: 0\.5rem; right: 0\.5rem; \}/);
  assert.match(css, /\.sold-graph\.is-narrow \.sold-graph-topline \.sold-graph-legend \{ gap: 0\.16rem 6px; \}/);
  assert.match(css, /\.sold-graph\.is-narrow \.sold-graph-range \{ padding: 0 5px; \}/);
  // Without overlays the desk chips right above say what is plotted; with them the picked key stays.
  assert.match(graph, /<Show when=\{!narrow\(\) \|\| overlays\(\)\.length\}>\s*<span class=\{\['sold-graph-key is-picked'/);
  // Keys that still overflow fade at their right edge, over the panel background.
  assert.match(graph, /'is-overflow': keysOverflow\(\)/);
  assert.match(graph, /legendEl\.scrollWidth > legendEl\.clientWidth/);
  assert.match(css, /\.sold-graph-legend\.is-overflow \{[^}]*mask-image: linear-gradient\(to right, #000 calc\(100% - 16px\), transparent\);/);
});

/**
 * PH-R034 P8 (N11): `later` gates the "All <name>" rail and the catalog fold, and
 * the desk remounts on every arrow press. Raised a frame and a task after each
 * mount, it tore a rail down and rebuilt it on a step — for a neighbour whose page
 * the warm has already put in this device's cache, so nothing about it is late.
 */
test('a desk that mounted from a warm cache keeps its rail up', () => {
  const settled = page.slice(
    page.indexOf('onSettled(() => {'),
    page.indexOf('// Print nationality of the expansion fills a card without one.'),
  );
  assert.match(settled, /if \(cached\) \{\n\s*setLater\(true\);\n\s*\} else \{\n\s*laterFrame = requestAnimationFrame\(\(\) => \{/);
  // A cold desk still waits: a tile click must paint the desk above the fold first,
  // and that is what the frame and the task exist for.
  assert.match(settled, /laterTimer = window\.setTimeout\(\(\) => setLater\(true\), 0\);/);
  // `cached` is the desk's own warm-mount test, the one its neighbor remembrance
  // and its warm-on-paint already use.
  assert.equal((page.match(/\(cached\)/g) || []).length >= 3, true, 'the same test the desk paints from');
  // The teardown still cancels both, whoever raised the signal.
  assert.match(settled, /cancelAnimationFrame\(laterFrame\);/);
  assert.match(settled, /window\.clearTimeout\(laterTimer\);/);
  assert.equal((page.match(/<Show when=\{later\(\)\}>/g) || []).length, 1, 'one gate for the rail and the fold');
});

/**
 * PH-R034 P9 (N12): the live-listings handler returned as soon as the cell had no
 * rows — which is exactly the state P1 made paintable as an answer. A frame that
 * put the first listing on a card nobody was selling was thrown away, and the desk
 * kept saying "No listings yet." until some later read disagreed with it.
 */
test('a live listing frame lands on an empty cell whose answer is known', () => {
  const live = page.slice(
    page.indexOf('subscribeListingLive(cardId, (event) => {'),
    page.indexOf('      disposed = true;'),
  );
  assert.match(live, /if \(!shop\.offers\.length && !listingsKnown\(cardId\)\) return;/);
  assert.doesNotMatch(live, /if \(!shop\.offers\.length\) return;/, 'rows are no longer the only reason to listen');
  const steps = [
    'const plain = snapshot(shop.offers);',
    'const next = applyListingLive(plain, event);',
    'if (next === plain) return;',
    'setOffers(next);',
    'rememberListingRows(cardId, next);',
  ];
  let at = -1;
  for (const needle of steps) {
    const found = live.indexOf(needle);
    assert.ok(found > at, `${needle} comes after the step before it`);
    at = found;
  }
  assert.match(page, /import \{ listingsKnown, rememberListingRows \} from '@market\/listings-cache\.js';/);
  // One channel per desk, and it still closes with the desk.
  assert.equal((page.match(/subscribeListingLive\(/g) || []).length, 1, 'one channel per desk');
  assert.match(page, /import \{ applyListingLive, subscribeListingLive \} from '@market\/listing-live\.js';/);
  assert.match(page, /unsubscribe\?\.\(\);/);
});

/**
 * Solid 2 runs the first argument of createEffect, createMemo and createRenderEffect
 * when the call is made, so a value that argument calls has to be declared above it:
 * a `const` below is still in its temporal dead zone there and the page throws
 * (PRICE-04, the keys' overflow effect created above the `plot` it read). Reports
 * every such call of one component, so the next line added is held to it too.
 */
function createdBeforeItsDeclaration(src, componentName) {
  const from = src.indexOf(`export default function ${componentName}(`);
  const line = (at) => src.slice(0, at).split('\n').length;
  const pastQuoted = (i) => {                       // index after the '…', "…" or `…` starting at i
    const quote = src[i];
    let j = i + 1;
    while (j < src.length && src[j] !== quote) j += src[j] === '\\' ? 2 : 1;
    return j + 1;
  };
  const firstArgument = (open) => {                 // from the call's `(` to its top-level `,` or `)`
    let depth = 0;
    let i = open;
    while (i < src.length) {
      const c = src[i];
      if (c === "'" || c === '"' || c === '`') { i = pastQuoted(i); continue; }
      if (c === '/' && src[i + 1] === '/') { i = src.indexOf('\n', i); i = i < 0 ? src.length : i; continue; }
      if (c === '/' && src[i + 1] === '*') { i = src.indexOf('*/', i); i = i < 0 ? src.length : i + 2; continue; }
      if (c === '(' || c === '[' || c === '{') depth += 1;
      else if (c === ')' || c === ']' || c === '}') { if (depth === 1) return src.slice(open + 1, i); depth -= 1; }
      else if (c === ',' && depth === 1) return src.slice(open + 1, i);
      i += 1;
    }
    return src.slice(open + 1);
  };
  const declaredUnder = (name, after) => {          // `const name =` / `const [name` on the component's own line
    const at = src.slice(after).search(new RegExp(`\\n  const (?:\\[)?(?:[\\w$]+, )?${name.replaceAll('$', '\\$')}[ ,\\]=]`));
    return at < 0 ? null : after + at;
  };
  const late = [];
  for (const call of ['createEffect(', 'createMemo(', 'createRenderEffect(', 'createComputed(']) {
    for (let at = src.indexOf(call, from); at >= 0; at = src.indexOf(call, at + 1)) {
      const arg = firstArgument(at + call.length - 1);
      const used = [...new Set([...arg.matchAll(/(?:^|[^\w$.])([A-Za-z_$][\w$]*)\s*\(/g)].map((row) => row[1]))];
      for (const name of used) {
        if (arg.includes(`const ${name}`)) continue;   // the argument declares this one itself
        const under = declaredUnder(name, at);
        if (under !== null) late.push(`${call.slice(0, -1)} at line ${line(at)} calls ${name}, declared at line ${line(under)}`);
      }
    }
  }
  return late;
}

test('what the graph creates at mount reads only what it declared above', () => {
  const graph = fs.readFileSync(new URL('../components/desk/SoldPriceGraph.jsx', import.meta.url), 'utf8');
  assert.deepEqual(
    createdBeforeItsDeclaration(graph, 'SoldPriceGraph'),
    [],
    'these functions run when they are created, so every value they call is declared first',
  );
});

test('a sold day over the axis is an arrow that quotes its own price', () => {
  const graph = fs.readFileSync(new URL('../components/desk/SoldPriceGraph.jsx', import.meta.url), 'utf8');
  const rows = fs.readFileSync(new URL('../../../market/src/sold-graph.js', import.meta.url), 'utf8');
  const sheet = fs.readFileSync(new URL('../../../market/src/styles.css', import.meta.url), 'utf8');
  // The axis ignores a lone day over three times the median of its own line, so that
  // day draws clamped to the top edge — the same pixel as a day that sold for exactly
  // the ceiling. The graph asks the helper which points the axis cannot hold.
  assert.match(rows, /offScale: value > ceiling/);
  assert.match(graph, /^ {2}soldGraphOffScale,$/m);
  assert.match(graph, /soldGraphOffScale\(values, scale\.max\)\.forEach\(\(point, index\) => \{/);
  assert.match(graph, /Boolean\(offScale\.get\(row\)\)/);
  // An off-scale row gets the arrow; every other row keeps the dot it always had.
  assert.match(graph, /when=\{point\(\)\[2\]\}[\s\S]{0,120}fallback=\{\([\s\S]{0,400}'sold-graph-dot'/);
  const at = graph.indexOf('when={point()[2]}');
  const arrow = graph.slice(at, graph.indexOf('sold-graph-tip', at));
  assert.match(arrow, /<path/);
  assert.match(arrow, /'sold-graph-off is-active' : 'sold-graph-off'/);
  assert.match(sheet, /\.sold-graph-off \{/);
  assert.match(sheet, /\.sold-graph-off\.is-active \{/);
  // The tooltip quotes the row's own median, never the height it was pinned to.
  assert.match(graph, /const price = \(\) => \(active\(\) \? formatValue\(active\(\)\.medianPkn\) : ''\);/);
});

test('a deep link honours only a known URL condition / language (PH-C051 N5)', () => {
  // The URL facet goes through the EXACT canonical desk-code matchers, not the
  // lenient conditionTone / listingLanguageCode (which let "NM ZZZ" / "ENXYZ" pass).
  assert.match(page, /canonicalCondition,[\s\S]*?canonicalLanguage,[\s\S]*?\} from '@market\/card-desk\.js'/);
  assert.doesNotMatch(page, /import \{ conditionChipSrc, conditionTone, listingLanguageCode, publicListingSellerName, sellerHref \} from '@market\/listing-meta\.js'/);
  // Both the sell and the buy effect map searchParams straight through the matcher.
  assert.match(page, /const cond = canonicalCondition\(searchParams\.condition\);/);
  assert.match(page, /const lang = canonicalLanguage\(searchParams\.language\);/);
  assert.equal((page.match(/const cond = canonicalCondition\(searchParams\.condition\);/g) || []).length, 2);
  assert.equal((page.match(/const lang = canonicalLanguage\(searchParams\.language\);/g) || []).length, 2);
  // No raw / lenient URL read survives on either side.
  assert.doesNotMatch(page, /conditionTone\(raw/);
  assert.doesNotMatch(page, /listingLanguageCode\(raw/);
  assert.doesNotMatch(page, /const cond = String\(searchParams\.condition \|\| ''\)\.toUpperCase\(\);/);
});

test('a 404 desk hops once onto a moved card id before it says the card is missing', () => {
  const notFound = page.slice(
    page.indexOf('.catch((err) => {'),
    page.indexOf('if (!cached && !untrack(stubCard)) setError('),
  );
  assert.ok(notFound.includes('err.status === 404'), 'the 404 branch is the one under test');
  // Only this branch asks the moved read; the landing block keeps the strict one.
  assert.match(notFound, /fetchCanonicalPath\(cardId, \{ lang, moved: true \}\)\.then\(\(path\) => \{/);
  assert.match(notFound, /const moved = movedCardLocation\(cardId, path, \{ gameId: game\(\)\.id, search, hash, viaMove: reachedByMove \}\);/);
  assert.equal((page.match(/moved: true/g) || []).length, 1, 'no other caller opts into a moved id');
  assert.equal((page.match(/fetchCanonicalPath\(cardId, \{ lang \}\)/g) || []).length, 1, 'the landing block stays strict');
  // The only setError on this path sits inside missing(), so it is reached when the
  // read says there is no other desk.
  assert.equal(notFound.split('setError(').length - 1, 1);
  const missingBlock = notFound.match(/const missing = \(\) => \{[\s\S]*?\n        \};/)[0];
  assert.match(missingBlock, /setOwnerChoices\(owner\.choices\);/);
  assert.match(missingBlock, /setPage\(null\);/);
  assert.match(missingBlock, /setError\(err\.message \|\| 'Card not found\.'\);/);
  assert.match(notFound, /if \(!moved\) \{\n            missing\(\);/);
  assert.match(notFound, /\.catch\(missing\);/);
  // A late answer belongs to nobody once the desk is gone or moved to another card.
  const after = notFound.slice(notFound.indexOf('fetchCanonicalPath(cardId, { lang, moved: true })'));
  assert.match(after, /if \(disposed\) return;/);
  assert.match(after, /if \(untrack\(\(\) => String\(props\.cardId\)\) !== cardId\) return;/);
  assert.ok(
    after.indexOf('if (disposed) return;') < after.indexOf('window.location.replace(moved);'),
    'the guards run before the navigation',
  );
  assert.ok(
    after.indexOf('if (untrack(() => String(props.cardId)) !== cardId) return;') < after.indexOf('window.location.replace(moved);'),
    'the id check runs before the navigation',
  );
  // Exactly one navigation, always a document load: no in-app canonicalize here.
  assert.equal((after.match(/window\.location\.replace\(moved\);/g) || []).length, 1);
  assert.doesNotMatch(after, /replaceToCanonical/);
  assert.doesNotMatch(after, /cleanPath\(/);
  assert.match(after, /markCardMoveHop\(\);\n          window\.location\.replace\(moved\);/);
  assert.match(page, /const reachedByMove = takeCardMoveHop\(\);/);
  // Every sessionStorage touch is guarded: a browser without it just has no loop guard.
  assert.match(page, /function takeCardMoveHop\(\) \{\n  try \{/);
  assert.match(page, /const seen = window\.sessionStorage\.getItem\(CARD_MOVE_HOP\) === '1';\n    window\.sessionStorage\.removeItem\(CARD_MOVE_HOP\);\n    return seen;\n  \} catch \{/);
  assert.match(page, /function markCardMoveHop\(\) \{\n  try \{\n    window\.sessionStorage\.setItem\(CARD_MOVE_HOP, '1'\);\n  \} catch \{/);
  assert.equal((page.match(/window\.sessionStorage/g) || []).length, 3, 'no unguarded storage read');
  assert.match(page, /import \{ movedCardLocation, ownerGameChoice \} from '@market\/card-response\.js';/);
});

test('a listings read that rejects fails the cell, not the market', () => {
  // The old catch only said `ready`, so a refused read painted "No listings yet."
  // — a sentence about the market, from a page that never asked it.
  assert.match(page, /const \[listingsFailed, setListingsFailed\] = createSignal\(false\);/);
  const mount = page.slice(
    page.indexOf('refreshListings(listingsSeq, PREFETCH_FRESH_MS).catch('),
    page.indexOf('refreshListings(listingsSeq, PREFETCH_FRESH_MS).catch(') + 220,
  );
  assert.match(mount, /setOffersReady\(true\);\n\s*setListingsFailed\(true\);/);
  // The preview pile is the desk's own fixture, so it has nothing to fail.
  const previewArm = page.slice(page.indexOf('if (deskPreview) {'), page.indexOf('} else {\n    refreshListings('));
  assert.doesNotMatch(previewArm, /setListingsFailed/);
  // An answer, empty or not, clears the failure.
  assert.match(page, /setOffersReady\(true\);\n\s*setListingsFailed\(false\);/);
  const retry = page.slice(page.indexOf('function retryListings()'), page.indexOf('function replaceToCanonical('));
  assert.match(retry, /listingsSeq \+= 1;/);
  assert.match(retry, /refreshListings\(seq\)/);
  assert.match(retry, /setListingsPending\(true\);/);
  assert.match(retry, /setListingsPending\(false\);/);
  assert.match(page, /<CheapestListings\n[\s\S]*?failed=\{listingsFailed\(\)\}\s*pending=\{listingsPending\(\)\}\s*onRetry=\{retryListings\}/);
});

test('the listings cell distinguishes an empty market from a read that failed', () => {
  const rows = fs.readFileSync(new URL('../components/deal/CheapestListings.jsx', import.meta.url), 'utf8');
  const cell = rows.slice(rows.indexOf('when={rows().length}'), rows.indexOf('<div class="cell-rows">'));
  // The failed arm comes first, and the empty answer keeps its old sentence.
  assert.match(cell, /props\.failed/);
  assert.ok(cell.indexOf('Listings unavailable.') < cell.indexOf('No listings yet.'), 'failure before the empty line');
  assert.match(cell, /data-testid="desk-listings-retry"/);
  assert.match(cell, /disabled=\{Boolean\(props\.pending\)\}/);
  assert.match(cell, /onClick=\{\(\) => props\.onRetry\(\)\}/);
  assert.match(cell, /Try again/);
  // Both still wait for `ready`, so a read in flight says neither sentence.
  assert.match(cell, /when=\{props\.ready\} fallback=\{<p class="status"> <\/p>\}/);
});

test('a sold read that fails says the prices are out, not that the card never sold', () => {
  // The read is a function now, because the desk has to be able to ask it again.
  assert.match(page, /function readSales\(\) \{/);
  assert.match(page, /readSales\(\);/);
  const read = page.slice(page.indexOf('function readSales()'), page.indexOf('function showVersionSet'));
  assert.match(read, /if \(disposed \|\| peekCardSales\(cardId\)\) return;\n\s*const stale = rememberStaleCardSales\(cardId\);\n\s*showSalesSlices\(stale\?\.slices \?\? \[\]\);\n\s*setSalesFailed\(true\);/);
  assert.match(read, /setSalesFailed\(false\);\n\s*if \(!Array\.isArray\(data\?\.slices\)\)/);
  const label = page.slice(page.indexOf('const graphEmptyLabel = () => {'), page.indexOf('const graphEmptyLabel = () => {') + 400);
  assert.match(label, /if \(salesFailed\(\)\) return 'Sold prices unavailable\.';/);
  // A real empty series keeps the sentences it always had, below the failure arm.
  assert.match(label, /return `No \$\{graphMissing\(\)\.join\(' · '\)\} sales yet`;/);
  assert.match(label, /`No \$\{pickedLabel\(\)\} sales yet`/);
  const graph = page.slice(page.indexOf('<SoldPriceGraph'), page.indexOf('<div class="desk-form">'));
  assert.match(graph, /<Show when=\{salesFailed\(\)\}>[\s\S]*?data-testid="desk-sales-retry"[\s\S]*?onClick=\{readSales\}/);
});

test('coming back online retries the failed sections once, and the listener leaves', () => {
  const settled = page.slice(page.indexOf('const unsubscribe = subscribeListingLive('), page.indexOf('// Print nationality of the expansion'));
  assert.match(settled, /window\.addEventListener\('online', retryFailedSections\)/);
  assert.match(settled, /window\.removeEventListener\('online', retryFailedSections\)/);
  assert.equal((settled.match(/addEventListener\('online'/g) || []).length, 1, 'one listener for the desk');
  const handler = settled.slice(settled.indexOf('const retryFailedSections = () => {'), settled.indexOf("window.addEventListener('online'"));
  assert.match(handler, /if \(listingsFailed\(\)\) void retryListings\(\);/);
  assert.match(handler, /if \(salesFailed\(\)\) readSales\(\);/);
  assert.match(handler, /if \(buy\.error\(\)\) void buy\.reload\(\{ fresh: true \}\);/);
  // It waits for the failure: a healthy desk does not re-read on a blip.
  assert.match(handler, /if \(listingsFailed\(\)\)/);
  assert.ok(settled.indexOf('window.addEventListener') < settled.indexOf('return () => {'), 'the listener is added before its cleanup');
});

test('a route id that cannot be a card keeps its URL and is not found', () => {
  // No address-bar rewrite for a value that is not a card id: `/cards/0` and a
  // made-up 999 stamp stay exactly where the visitor put them.
  const redirect = page.slice(page.indexOf('const idKey = createMemo('), page.indexOf('onSettled(() => () => {'));
  assert.match(redirect, /if \(raw === real\) return;\n\s*\/\/[^\n]*\n\s*\/\/[^\n]*\n\s*if \(!isPublicCardId\(raw\)\) return;/);
  // The desk is not-found from the first frame, because no stub paints for it.
  assert.match(page, /const \[error, setError\] = createSignal\(isPublicCardId\(cardId\) \? '' : 'Card not found\.'\);/);
  // A 400 is the API saying the same thing a 404 does.
  assert.match(page, /if \(err\.status === 404 \|\| err\.status === 400\) \{/);
  // The not-found branch is a page a crawler must not keep.
  const missing = page.slice(page.indexOf('<Match when={error() && !page()?.card}>'), page.indexOf('<Match when={!page()?.card && !stubCard()}>'));
  assert.match(missing, /<SeoHead[^>]*noindex/);
});

test('the desk id is the route value, decoded only when it is a real stamp', () => {
  const desk = page.slice(page.indexOf('export default function Card()'), page.indexOf('function CardDesk(props)'));
  assert.match(desk, /const cardId = \(\) => routeCardId\(params\.cardId\);/);
  assert.doesNotMatch(desk, /realPublicCardId\(params\.cardId\)/);
  assert.match(page, /import \{[^}]*\brouteCardId\b[^}]*\} from '@market\/card-stub\.js'/);
  // Every desk id — the key, the hop comparison, the mount — comes from that one
  // reader, so no arm of the page can disagree about which card is showing.
  assert.match(desk, /const deskKey = createMemo\(\(\) => `\$\{lang\(\)\}:\$\{cardId\(\)\}`\);/);
  assert.match(desk, /const idKey = createMemo\(\(\) => `\$\{params\.cardId\}\|\$\{cardId\(\)\}`\);/);
});

// PH-C072: the card desk never says Pokoin buys the card, and Sell now exists only
// where a buyer's own offer can actually be filled. The rule itself is unit-tested
// as behaviour in market/src/buy-orders.test.js (sellIntoProblem); these pins are
// that the desk uses it in all four of its sell surfaces.
test('the sell strip names the buyer offer and never Pokoin (PH-C072)', () => {
  const sell = page.slice(page.indexOf('const sellNowBid = () =>'), page.indexOf('// PH-C051 D9:'));
  assert.ok(sell.length > 100, 'the sell block exists');
  // The gate is a buyer's offer for the chips' facet; without one there is no row,
  // so no Pokoin price and no starting offer reaches a sentence on the desk.
  // A book read that failed says it is unavailable, never that nobody offered.
  // PH-R152: and a book that has not answered yet is neither — the strip is told
  // it is waiting, so it keeps the button and says nothing.
  assert.match(sell, /const sellNowPending = \(\) => !buy\.known\(\) && !buy\.error\(\);/);
  assert.match(sell, /const sellNowProblem = \(\) => \(sellNowPending\(\) \? '' : buy\.error\(\) \|\| sellIntoProblem\(sellNowBid\(\), buy\.mine\(\)\)\);/);
  assert.match(sell, /const sellNowRow = \(\) => \(sellNowProblem\(\) \? null : sellNowBid\(\)\);/);
  assert.match(sell, /if \(!row\) return '';/);
  // The one note left is the buyer's, in the seller's own currency.
  assert.match(sell, /`Best offer for \$\{shownCond\(\)\} · \$\{shownLang\(\)\} is \$\{offerPriceLabel\(row\.best_price_pkn, buyerCurrency\(pinnedCurrency\(\)\) \|\| 'PKN'\)\}`/);
  assert.doesNotMatch(sell, /`[^`]*Pokoin|house/);
  // The strip is handed both halves: the press when there is one, the reason when not.
  assert.match(page, /sellNowProblem=\{sellNowProblem\(\)\}/);
  assert.match(page, /sellNowPending=\{sellNowPending\(\)\}/);
  assert.match(page, /onSellNow=\{sellNowTarget\(\) \? \(\) => buy\.pickSell\(sellNowTarget\(\)\) : undefined\}/);
});

// PH-R152: the strip's three states, in one order and from one book. A read that
// failed is a claim the desk can make, so it is said whatever the book holds; a
// book that has not answered is no claim at all, so the strip is silent and keeps
// its button; only a book that has answered may say nobody offered.
test('the sell strip is silent until the buy offers have answered (PH-R152)', () => {
  const sell = page.slice(page.indexOf('const sellNowBid = () =>'), page.indexOf('// PH-C051 D9:'));
  // Waiting means the book has not answered and nothing has failed.
  assert.match(sell, /const sellNowPending = \(\) => !buy\.known\(\) && !buy\.error\(\);/);
  // The failure outranks the wait, and the wait blanks the sentence entirely.
  assert.match(sell, /sellNowPending\(\) \? '' : buy\.error\(\) \|\| sellIntoProblem\(/);
  // With no sentence there is no reason for the strip to name, and no row to sell
  // into: the button stays on the strip because the desk says it is waiting.
  assert.match(sell, /const sellNowRow = \(\) => \(sellNowProblem\(\) \? null : sellNowBid\(\)\);/);
  // The wait travels to the strip as its own value, never as a second rule.
  assert.match(page, /sellNowPending=\{sellNowPending\(\)\}/);
  const form = fs.readFileSync(new URL('../components/desk/ListingForm.jsx', import.meta.url), 'utf8');
  assert.match(form, /<Show when=\{props\.onSellNow \|\| props\.sellNowProblem \|\| props\.sellNowPending\}>/);
  assert.match(form, /aria-describedby=\{props\.sellNowProblem \? sellHintId : undefined\}/);
});

test('a ?sell=1 deep link opens Quick Sell only on a buyer offer', () => {
  const deep = page.slice(page.indexOf('let sellDeepLinkFired = false;'), page.indexOf('// PH-C051: a CardTrader-cheapest Ask tile'));
  assert.ok(deep.length > 200, 'the sell deep link exists');
  // The carried facet sells into its buyer offer, or the chips' buyer offer; a book
  // with neither leaves the dialog closed, exactly as the disabled button does.
  assert.match(deep, /sellTarget\(sellableBid\(buy\.book\(\), buy\.mine\(\), facets\)\)/);
  assert.doesNotMatch(deep, /\|\| \{ house: true \}|Pokoin/);
  assert.match(deep, /if \(!target\) return;/);
});

test('signed out, a Sell press still walks into the sign-in route', () => {
  // PH-C072 keeps this path as it was: the desk still opens Quick Sell on a buyer
  // offer, and the dialog itself is what sends the seller to sign in — so the
  // button is not disabled for being signed out, and nothing is claimed about
  // Pokoin buying the card.
  assert.match(page, /<QuickSellDialog\n\s+target=\{pick\}[\s\S]*?fromPath=\{fromPath\(\)\}/);
  const dialog = fs.readFileSync(new URL('../components/buysell/QuickSellDialog.jsx', import.meta.url), 'utf8');
  assert.match(dialog, /function toSignIn\(\) \{\n\s*navigate\(authFrom\(props\.fromPath \|\| '\/marketplace'\)\);\n\s*\}/);
  assert.match(dialog, /if \(!signedIn\(\)\) \{\n\s*toSignIn\(\);\n\s*return;\n\s*\}/);
  assert.match(dialog, /if \(!token\) \{\n\s*toSignIn\(\);\n\s*return;\n\s*\}/);
});
