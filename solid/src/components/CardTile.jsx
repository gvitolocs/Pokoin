import { Show } from 'solid-js';
import { isFeatureAlbumArt, isLandscapePrintName, resolveArtLayout } from '@market/art-cut.js';
import { albumShadeStyle } from '@market/art-shade.js';
import { addTileToCart } from '@market/cart-add.js';
import { cardHref, deskArtUrl, formatPkn, imageSrc, rememberCardId } from '@market/api.js';
import { cardReference, writeListingDrag } from '@market/chat-listing.js';
import { displayName, isSingleKind, printingIdentity } from '@market/identity.js';
import { quoteLabel, tileOfferPricePkn, tilePricePkn } from '@market/pkn.js';
import { cardImageAlt } from '@market/seo.js';
import { Action, track } from '@market/track.js';
import { handOffCard } from '../lib/card-handoff.js';
import { useGameNavigate } from '../lib/game-navigate.js';
import { buyerCurrency, buyerParts, visitorParts } from '../stores/buyer.js';
import { priceUnit } from '../stores/price-unit.js';
import { addCartItem } from '../stores/cart.js';
import ArtworkZoom from './ArtworkZoom.jsx';
import CardArt from './CardArt.jsx';
import { useCardSelect } from './CardSelectGrid.jsx';
import PriceStack from './PriceStack.jsx';
import { gameHref } from '@market/game.js';

/**
 * Grid / rail / list tile. A plain anchor:
 * the router claims the click and intent-preloads the desk chunk + data on
 * hover, focus or touchstart. Inside a CardSelectGrid, Ctrl/Cmd/Shift-click
 * selects instead of opening, and dragging a selected tile carries the whole
 * selection. The list layout (set desk list view) zooms the full scan on hover.
 *
 * PH-C051 — a SINGLE card in the grid/rail layout becomes a stock quote: the
 * picture only, with an Ask (left) and Bid (right) split bar over the bottom of
 * the art and a trend chip top-right. Ask buys the cheapest listing without
 * opening the desk; Bid deep-links to the desk's sell flow. Sealed products,
 * album (cut) tiles, list rows and bundles keep their text footer.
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
  const navigate = useGameNavigate();
  const preferPkn = () => priceUnit() === 'pkn';
  const viewerCurrency = () => props.currency || buyerCurrency() || 'EUR';
  const offers = () => Number(card().cardtraderEligibleListingCount) || 0;
  const bids = () => Number(card().bids) || 0;
  const bidPkn = () => Number(card().bidPkn) || 0;
  const trendPct = () => Number(card().trendPct);
  const askLabel = () => quoteLabel(pricePkn(), { preferPkn: preferPkn(), currency: viewerCurrency() });
  const bidLabel = () => quoteLabel(bidPkn(), { preferPkn: preferPkn(), currency: viewerCurrency() });
  // A trend chip is drawn only for a real non-zero move (unknown or 0 → none).
  const showTrend = () => Number.isFinite(trendPct()) && trendPct() !== 0;
  const showAsk = () => askLabel() != null;
  const showBid = () => bids() > 0 && bidLabel() != null;
  const showBar = () => showAsk() || showBid();
  const deskUrl = () => gameHref(cardHref(card()));
  const sellHref = () => `${deskUrl()}?sell=1`;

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

  // Ask: add the cheapest eligible listing to the cart, exactly like the desk's
  // primary buy, without leaving the grid. The click never reaches the link.
  function onAsk(event) {
    event.preventDefault();
    event.stopPropagation();
    track(Action.buyIntent, card(), { resultRank: props.rank });
    addTileToCart(card(), addCartItem);
  }

  // Bid: open the desk's sell flow against the best open buy offer (?sell=1).
  // useGameNavigate re-prefixes a leading-slash path, so hand it the router path;
  // the fallback (no router, or a different game) needs the fully-prefixed URL.
  function onBid(event) {
    event.preventDefault();
    event.stopPropagation();
    track(Action.sell, card(), { resultRank: props.rank });
    handOffCard(card());
    rememberCardId(card());
    if (typeof navigate === 'function') navigate(`${cardHref(card())}?sell=1`);
    else if (typeof window !== 'undefined') window.location.assign(sellHref());
  }

  const askName = () => {
    const label = askLabel();
    return label ? `Buy from ${label.amount} ${label.code}, ${offers()} offers` : 'Buy this card';
  };
  const bidName = () => {
    const label = bidLabel();
    return label ? `Sell to best offer ${label.amount} ${label.code}, ${bids()} offers` : 'Sell this card';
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
                class={['quote-trend', trendPct() > 0 ? 'is-up' : 'is-down']}
                title={`${trendPct() > 0 ? 'Up' : 'Down'} ${Math.abs(trendPct())}% over the last week`}
              >
                <span class="quote-trend-arrow" aria-hidden="true">{trendPct() > 0 ? '▲' : '▼'}</span>
                {`${Math.abs(trendPct())}%`}
              </span>
            </Show>
            <Show when={showBar()}>
              <div class={['quote-bar', showBid() ? '' : 'is-full']}>
                <Show when={showAsk()}>
                  <button
                    type="button"
                    class="quote-ask"
                    onClick={onAsk}
                    aria-label={askName()}
                    title={priceTitle()}
                  >
                    <span class="quote-tag">Ask{offers() > 0 ? ` × ${offers()}` : ''}</span>
                    <span class="quote-amt">{askLabel()?.amount}</span>
                    <span class="quote-cur">{askLabel()?.code}</span>
                  </button>
                </Show>
                <Show when={showBid()}>
                  <button
                    type="button"
                    class="quote-bid"
                    onClick={onBid}
                    aria-label={bidName()}
                    title="Best open buy offer"
                  >
                    <span class="quote-tag">Bid × {bids()}</span>
                    <span class="quote-amt">{bidLabel()?.amount}</span>
                    <span class="quote-cur">{bidLabel()?.code}</span>
                  </button>
                </Show>
              </div>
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

