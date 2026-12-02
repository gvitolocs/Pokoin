import { fetchListings } from './api.js';
import { cartItemFromOffer } from './cart-rows.js';
import { pickCartOffer, resolveAskListing } from './cart-offer.js';

function shapedTileCard(card) {
  return {
    id: String(card?.id || card?.cardId || ''),
    name: card?.name || card?.cardName || 'Card',
    canonicalPath: card?.canonicalPath || card?.path || '',
    imageUrl: card?.imageUrl || '',
    gridImageUrl: card?.gridImageUrl || '',
    heroImageUrl: card?.heroImageUrl || '',
  };
}

/**
 * The tile's Ask controller: one fetch per click, the D1 resolve rule above,
 * and an in-flight guard (D3) so a second click during a request is a no-op.
 * `fetch` and `onAdd` are injectable so the behaviour is testable without a DOM.
 */
export function createAskFlow({ fetch = fetchListings, onAdd } = {}) {
  let busy = false;
  return {
    isBusy: () => busy,
    async run(card) {
      if (busy) return { status: 'busy' };
      const id = String(card?.id || card?.cardId || '');
      if (!id) return { status: 'gone', listing: null };
      busy = true;
      try {
        const listed = await fetch(id, { limit: 120 }).catch(() => null);
        const result = resolveAskListing(card, listed?.listings || []);
        if (result.status === 'add' && typeof onAdd === 'function') {
          onAdd(cartItemFromOffer(shapedTileCard(card), result.listing));
        }
        return result;
      } finally {
        busy = false;
      }
    },
  };
}

/**
 * PH-C051 ask button: add this tile's shown ask listing to the cart without
 * opening the desk. Returns the resolve result so the caller can render the
 * outcome ("Added", a "Price changed" refresh, or no offers).
 */
export async function addTileToCart(card, onAdd) {
  return createAskFlow({ onAdd }).run(card);
}

/** Same cheapest-listing cascade as dropping one card on the cart, for a selected group. */
export async function addCatalogCards(cards, onAdd) {
  const queue = (cards || []).filter((card) => card?.id || card?.cardId).slice(0, 400);
  if (!queue.length || typeof onAdd !== 'function') return 0;
  let cursor = 0;
  let added = 0;
  const found = [];
  async function worker() {
    while (cursor < queue.length) {
      const card = queue[cursor];
      cursor += 1;
      const id = String(card.id || card.cardId || '');
      if (!id) continue;
      const shaped = {
        id,
        name: card.name || card.cardName || 'Card',
        canonicalPath: card.canonicalPath || card.path || '',
        imageUrl: card.imageUrl || '',
        gridImageUrl: card.gridImageUrl || '',
        heroImageUrl: card.heroImageUrl || '',
      };
      const listed = await fetchListings(id, { limit: 80 }).catch(() => null);
      const offer = pickCartOffer(listed?.listings || []);
      if (!offer) continue;
      found.push(cartItemFromOffer(shaped, offer));
      added += 1;
    }
  }
  const width = Math.min(6, queue.length);
  await Promise.all(Array.from({ length: width }, () => worker()));
  // One synchronous burst so React renders and persists the cart once.
  for (const item of found) onAdd(item);
  return added;
}
