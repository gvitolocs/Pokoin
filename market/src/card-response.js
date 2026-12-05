/** A desk response binds the public id and the requested catalog. */
import { GAMES, publicGamePath } from './game.js';

const CARD_DESK = /^\/marketplace\/[^/]+\/cards\/\d+(?:\/([^/?#]*)|$)/;

function slugWords(text) {
  return String(text || '').normalize('NFKD').replace(/[\u0300-\u036f]/g, '')
    .toLowerCase().replace(/[^a-z0-9]+/g, '-').replace(/^-+|-+$/g, '');
}

/**
 * Where a Pokémon desk 404 can go when its body names the catalogs holding the
 * id (pokoin-rust catalog_api.rs): `ownerGame` when exactly one does,
 * `ownerGames` (game, name, set) whenever any does. The 200000000+ Cardmarket
 * ids repeat across games, so several holders are told apart by the card name
 * in the URL slug; failing that, `choices` lists one desk link per game.
 * `location` is the same desk URL under the owner's slug, '' when there is none.
 */
export function ownerGameChoice(err, { gameId = 'pokemon', pathname = '', search = '', hash = '' } = {}) {
  const none = { location: '', choices: [] };
  const desk = String(pathname || '').match(CARD_DESK);
  if (err?.status !== 404 || gameId !== 'pokemon' || !desk) return none;
  const at = (owner) => {
    const next = publicGamePath(pathname, owner);
    return next && next !== pathname ? `${next}${search}${hash}` : '';
  };
  const owner = String(err?.body?.ownerGame || '');
  if (GAMES[owner]?.slug) return { location: at(owner), choices: [] };
  const holders = (Array.isArray(err?.body?.ownerGames) ? err.body.ownerGames : [])
    .filter((row) => GAMES[row?.game]?.slug);
  if (holders.length === 1) return { location: at(holders[0].game), choices: [] };
  const slug = `-${slugWords(desk[1])}-`;
  const named = slug.length > 2
    ? holders.filter((row) => slugWords(row.name) && slug.includes(`-${slugWords(row.name)}-`))
    : [];
  if (named.length === 1) return { location: at(named[0].game), choices: [] };
  return {
    location: '',
    choices: holders.map((row) => ({
      game: row.game,
      gameName: GAMES[row.game].name,
      name: String(row.name || ''),
      set: String(row.set || ''),
      href: at(row.game),
    })),
  };
}

/** The one game a game-less desk link moves to, '' when there is none (see ownerGameChoice). */
export function ownerGameLocation(err, options) {
  return ownerGameChoice(err, options).location;
}

/** One desk path of this catalog, on this origin only: `/marketplace/<lang>/cards/<id>`. */
const MOVED_DESK = /^\/marketplace\/[^/]+\/cards\/([1-9]\d*)(?:\/[^/?#]*)?$/;

/**
 * Where a desk goes when the id it was asked for has no card page because the catalog
 * moved it: the answer of the moved read (`marketplace-card-url`, asked with `moved`) is
 * the desk path of the card which took the id. The result goes to `location.replace`, so
 * nothing but a same-origin desk path may come out: one leading slash, no scheme or
 * `//host`, no backslash, whitespace or control character, and the `/cards/<id>` segment
 * of the catalog shape — digits, no leading zero — naming a card other than the asked one.
 * The same card is not a move, so the answer is then ''; the desk calls the card missing.
 * `viaMove` says this document was itself reached by following a move: there is no second
 * hop, so two ids pointing at each other cannot loop. Query and hash ride along.
 */
export function movedCardLocation(cardId, path, { gameId = 'pokemon', search = '', hash = '', viaMove = false } = {}) {
  const raw = String(path || '');
  if (viaMove || !raw || raw.includes('\\') || /[^\x21-\x7e]/.test(raw)) return '';
  const desk = raw.split(/[?#]/)[0].replace(/\/$/, '');
  const moved = desk.match(MOVED_DESK);
  if (!moved || moved[1] === String(cardId || '').trim()) return '';
  const next = publicGamePath(desk, gameId);
  return next ? `${next}${search}${hash}` : '';
}

export function cardPageMatchesId(cardId, data, { gameId = 'pokemon' } = {}) {
  const expected = String(cardId || '').trim();
  const actual = String(data?.card?.id || data?.card?.card_id || '').trim();
  if (!/^[1-9]\d*$/.test(expected) || actual !== expected) return false;
  if (data?.game && data.game !== gameId) return false;
  const prefix = GAMES[gameId]?.slug ? `/${GAMES[gameId].slug}` : '';
  // The API emits game-less paths (the desk adds the slug with publicGamePath),
  // so a satellite card may carry either form; another game's prefix is still
  // rejected. Same rule as pokoin-rust apps/api/src/card_identity.rs.
  return [data?.canonicalPath, data?.card?.canonicalPath, data?.card?.canonical_path]
    .filter(Boolean).every((path) => {
      const match = String(path).match(/^(.*?)\/marketplace\/[^/]+\/cards\/(\d+)(?:\/|$)/);
      return Boolean(match) && (match[1] === '' || match[1] === prefix) && match[2] === expected;
    });
}

export function assertCardPageIdentity(cardId, data, options) {
  if (!cardPageMatchesId(cardId, data, options)) {
    const error = new Error('The card response did not match the requested card.');
    error.code = 'card_identity_mismatch';
    throw error;
  }
  return data;
}
