import { leftoverCdnId } from './card-id.js';

const GENERIC_RARITY = /^(card|cards|single|singles|product|unknown|pokemon|pokémon)$/i;
/** Words CardTrader pastes in front of a real collector, or instead of one. */
const NUMBER_NOISE = /^(cosmos|holo|rare|ultra|secret|illustration|special|full|art|gold|metal|reverse|cracked|ice|non|theme|deck|promo|stamped|english|japanese|korean|chinese|italian|french|german|spanish|portuguese)$/i;
/** CardTrader `version` / leftover ct_id when the blueprint omitted n/m. */
const CATALOG_ID_NUMBER = /^\d{4,}$/;
const IMAGE_COLLECTOR = /(?:^|-)(\d{1,4}[A-Za-z]?)-(\d{2,4})(?:[-.]|$)/;
/** Printed n/m, TG27/TG30, SH10, AR1, SVP 214 — not “Holo Rare”. */
const LETTER_COLLECTOR = /^[A-Za-z]{1,5}\s*\d{1,4}[A-Za-z]?$/i;
const FRACTION_COLLECTOR = /(?:^|[A-Za-z])\d+[A-Za-z]?\s*\/\s*(?:[A-Za-z]*\d+)/;

export function isCollectorToken(text) {
  const value = String(text || '').trim();
  if (!value) {
    return false;
  }
  if (FRACTION_COLLECTOR.test(value) || /\d+\s*\/\s*\d+/.test(value)) {
    return true;
  }
  if (/^\d{1,4}[A-Za-z]?$/.test(value)) {
    return true;
  }
  return LETTER_COLLECTOR.test(value);
}

/**
 * TCGPlayer-style printing identity.
 *
 * The page BFF often stores CardTrader `expansion_number` in `number`
 * ("Special Illustration Rare | 184/132") and puts the product type "Card"
 * in `rarity`. Split that here so the UI never shows "Card" as a rarity.
 */
/** Western GX titles omit the Tag Team mechanic words Japanese CT added. */
export function sanitizeCardName(name) {
  return String(name || '')
    .replace(/\s*Tag Team GX\s*$/i, ' GX')
    .replace(/\s+/g, ' ')
    .trim();
}

export function displayName(card = {}) {
  return sanitizeCardName(card.name || '');
}

/** CardTrader search subtitle. Empty when the title language matches English. */
export function translatedName(card = {}, groupName = '') {
  const english = sanitizeCardName(groupName) || displayName(card);
  const localized = sanitizeCardName(card.localized_name || card.localizedName || '');
  if (localized && localized.toLowerCase() !== english.toLowerCase()) {
    return localized;
  }
  const printed = displayName(card);
  if (printed && printed.toLowerCase() !== english.toLowerCase()) {
    return printed;
  }
  return '';
}

/**
 * English identity for a suggest row.
 * The group title stays when `card.name` is that card's translation (Cynthia → Camilla).
 * A different card filed under the group keeps its own name (Raichu is not Charizard ex).
 */
export function suggestCardName(card = {}, groupName = '') {
  const own = displayName(card);
  const group = sanitizeCardName(groupName);
  if (!group) {
    return own;
  }
  if (!own || own.toLowerCase() === group.toLowerCase()) {
    return group;
  }
  const localized = sanitizeCardName(card.localized_name || card.localizedName || '');
  if (localized && localized.toLowerCase() === own.toLowerCase()) {
    return group;
  }
  return own;
}

/** CardTrader second line: `Gible Di Camilla - 109/217`. */
export function suggestTranslatedLine(card = {}, groupName = '', number = '') {
  const translated = translatedName(card, groupName);
  if (!translated) {
    return '';
  }
  const num = String(number || '').trim();
  return num ? `${translated} - ${num}` : translated;
}

export function displaySet(card = {}) {
  return String(card.set || card.set_name || '').trim();
}

export function displayRarity(card = {}) {
  return String(card.rarity || '').trim();
}

