/**
 * Pure public-card-id arithmetic. React-free so Node-run scripts
 * (scripts/build-seo-sitemaps.mjs) can import it transitively;
 * card-stub.js re-exports these for the SPA.
 */

/** Storm Emeralda briefly used 999000000 + (ct_id × 2). Desk is leftover × 2. */
export const PROVISIONAL_PUBLIC_OFFSET = 999000000;

export function realPublicCardId(cardId) {
  const id = String(cardId || '').trim();
  if (!/^\d+$/.test(id)) {
    return id;
  }
  const value = Number(id);
  if (value >= PROVISIONAL_PUBLIC_OFFSET) {
    return String(value - PROVISIONAL_PUBLIC_OFFSET);
  }
  return id;
}

/**
 * Can this route value name a card desk? Anything else is a typed-in number,
 * and the desk says so instead of rewriting the address bar and reading a card
 * that cannot exist. Ids below the offset keep the plain digit rule they always
 * had; a 999 stamp is only real when it is the offset plus a leftover-doubled
 * public id, which is the form `provisionalPublicCardId` writes.
 */
export function isPublicCardId(value) {
  const id = String(value ?? '').trim();
  if (!/^\d+$/.test(id)) {
    return false;
  }
  const digits = Number(id);
  if (!Number.isSafeInteger(digits) || digits <= 0) {
    return false;
  }
  if (digits < PROVISIONAL_PUBLIC_OFFSET) {
    return true;
  }
  const real = realPublicCardId(id);
  if (!/^\d+$/.test(real)) {
    return false;
  }
  const realValue = Number(real);
  if (realValue <= 0 || realValue >= PROVISIONAL_PUBLIC_OFFSET || realValue % 2 !== 0) {
    return false;
  }
  return String(realValue + PROVISIONAL_PUBLIC_OFFSET) === id;
}

/**
 * The id a card route asks the desk to show. A value that cannot be a public
 * id is handed on as it was typed: decoding it would name a different, real
 * card and move the address bar onto that card.
 */
export function routeCardId(raw) {
  const id = String(raw ?? '').trim();
  return isPublicCardId(id) ? realPublicCardId(id) : id;
}

/** Leftover dump id: public card id / 2. Desk paths stay public; image keys do not. */
export function leftoverCdnId(cardId) {
  const id = realPublicCardId(cardId);
  if (!/^\d+$/.test(id)) {
    return '';
  }
  try {
    const value = BigInt(id);
    if (value <= 0n) {
      return '';
    }
    if (value % 2n === 0n) {
      return String(value / 2n);
    }
    return id;
  } catch (_) {
    return '';
  }
}
