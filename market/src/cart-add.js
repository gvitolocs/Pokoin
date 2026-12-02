import { fetchListings } from './api.js';
import { cartItemFromOffer } from './cart-rows.js';
import { pickCartOffer } from './cart-offer.js';

/**
 * PH-C051 ask button: add this tile's cheapest eligible listing to the cart
 * without opening the desk — the same cheapest-listing cascade the card page's
 * primary buy runs. Resolves the added offer, or null when none is buyable.
 */
export async function addTileToCart(card, onAdd) {
  const id = String(card?.id || card?.cardId || '');
  if (!id) return null;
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
  if (!offer) return null;
  if (typeof onAdd === 'function') onAdd(cartItemFromOffer(shaped, offer));
  return offer;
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