export function printingIdentity(card = {}) {
  const rawNumber = String(
    card.number || card.card_number || card.expansion_number || '',
  ).trim();
  let rarity = String(card.rarity || '').trim();
  let number = rawNumber;

  const pipe = rawNumber.indexOf('|');
  if (pipe > 0) {
    const left = rawNumber.slice(0, pipe).trim();
    const right = rawNumber.slice(pipe + 1).trim();
    if (left && right) {
      const leftCollector = isCollectorToken(left);
      const rightHead = right.split('|')[0].trim();
      const rightCollector = isCollectorToken(rightHead);
      if (leftCollector && !rightCollector) {
        number = left;
        rarity = right;
      } else {
        number = right;
        rarity = left;
      }
    }
  }

  if (GENERIC_RARITY.test(rarity)) {
    rarity = '';
  }

  // "Cosmos Holo 24" is collector 24. A bare language ("English") is not a number.
  // "Mewtwo Stamp" stays — it is the printed collector, not rarity noise.
  if (number && !isCollectorToken(number)) {
    const parts = number.split(/\s+/).filter(Boolean);
    const noise = (word) => NUMBER_NOISE.test(word.replace(/[^A-Za-z]/g, ''));
    if (parts.length > 1 && parts.slice(0, -1).every(noise) && isCollectorToken(parts[parts.length - 1])) {
      number = parts[parts.length - 1];
    } else if (parts.length === 1 && noise(parts[0])) {
      number = '';
    }
  }

  const publicId = String(card.id || card.card_id || '');
  number = dropCatalogIdNumber(number, publicId);
  if (looksLikeCatalogIdNumber(number) || !number) {
    const recovered = collectorFromImageUrl(
      card.gridImageUrl || card.cdn_image_url || card.imageUrl || card.image_url
      || card.heroImageUrl || card.homepageImageUrl || card.previewImageUrl,
    );
    if (recovered) {
      number = recovered;
    } else if (looksLikeCatalogIdNumber(number)) {
      number = '';
    }
  }

  const set = String(card.set || card.set_name || '').trim();
  const artist = String(card.artist || card.illustrator || '').trim();

  return {
    set,
    number,
    rarity,
    artist,
    publicId,
    subtitle: [rarity, number].filter(Boolean).join(' · '),
    tileLine: [rarity, number, set].filter(Boolean).join(' · '),
    suggestLine: [number, set].filter(Boolean).join(' · '),
    suggestTitle: number ? `${displayName(card)} - ${number}` : displayName(card),
    suggestExpansion: set,
    suggestExpansionShort: clipSuggestExpansion(set),
  };
}

