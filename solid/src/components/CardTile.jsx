import { Show, createEffect, createSignal, onCleanup } from 'solid-js';
import { isFeatureAlbumArt, isLandscapePrintName, resolveArtLayout } from '@market/art-cut.js';
import { albumShadeStyle } from '@market/art-shade.js';
import { createAskFlow } from '@market/cart-add.js';
import { cardHref, deskArtUrl, formatPkn, imageSrc, rememberCardId } from '@market/api.js';
import { cardReference, writeListingDrag } from '@market/chat-listing.js';
import { displayName, isSingleKind, printingIdentity } from '@market/identity.js';
import { conditionChipColors, conditionTone, listingLanguageFlag } from '@market/listing-meta.js';
import { askHalf, bidFromCard, buyQuery, quoteAmount, sellQuery, trendFromCard } from '@market/tile-quote.js';
import { tileOfferPricePkn, tilePricePkn } from '@market/pkn.js';
import { cardImageAlt } from '@market/seo.js';
import { Action, track } from '@market/track.js';
import { handOffCard } from '../lib/card-handoff.js';
import { buyerCurrency, buyerParts, visitorParts } from '../stores/buyer.js';
import { buyerPending } from '../stores/buyer.js';
import { priceUnit } from '../stores/price-unit.js';
import { addCartItem } from '../stores/cart.js';
import ArtworkZoom from './ArtworkZoom.jsx';
import CardArt from './CardArt.jsx';
import { useCardSelect } from './CardSelectGrid.jsx';
import PriceStack from './PriceStack.jsx';
import { gameHref } from '@market/game.js';

const TREND_FACET_WORDS = {
  NM: 'near mint',
  ALL: 'all conditions and languages',
  EN: 'English',
  JP: 'Japanese',
  ZH: 'Chinese',
};

/**
 * Grid / rail / list tile. A plain anchor:
 * the router claims the click and intent-preloads the desk chunk + data on
 * hover, focus or touchstart. Inside a CardSelectGrid, Ctrl/Cmd/Shift-click
 * selects instead of opening, and dragging a selected tile carries the whole
 * selection. The list layout (set desk list view) zooms the full scan on hover.
 *
 * PH-C051 — a SINGLE card in the grid/rail layout becomes a stock quote: the
 * picture with a compact condition-tinted Buy pill (flag + label + price + currency on one line) at the
 * lower left, the Bid half at the right, and a trend chip top-right. Buy is the
 * cheapest listing a buyer can act
 * on, every game: a cart-addable one (native Pokoin + CardTrader seller-import)
 * is ONE concrete listing — added by id
 * (only if its price is unchanged; a repriced/vanished listing refreshes the pill
 * and says so instead of adding). When the cheapest is instead a redirect-only
 * CardTrader-live offer, that side is a LINK to the desk buy flow at that price —
 * never a button that adds something else and never "Last sold". With nothing to
 * act on it is static and reads "Last sold" / "No offers". The offer count and the
 * listing facet are not painted on the face; they ride in the accessible name and
 * the tooltip.
 * The trend chip is the near-mint sold median of the card's own language over the last
 * month, or — where that market is empty — the same month measured over every condition
 * and language. The facet printed beside the figure says which one it is, and the chip
 * appears only where the producer shipped that evidence (`trendFromCard`).
 * Bid is a real link to the desk's sell flow carrying the best buy offer's facet.
 * Sealed products, album (cut) tiles, list rows and bundles keep their text
 * footer. The tile uses no router hook, so it renders on the landing island too.
 */