export function looksLikeCatalogIdNumber(number) {
  return CATALOG_ID_NUMBER.test(String(number || '').replace(/^#+\s*/, '').trim());
}

/**
 * Printed n/m from a leftover / CardTrader filename basename.
 * Do not scan the full URL — `/image/114225/…` would read the directory id.
 */
export function collectorFromImageUrl(url) {
  const path = String(url || '').split(/[?#]/)[0];
  const base = path.split('/').pop() || '';
  const match = base.match(IMAGE_COLLECTOR);
  return match ? `${match[1]}/${match[2]}` : '';
}

/** Drop leftover ct_id / public id when the projection stored those as card_number. */
export function dropCatalogIdNumber(number, cardId) {
  const cleaned = String(number || '').replace(/^#+\s*/, '').trim();
  if (!cleaned) {
    return '';
  }
  const publicId = String(cardId || '').trim();
  if (publicId && cleaned === publicId) {
    return '';
  }
  const leftover = leftoverCdnId(publicId);
  if (leftover && cleaned === leftover) {
    return '';
  }
  if (looksLikeCatalogIdNumber(cleaned)) {
    return '';
  }
  return cleaned;
}

export function cardDocumentTitle(card = {}, seoTitle = '') {
  const identity = printingIdentity(card);
  const raw = String(seoTitle || '').trim();
  const catalogIds = [identity.publicId, leftoverCdnId(identity.publicId)].filter(Boolean);
  if (raw && !catalogIds.some((id) => raw.includes(id))) {
    return raw;
  }
  const parts = [displayName(card), identity.set, identity.number].filter(Boolean);
  return parts.length
    ? `${parts.join(' ')} Price & Cards for Sale | Pokoin`
    : 'Pokémon Cards for Sale | Pokoin';
}

/** Desktop suggest set line. Clip at 20 characters; do not reserve a 20ch gap. */
export const SUGGEST_EXPANSION_MAX = 20;
export const SUGGEST_COLLECTOR_MAX = 9;

export function clipSuggestExpansion(name) {
  const text = String(name || '').trim();
  if (text.length <= SUGGEST_EXPANSION_MAX) {
    return text;
  }
  return `${text.slice(0, SUGGEST_EXPANSION_MAX).trimEnd()}…`;
}

/** Search popup collector column only. Desk and tiles keep the full number. */
export function clipSuggestCollector(number) {
  const text = String(number || '').trim();
  if (text.length <= SUGGEST_COLLECTOR_MAX) {
    return text;
  }
  return text.slice(0, SUGGEST_COLLECTOR_MAX);
}

const SET_ABBREV_SKIP = /^(the|of|and|a|set|starter|mega|ex|collection|series)$/i;

/** 2–4 letter mark for the suggest set square. Fallback is the caller’s game glyph. */
export function setAbbrev(setName) {
  const words = String(setName || '')
    .split(/[\s/]+/)
    .map((word) => word.replace(/[^A-Za-z0-9]/g, ''))
    .filter((word) => word && !SET_ABBREV_SKIP.test(word));
  if (!words.length) {
    return '';
  }
  if (words.length === 1) {
    return words[0].slice(0, 3).toUpperCase();
  }
  return words
    .map((word) => word[0])
    .join('')
    .slice(0, 4)
    .toUpperCase();
}

export function suggestKind(card = {}, groupName = '') {
  if (!card || typeof card !== 'object') return 'Singles';
  const blob = `${card.itemKind || ''} ${card.productType || ''} ${card.item_kind || ''} ${card.product_type || ''}`.toLowerCase();
  if (/box|sealed|booster/.test(blob)) {
    return 'Box set';
  }
  if (/memorabil/.test(blob)) {
    return 'Memorabilia';
  }
  if (/product/.test(blob) && !/card|single/.test(blob)) {
    return 'Product';
  }
  if (/\bjumbo\b/.test(blob)) {
    // product_type 'jumbo' (083): its own Pokémon product type, not a single.
    return 'Jumbo';
  }
  if (/single/.test(blob)) {
    return 'Singles';
  }
  const identity = printingIdentity(card);
  const name = String(card.name || groupName || '').trim();
  const nameHay = [
    groupName,
    card.name,
    name,
    identity.number,
    identity.rarity,
    card.number,
    card.card_number,
  ].filter(Boolean).join(' ');
  const setHay = `${identity.set} ${card.set || ''} ${card.set_name || ''}`;
  if (SEALED_EXPANSION.test(`${setHay} ${name} ${groupName}`)) {
    return 'Product';
  }
  // The API stamps single/card on every row with a genuine printed n/m
  // (normalizeMarketplaceRow). That data outranks the name heuristics below —
  // "Non-Holo Theme Deck | 58/145" is a real card, not sealed product. A bare
  // productType card without n/m still falls through to the SKU names.
  if (
    (card.productType === 'card' || card.product_type === 'card') &&
    PRINTED_FRACTION.test(nameHay)
  ) {
    return 'Singles';
  }
  if (SEALED_SKU.test(nameHay)) {
    return 'Product';
  }
  if (JUMBO_PRODUCT.test(nameHay)) {
    // "Jumbo Oversized | 211" and friends: the jumbo product type, detected by
    // name/number when a row predates the 083 product_type stamp.
    return 'Jumbo';
  }
  if (PRODUCT_NAME.test(nameHay) && !PRINTED_FRACTION.test(identity.number)) {
    return 'Product';
  }
  return 'Singles';
}

/**
 * PH-C051 — the ONE place that decides which tiles are text-free quote tiles.
 * A single card is the only kind that becomes a stock-quote tile; sealed
 * products, boxes, jumbo oversized, memorabilia and bundles keep their visible
 * name/rarity/number/set text. suggestKind separates Singles from the rest, and
 * a POSITIVE single signal is required so an empty / identity-less row never
 * silently drops its text: either the API's itemKind/productType stamp or a
 * real printed collector number on a named card.
 */
export function isSingleKind(card = {}) {
  if (!card || typeof card !== 'object') return false;
  if (suggestKind(card) !== 'Singles') return false;
  const stamp = `${card.itemKind || ''} ${card.productType || ''} ${card.item_kind || ''} ${card.product_type || ''}`.toLowerCase();
  if (/\bsingle\b/.test(stamp) || /\bcard\b/.test(stamp)) return true;
  const ident = printingIdentity(card);
  return Boolean(card.name || ident.name) && PRINTED_FRACTION.test(ident.number || '');
}

const PRINTED_FRACTION = /\d{1,4}[a-z]?\s*\/\s*\d{1,4}/i;

/** CardTrader sealed expansions (`Scarlet & Violet Products`). Ignore fake n/m. */
const SEALED_EXPANSION = /\bproducts?\b/i;
/** Sealed phrases CT files as cards. Ignore fake n/m so 001/001 cannot leak. */
const SEALED_SKU = /\b(?:theme decks?|league battle|battle decks?|dice sets?|elite trainer|pin collections?|ultra[- ]?premium collections?|build\s*(?:&|and)\s*battle)\b/i;
const PRODUCT_NAME = /\b(box(?:es)?|etb|elite trainer|tins?|bundle|collections?|pins?|coins?|boosters?|blister|displays?|sleeves?|decks?|playmat|posters?|binders?|dividers?|calendars?|figures?|plush(?:es)?|erasers?|checklane|kits?|gift sets?|starter sets?|special sets?|build\s*(?:&|and)\s*battle|league battle|portfolios?|dice sets?|chests?|cases?|packs?|albums?|toolkits?|one-touch|ultra pro|constructed starter|high[- ]class|wcd\b|world championships?|case files?|premium files?|empty mini|glass(?:es)?|mugs?|tumblers?|keychains?|exclusives?)\b/i;
const JUMBO_PRODUCT = /\b(jumbo|oversized)\b/i;

function collectorHash(number) {
  const text = String(number || '').trim();
  if (!text) {
    return '';
  }
  return text.split('/')[0].trim();
}

/**
 * Vinted catalog search. Name alone matches every printing (Gumshoos → 500+).
 * Name + collector hash (`184` from `184/182`). Skip English set names and a
 * Pokemon prefix — Vinted ANDs tokens and Italian listings omit those.
 * OP/RB keep the game prefix so character names are not generic on eBay.
 * Vinted Riftbound / Magic use the brand filter instead of that prefix.
 */
export function vintedSearchText(card = {}, gameId = 'pokemon') {
  const row = typeof card === 'object' && card ? card : { name: card };
  const name = String(row.name || '').trim();
  if (!name) {
    return '';
  }
  const identity = printingIdentity(row);
  const number = collectorHash(identity.number);
  if (gameId === 'one_piece') {
    return ['One Piece Card Game', name, number].filter(Boolean).join(' ');
  }
  if (gameId === 'riftbound') {
    return ['Riftbound TCG', name, number].filter(Boolean).join(' ');
  }
  return [name, number].filter(Boolean).join(' ');
}

/**
 * Live eBay sites (eBay international selling list). No ebay.pt, ebay.jp,
 * ebay.ph, or ebay.co.nz — those markets are closed or were never a site.
 * US category 183454 is not valid on the other sites.
 */
const EBAY_HOST = {
  AT: 'www.ebay.at',
  AU: 'www.ebay.com.au',
  BE: 'www.ebay.be',
  CA: 'www.ebay.ca',
  CH: 'www.ebay.ch',
  DE: 'www.ebay.de',
  ES: 'www.ebay.es',
  FR: 'www.ebay.fr',
  GB: 'www.ebay.co.uk',
  HK: 'www.ebay.com.hk',
  IE: 'www.ebay.ie',
  IT: 'www.ebay.it',
  MY: 'www.ebay.com.my',
  NL: 'www.ebay.nl',
  PL: 'www.ebay.pl',
  SG: 'www.ebay.com.sg',
  US: 'www.ebay.com',
};

/** Territories that shop on a neighbour's eBay. Countries with no site stay on ebay.com. */
const EBAY_NEIGHBOR = {
  UK: 'GB',
  GG: 'GB',
  JE: 'GB',
  IM: 'GB',
  GI: 'GB',
  VA: 'IT',
  SM: 'IT',
  MC: 'FR',
  GF: 'FR',
  GP: 'FR',
  MQ: 'FR',
  RE: 'FR',
  YT: 'FR',
  PM: 'FR',
  BL: 'FR',
  MF: 'FR',
  NC: 'FR',
  PF: 'FR',
  WF: 'FR',
  LI: 'CH',
  AD: 'ES',
  NZ: 'AU',
  CX: 'AU',
  CC: 'AU',
  NF: 'AU',
  PR: 'US',
  GU: 'US',
  AS: 'US',
  VI: 'US',
  UM: 'US',
  MO: 'HK',
  BN: 'MY',
};

/**
 * Vinted markets checked September 2026. vinted.com is the US site, not a
 * world catalog. The Italian hobby catalog id is not reused on other countries.
 */
const VINTED_HOST = {
  AT: 'www.vinted.at',
  AU: 'www.vinted.com.au',
  BE: 'www.vinted.be',
  HR: 'www.vinted.hr',
  CZ: 'www.vinted.cz',
  DK: 'www.vinted.dk',
  EE: 'www.vinted.ee',
  FI: 'www.vinted.fi',
  FR: 'www.vinted.fr',
  DE: 'www.vinted.de',
  GR: 'www.vinted.gr',
  HU: 'www.vinted.hu',
  IE: 'www.vinted.ie',
  IT: 'www.vinted.it',
  LV: 'www.vinted.lv',
  LT: 'www.vinted.lt',
  LU: 'www.vinted.lu',
  NL: 'www.vinted.nl',
  PL: 'www.vinted.pl',
  PT: 'www.vinted.pt',
  RO: 'www.vinted.ro',
  SK: 'www.vinted.sk',
  SI: 'www.vinted.si',
  ES: 'www.vinted.es',
  SE: 'www.vinted.se',
  GB: 'www.vinted.co.uk',
  US: 'www.vinted.com',
};

/** No vinted.ch or vinted.li, so Liechtenstein uses the German catalog. */
const VINTED_NEIGHBOR = {
  ...EBAY_NEIGHBOR,
  LI: 'DE',
  AX: 'FI',
  FO: 'DK',
  GL: 'DK',
};

/** Vinted.it Hobby e collezionismo. Other countries do not share this id. */
const VINTED_IT_CATALOG = '4824';

/** Vinted brand “Riftbound”. Same id on every country catalog. */
const VINTED_RIFTBOUND_BRAND = '29810327';

/** Vinted brand “Magic: The Gathering”. Same id on every country catalog. */
const VINTED_MAGIC_BRAND = '399547';

/** eBay.com Pokémon Individual Cards. Omitted everywhere else. */
const EBAY_US_POKEMON_CATEGORY = '183454';

const EBAY_GAME_PREFIX = {
  magic: 'Magic the Gathering',
  yugioh: 'Yu-Gi-Oh',
  lorcana: 'Lorcana',
  flesh_and_blood: 'Flesh and Blood',
  digimon: 'Digimon',
  dragon_ball_super: 'Dragon Ball Super',
  vanguard: 'Cardfight Vanguard',
};

function marketCountry(country) {
  const code = String(country || '').trim().toUpperCase();
  if (!/^[A-Z]{2}$/.test(code) || code === 'EU' || code === 'XX' || code === 'T1') {
    return '';
  }
  return code;
}

function hostFor(table, neighbors, country, fallback) {
  const code = marketCountry(country);
  const folded = neighbors[code] || code;
  return table[folded] || fallback;
}

export function ebayHost(country) {
  return hostFor(EBAY_HOST, EBAY_NEIGHBOR, country, 'www.ebay.com');
}

export function vintedHost(country) {
  return hostFor(VINTED_HOST, VINTED_NEIGHBOR, country, 'www.vinted.com');
}

export function vintedSearchUrl(card = {}, gameId = 'pokemon', country = '') {
  const host = vintedHost(country);
  const brandId = gameId === 'riftbound'
    ? VINTED_RIFTBOUND_BRAND
    : gameId === 'magic'
      ? VINTED_MAGIC_BRAND
      : '';
  // Brand-filtered games: name + collector only — no “Magic the Gathering” /
  // “Riftbound TCG” in search_text (eBay still prefixes via EBAY_GAME_PREFIX).
  const query = brandId
    ? vintedSearchText(card, 'pokemon')
    : vintedSearchText(card, gameId);
  const url = new URL(`https://${host}/catalog`);
  if (query) {
    url.searchParams.set('search_text', query);
  }
  if (brandId) {
    url.searchParams.append('brand_ids[]', brandId);
  }
  if (host === 'www.vinted.it') {
    url.searchParams.append('catalog[]', VINTED_IT_CATALOG);
  }
  return url.toString();
}

/**
 * Local eBay search. ebay.com keeps the Pokémon category. Other sites search
 * by words only, with a Pokemon token so the missing category does not match
 * every "Energy". Unknown, Tor, and countries without a site stay on ebay.com.
 */
export function ebaySearchUrl(card = {}, gameId = 'pokemon', country = '') {
  const host = ebayHost(country);
  const text = vintedSearchText(card, gameId);
  const local = host !== 'www.ebay.com';
  const pokemon = gameId === 'pokemon' && local ? 'Pokemon' : '';
  const prefix = EBAY_GAME_PREFIX[gameId] || pokemon;
  const query = [prefix, text].filter(Boolean).join(' ').replace(/\s+/g, ' ').trim();
  const url = new URL(`https://${host}/sch/i.html`);
  if (query) {
    url.searchParams.set('_nkw', query);
  }
  if (!local && gameId === 'pokemon') {
    url.searchParams.set('_sacat', EBAY_US_POKEMON_CATEGORY);
  }
  return url.toString();
}

const TCGPLAYER_LINE = {
  pokemon: 'pokemon',
  magic: 'magic',
  yugioh: 'yugioh',
};

/** TCGplayer product page for a linked product id. */
export function tcgplayerProductUrl(productId) {
  const id = String(productId || '').replace(/\D/g, '');
  return id ? `https://www.tcgplayer.com/product/${id}` : '';
}

/** Search fallback when a printing has no pokoin_product_links row. */
export function tcgplayerSearchUrl(card = {}, gameId = 'pokemon') {
  const query = vintedSearchText(card, gameId);
  const line = TCGPLAYER_LINE[gameId] || 'all';
  const url = new URL(`https://www.tcgplayer.com/search/${line}/product`);
  if (query) {
    url.searchParams.set('q', query);
  }
  url.searchParams.set('view', 'grid');
  return url.toString();
}

/** Cardmarket `/en/{Game}/Products/Search` segment. Pokemon stays on the API. */
const CARDMARKET_GAME_PATH = {
  one_piece: 'OnePiece',
  riftbound: 'Riftbound',
  magic: 'Magic',
  yugioh: 'YuGiOh',
  lorcana: 'Lorcana',
  flesh_and_blood: 'FleshAndBlood',
  digimon: 'Digimon',
  dragon_ball_super: 'DragonBallSuper',
  vanguard: 'Vanguard',
  star_wars: 'StarWarsUnlimited',
  union_arena: 'UnionArena',
  gundam: 'Gundam',
  sorcery: 'Sorcery',
  palworld: 'Palworld',
  cyberpunk: 'Cyberpunk',
  weiss_schwarz: 'WeissSchwarz',
  force_of_will: 'ForceOfWill',
  world_of_warcraft: 'WorldOfWarcraft',
  battle_spirits_saga: 'BattleSpiritsSaga',
  final_fantasy: 'FinalFantasy',
  star_wars_destiny: 'StarWarsDestiny',
  the_spoils: 'TheSpoils',
  my_little_pony: 'MyLittlePony',
  dragon_born: 'Dragoborne',
};

/** Weiss codes keep the slash (`PXR/S94-T44S`). Pokemon n/m stays the left side. */
function cardmarketCollector(number) {
  const text = String(number || '').trim();
  if (!text) {
    return '';
  }
  if (text.includes('|') || /^\d+[A-Za-z]?\s*\/\s*\d+/.test(text)) {
    return collectorHash(text.includes('|') ? text.split('|').pop() : text);
  }
  return text;
}

export function cardmarketSearchUrl(card = {}, gameId = 'pokemon') {
  const path = CARDMARKET_GAME_PATH[gameId];
  if (!path) {
    return '';
  }
  const row = typeof card === 'object' && card ? card : { name: card };
  const identity = printingIdentity(row);
  const name = String(row.name || '').trim();
  const number = cardmarketCollector(identity.number);
  const url = new URL(`https://www.cardmarket.com/en/${path}/Products/Search`);
  const search = [name, number].filter(Boolean).join(' ');
  if (search) {
    url.searchParams.set('searchString', search);
  }
  return url.toString();
}

export function withPrintingIdentity(card = {}) {
  const identity = printingIdentity(card);
  return {
    ...card,
    number: identity.number,
    rarity: identity.rarity,
    artist: identity.artist || card.artist,
  };
}