export default function CardTile(props) {
  const card = () => props.card;
  const cut = () => Boolean(props.cut);
  const list = () => props.layout === 'list';
  const pricePkn = () => tilePricePkn(card());
  const price = () => formatPkn(pricePkn());
  const identity = () => printingIdentity(card());
  const landscape = () => cut() && isLandscapePrintName(card().name);
  const artLayout = () => (cut() ? resolveArtLayout(card()) : 'window');
  const item = () => cut() && artLayout() === 'item';
  const tall = () => cut() && !landscape() && isFeatureAlbumArt(card());
  const hero = () => imageSrc(card(), 'hero');
  const art = () => (cut() ? hero() : imageSrc(card(), list() ? 'hero' : 'grid'));
  const eagerLimit = () => props.eagerLimit ?? 8;
  const eager = () => eagerLimit() > 0 && props.rank != null && props.rank < eagerLimit();
  const select = useCardSelect();
  const picked = () => Boolean(select?.isSelected(card()?.id));

  // PH-C051 quote rendering applies to plain grid/rail tiles of single cards.
  const quote = () => !list() && !cut() && isSingleKind(card());
  const preferPkn = () => priceUnit() === 'pkn';
  // The viewer's fiat is unknown until the signed-in buyer's country lands; PKN
  // and an explicit `currency` prop are always ready. Hide the local amount
  // until then so the bar never flashes EUR before the real currency.
  const currencyReady = () => Boolean(props.currency) || !buyerPending();
  const viewerCurrency = () => props.currency || buyerCurrency() || 'EUR';
  const opts = () => ({ preferPkn: preferPkn(), currency: viewerCurrency(), currencyReady: currencyReady() });

  // The ask listing shown / added is overridable after a click (D1/D2): a
  // repriced or vanished listing refreshes the half in place.
  const [askOverride, setAskOverride] = createSignal(null);
  const [busy, setBusy] = createSignal(false);
  const [note, setNote] = createSignal('');
  let noteTimer = 0;
  onCleanup(() => clearTimeout(noteTimer));
  function flash(message, ms = 1600) {
    setNote(message);
    clearTimeout(noteTimer);
    noteTimer = setTimeout(() => setNote(''), ms);
  }
  const quoteCard = () => (askOverride() ? { ...card(), ...askOverride() } : card());
  const askView = () => askHalf(quoteCard(), opts());
  // The Buy pill wears the concrete offer's condition colour, exactly like the
  // listing condition chip. Missing/unknown keeps the safe red (no grade claimed).
  const askColors = () => conditionChipColors(askView().condition);
  const askTone = () => conditionTone(askView().condition) || 'fallback';
  // A real offer (native ask or CardTrader link) carries its own language flag;
  // a missing language draws none. Static captions stay flag-free.
  const askFlag = () => {
    const view = askView();
    if (view.kind !== 'ask' && view.kind !== 'link') return null;
    return listingLanguageFlag(view.language);
  };
  const bidView = () => bidFromCard(card());
  const bidAmount = () => (bidView() ? quoteAmount(bidView().pricePkn, opts()) : null);
  const trend = () => trendFromCard(card());
  // A trend chip is drawn only for a real non-zero move (unknown or 0 → none).
  const showTrend = () => trend() != null;
  // The chip is the arrow, the figure and the facet it measured; the month and the
  // sale-day evidence ride in the accessible name and the tooltip.
  function trendName() {
    const t = trend();
    const move = `${t.dir === 'up' ? 'Up' : 'Down'} ${Math.abs(t.pct)}`;
    // A near-mint chip names the condition AND the language; the pooled fallback has
    // no language to name, and its own condition already says all of them.
    const spoken = t.language
      ? `${TREND_FACET_WORDS[t.condition]} ${TREND_FACET_WORDS[t.language]}`
      : TREND_FACET_WORDS[t.condition];
    const written = t.language
      ? `${TREND_FACET_WORDS[t.condition]}, ${TREND_FACET_WORDS[t.language]}`
      : TREND_FACET_WORDS[t.condition];
    const days = `${t.recentDays} sale days against ${t.baselineDays} the month before`;
    return {
      label: `${move} percent over the last month, ${spoken}, ${days}`,
      title: `${move}% over the last month (${written}; ${days})`,
    };
  }
  const showBid = () => bidView() != null && bidAmount() != null;
  const deskUrl = () => gameHref(cardHref(card()));
  const sellHref = () => `${deskUrl()}${sellQuery(bidView() || {})}`;
  // CardTrader-cheapest Ask: a link into the desk buy flow, facet preselected when known.
  const askHref = () => `${deskUrl()}${buyQuery(askView())}`;

  createEffect(() => card(), () => { setAskOverride(null); setNote(''); });

  const askFlow = createAskFlow({ onAdd: addCartItem });

  let warmed = false;
  function prepare() {
    handOffCard(card());
    if (warmed) return;
    warmed = true;
    // The exact URL the desk scan asks for, so the desk reuses this download.
    const url = deskArtUrl(card());
    if (url) {
      const img = new Image();
      img.src = url;
    }
  }

  // `currency` pins the label to one local fiat (the public landing shows the visitor's currency).
  const parts = () => (props.currency ? visitorParts(pricePkn(), props.currency) : buyerParts(pricePkn()));
  // The tile price is the lowest ask across marketplaces, not a Pokoin offer
  // ("from" read as buyable here): the tooltip says which number it is.
  const fromOffer = () => tileOfferPricePkn(card()) != null;
  const priceTitle = () => (fromOffer() ? 'Lowest price listed across marketplaces' : 'Median sold price');
  const priceLabel = () => (price() ? <PriceStack parts={parts()} /> : 'Out of stock');

  function openDesk(event) {
    if (select && (event.metaKey || event.ctrlKey || event.shiftKey)) {
      event.preventDefault();
      select.click(card().id, event);
      return;
    }
    handOffCard(card());
    rememberCardId(card());
    track(props.action || Action.clickTile, card(), { resultRank: props.rank });
  }

  // Ask: add the exact listing the tile showed, without leaving the grid (D1).
  // A second click during the request is ignored (D3); the outcome flashes on
  // the button — "Added" on success, or the D1 message when it changed/vanished.
  async function onAsk(event) {
    event.preventDefault();
    event.stopPropagation();
    if (busy()) return;
    track(Action.buyIntent, card(), { resultRank: props.rank });
    setBusy(true);
    const res = await askFlow.run(quoteCard());
    setBusy(false);
    if (res.status === 'add') {
      flash('Added', 1400);
    } else if (res.status === 'changed' && res.listing) {
      setAskOverride({
        askListingId: String(res.listing.id),
        askPricePkn: Number(res.listing.pricePkn),
        askCondition: res.listing.condition,
        askLanguage: res.listing.language,
        offers: askView().offers || 1,
      });
      const shown = quoteAmount(res.pkn, opts());
      flash(shown ? `Price changed: ${shown.amount} ${shown.code}` : 'Price changed', 1800);
    } else {
      setAskOverride({ askListingId: '', askPricePkn: 0 });
      flash('No offers', 1600);
    }
  }

  // Bid: a real link to the desk's sell flow, carrying the best buy offer's own
  // facet so Quick Sell opens against THAT offer (D9). No router hook is needed
  // — an <a> works inside the app and on the router-less landing island (D4).
  function onBidSideEffects() {
    track(Action.sell, card(), { resultRank: props.rank });
    handOffCard(card());
    rememberCardId(card());
  }

  // Ask link (CardTrader-cheapest): same buy intent + preloads as the button, then
  // the anchor navigates to the desk buy flow — nothing is added on the tile.
  function onAskLink() {
    track(Action.buyIntent, card(), { resultRank: props.rank });
    handOffCard(card());
    rememberCardId(card());
  }

  const askName = () => {
    const view = askView();
    if (view.kind === 'ask' && view.hasAmount) {
      return `Buy from ${view.amount} ${view.code}, ${view.offers} offers, ${view.facet || 'any condition'}`;
    }
    if (view.kind === 'link' && view.hasAmount) {
      return `Cheapest on CardTrader: ${view.amount} ${view.code}, ${view.offers} offers — open the card to buy`;
    }
    if (view.kind === 'cardtrader' && view.hasAmount) {
      return `Cheapest on CardTrader: ${view.amount} ${view.code}, ${view.offers} offers`;
    }
    if (view.kind === 'sold') return 'No listing; shows the median sold price';
    return 'No offers on this card';
  };
  const bidName = () => {
    const amount = bidAmount();
    const bid = bidView();
    if (amount && bid) {
      return `Sell to best offer ${amount.amount} ${amount.code}, ${bid.bids} offers, ${bid.facet || 'any condition'}`;
    }
    return 'Sell this card';
  };

  // Visually-hidden identity so screen readers, the DOM and hover title keep the
  // name / rarity / number / set the visible footer no longer shows.
  const hiddenIdentity = () => {
    const line = identity().tileLine;
    return [displayName(card()), line].filter(Boolean).join(' · ');
  };

  return (
    <Show when={card()?.id}>
      {quote() ? (
        <div
          class={['tile', 'tile-quote', { 'is-selected': picked() }]}
          data-card-id={card().id}
          style={{ '--quote-shade': String(card().artShade || '') }}
        >
          <span class="tile-art">
            <Show when={art()} fallback={<span class="tile-ph" />}>
              <CardArt
                src={art()}
                alt={cardImageAlt(card())}
                cut={false}
                full={false}
                loading={eager() ? 'eager' : 'lazy'}
                fetchPriority={props.artPriority || (eager() && props.rank < Math.min(4, eagerLimit()) ? 'high' : undefined)}
              />
            </Show>
            <a
              class="tile-link"
              href={deskUrl()}
              aria-label={hiddenIdentity()}
              title={hiddenIdentity()}
              draggable="true"
              onDragStart={(event) => writeListingDrag(event, select?.dragPayload(card()) || cardReference(card()))}
              onClick={openDesk}
              onPointerEnter={prepare}
              onFocus={prepare}
            >
              <span class="sr-only">{hiddenIdentity()}</span>
            </a>
            <Show when={showTrend()}>
              <span
                class={['quote-trend', trend().dir === 'up' ? 'is-up' : 'is-down']}
                aria-label={trendName().label}
                title={trendName().title}
              >
                <span class="quote-trend-arrow" aria-hidden="true">{trend().dir === 'up' ? '▲' : '▼'}</span>
                <span class="quote-trend-value">{`${Math.abs(trend().pct)}%`}</span>
                <span class="quote-trend-facet">{trend().label}</span>
              </span>
            </Show>
            <div class={['quote-bar', showBid() ? '' : 'is-full']}>
              <Show when={askView().kind === 'ask'} fallback={
                <Show when={askView().kind === 'link'} fallback={
                  <span class="quote-ask is-static" title={askName()}>
                    <Show when={askView().kind === 'cardtrader'}>
                      <span class="quote-tag">CardTrader</span>
                      <span class="quote-amt">{askView().amount}</span>
                      <span class="quote-cur">{askView().code}</span>
                    </Show>
                    <Show when={askView().kind === 'sold'}>
                      <span class="quote-tag">Last sold</span>
                      <span class="quote-amt">{askView().amount}</span>
                      <span class="quote-cur">{askView().code}</span>
                    </Show>
                    <Show when={askView().kind === 'none'}>
                      <span class="quote-tag">No offers</span>
                    </Show>
                  </span>
                }>
                  <a
                    class={['quote-ask', 'is-link']}
                    style={askColors()}
                    data-condition={askTone()}
                    href={askHref()}
                    onClick={onAskLink}
                    aria-label={askName()}
                    title={askName()}
                  >
                    <Show when={askFlag()}>
                      {(flag) => <img class="quote-flag" src={flag().src} alt="" title={flag().label} width="16" height="16" draggable="false" />}
                    </Show>
                    <span class="quote-tag">Buy</span>
                    <Show when={askView().hasAmount}>
                      <span class="quote-amt">{askView().amount}</span>
                      <span class="quote-cur">{askView().code}</span>
                    </Show>
                  </a>
                </Show>
              }>
                {/* A compact condition-tinted Buy pill: flag + label + price + unit on ONE line. The offer
                    count and the listing facet left the face and stay in the
                    accessible name + tooltip (askName), because the button adds THAT
                    one listing by id either way. */}
                <button
                  type="button"
                  class={['quote-ask', { 'is-busy': busy() }]}
                  style={askColors()}
                  data-condition={askTone()}
                  disabled={busy()}
                  onClick={onAsk}
                  aria-label={askName()}
                  title={askName()}
                >
                  <Show when={askFlag()}>
                    {(flag) => <img class="quote-flag" src={flag().src} alt="" title={flag().label} width="16" height="16" draggable="false" />}
                  </Show>
                  <span class="quote-tag">{note() === 'Added' ? 'Added' : 'Buy'}</span>
                  <Show when={askView().hasAmount}>
                    <span class="quote-amt">{askView().amount}</span>
                    <span class="quote-cur">{askView().code}</span>
                  </Show>
                </button>
              </Show>
              <Show when={showBid()}>
                <a
                  class="quote-bid"
                  href={sellHref()}
                  onClick={onBidSideEffects}
                  aria-label={bidName()}
                  title="Best open buy offer"
                >
                  <span class="quote-tag">Bid × {bidView().bids}</span>
                  <Show when={bidView().facet}><span class="quote-facet">{bidView().facet}</span></Show>
                  <span class="quote-amt">{bidAmount()?.amount}</span>
                  <span class="quote-cur">{bidAmount()?.code}</span>
                </a>
              </Show>
            </div>
            <Show when={note() && note() !== 'Added'}>
              <span class="quote-note" role="status">{note()}</span>
            </Show>
          </span>
        </div>
      ) : (
      <a
        class={[
          list() ? 'tile tile-row' : 'tile',
          {
            'tile-cut tile-album': cut(),
            'tile-tall': tall(),
            'tile-item': item(),
            'is-landscape': landscape(),
            'is-selected': picked(),
          },
        ]}
        href={gameHref(cardHref(card()))}
        data-card-id={card().id}
        aria-selected={picked() ? 'true' : undefined}
        draggable="true"
        onDragStart={(event) => writeListingDrag(event, select?.dragPayload(card()) || cardReference(card()))}
        onClick={openDesk}
        onPointerEnter={prepare}
        onFocus={prepare}
        style={cut() ? albumShadeStyle(card()) : undefined}
      >
        <span class="tile-art">
          <Show when={art()} fallback={<span class="tile-ph" />}>
            <Show
              when={list()}
              fallback={(
                <CardArt
                  src={art()}
                  alt={cardImageAlt(card())}
                  cut={cut() && !landscape() && !item()}
                  cutSurface="album"
                  full={cut()}
                  card={cut() ? card() : undefined}
                  langScans={cut() ? undefined : card().langScans}
                  loading={eager() ? 'eager' : 'lazy'}
                  fetchPriority={props.artPriority || (eager() && props.rank < Math.min(4, eagerLimit()) ? 'high' : undefined)}
                />
              )}
            >
              <ArtworkZoom
                src={hero() || art()}
                name={card().name}
                set={card().set || card().expansion || ''}
                alt={cardImageAlt(card())}
              />
            </Show>
          </Show>
        </span>
        <Show
          when={!cut()}
          fallback={(
            <div class="tile-meta">
              <Show when={identity().tileLine}><em class="tile-id">{identity().tileLine}</em></Show>
            </div>
          )}
        >
          <div class="tile-meta">
            <strong>{displayName(card())}</strong>
            <Show when={identity().tileLine}><em class="tile-id">{identity().tileLine}</em></Show>
            <Show when={!list()}>
              <span class={price() ? 'price' : 'oos'} title={price() ? priceTitle() : undefined}>{priceLabel()}</span>
            </Show>
          </div>
        </Show>
        <Show when={list() && !cut()}>
          <span class={price() ? 'price' : 'oos'} title={price() ? priceTitle() : undefined}>{priceLabel()}</span>
        </Show>
      </a>
      )}
    </Show>
  );
}

