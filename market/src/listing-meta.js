import { flagSrc, getSearchLang, hasFlagFile, isSearchLang } from './locale.js';
import { countryFlagEmoji, shipFromCountryName } from './ship-countries.js';

const CONDITION_TONE = {
  NM: 'nm',
  M: 'nm',
  MINT: 'nm',
  NEARMINT: 'nm',
  'NEAR MINT': 'nm',
  EX: 'ex',
  EXCELLENT: 'ex',
  SP: 'sp',
  LP: 'sp',
  SLIGHTLYPLAYED: 'sp',
  'SLIGHTLY PLAYED': 'sp',
  LIGHTLYPLAYED: 'sp',
  'LIGHTLY PLAYED': 'sp',
  MP: 'mp',
  MODERATELYPLAYED: 'mp',
  'MODERATELY PLAYED': 'mp',
  PL: 'pl',
  PLAYED: 'pl',
  // CardTrader "HP" / Heavily Played is not a Pokoin grade — map to PL.
  HP: 'pl',
  HEAVILYPLAYED: 'pl',
  'HEAVILY PLAYED': 'pl',
  PO: 'poor',
  POOR: 'poor',
  D: 'poor',
  DMG: 'poor',
  DAMAGED: 'poor',
};

const COUNTRY_LABEL = {
  IT: 'Italy',
  US: 'United States',
  DE: 'Germany',
  FR: 'France',
  ES: 'Spain',
  GB: 'United Kingdom',
  UK: 'United Kingdom',
  NL: 'Netherlands',
  PL: 'Poland',
  PT: 'Portugal',
  BE: 'Belgium',
  AT: 'Austria',
  CH: 'Switzerland',
  DK: 'Denmark',
  SE: 'Sweden',
  HU: 'Hungary',
  IE: 'Ireland',
  CZ: 'Czechia',
  SK: 'Slovakia',
  SI: 'Slovenia',
  HR: 'Croatia',
  RO: 'Romania',
  BG: 'Bulgaria',
  GR: 'Greece',
  FI: 'Finland',
  EE: 'Estonia',
  LV: 'Latvia',
  LT: 'Lithuania',
  LU: 'Luxembourg',
  MT: 'Malta',
  CY: 'Cyprus',
  JP: 'Japan',
  KR: 'South Korea',
  CN: 'China',
  TW: 'Taiwan',
  ID: 'Indonesia',
  TH: 'Thailand',
  VN: 'Vietnam',
  AU: 'Australia',
  CA: 'Canada',
};

const COUNTRY_FLAG = {
  GB: 'en',
  UK: 'en',
  KR: 'ko',
  CN: 'zh',
  TW: 'zht',
  VN: 'vi',
};

export function listingSellerName(offer) {
  return String(offer?.sellerName || offer?.sellerDisplayName || '').trim();
}

/** True when a stored seller label looks like an email (never show publicly). */
export function isEmailLikeSellerLabel(value) {
  return String(value || '').includes('@');
}

/** Public-facing seller label: never show email; fall back to handle. */
export function publicListingSellerName(offer, fallback = '') {
  const name = listingSellerName(offer);
  if (name && !isEmailLikeSellerLabel(name)) {
    return name;
  }
  const handle = String(fallback || '').trim() || sellerHandle(offer);
  return handle;
}

/** Public Shop chip label: username/handle first — never displayName or email. */
export function publicShopSellerLabel(offer) {
  const handle = sellerHandle(offer);
  if (handle) {
    return handle;
  }
  if (isReserveSeller(offer)) {
    const name = listingSellerName(offer);
    if (name && !isEmailLikeSellerLabel(name)) {
      return name;
    }
    return 'Pokoin Reserve';
  }
  return 'Pokoin';
}

export function isReserveSeller(offer) {
  const name = listingSellerName(offer).toLowerCase();
  const label = String(offer?.sellerReputationLabel || '').toLowerCase();
  return label === 'pknreserve' || name === 'pknreserve' || name === 'pokoin reserve';
}

export function sellerHandle(offer) {
  if (isReserveSeller(offer)) {
    return '';
  }
  const claimed = String(offer?.sellerUsername || '').trim().replace(/^@/, '');
  if (
    claimed
    && claimed.toLowerCase() !== 'pokoin'
    && claimed.toLowerCase() !== 'pknreserve'
    && !isEmailLikeSellerLabel(claimed)
  ) {
    return claimed;
  }
  const name = listingSellerName(offer);
  if (!name || name.toLowerCase() === 'pokoin' || isEmailLikeSellerLabel(name)) {
    return '';
  }
  return name.replace(/^@/, '').trim();
}

/**
 * Public shop URL. Prefer a real handle; when only sellerUid is known (common
 * for CardTrader-linked native listings with a display name), still link and
 * pass sellerUid so the shop API can skip the Firestore username lookup.
 */
export function sellerHref(offer, lang = getSearchLang()) {
  const handle = sellerHandle(offer);
  const uid = String(offer?.sellerUid || offer?.seller_uid || '').trim();
  if (!handle && !uid) return '';
  const code = isSearchLang(lang) ? String(lang).toLowerCase() : 'en';
  const slug = handle || (uid ? `seller-${uid.slice(0, 12)}` : '');
  if (!slug) return '';
  const path = `/marketplace/${code}/users/${encodeURIComponent(slug)}`;
  return uid ? `${path}?sellerUid=${encodeURIComponent(uid)}` : path;
}

export function conditionKey(condition) {
  return String(condition || '')
    .replace(/[^a-z0-9]+/gi, ' ')
    .trim()
    .toUpperCase();
}

export function conditionTone(condition) {
  const key = conditionKey(condition);
  if (!key) return '';
  if (CONDITION_TONE[key]) return CONDITION_TONE[key];
  const compact = key.replace(/\s+/g, '');
  return CONDITION_TONE[compact] || CONDITION_TONE[key.split(' ')[0]] || '';
}

export function conditionShort(condition) {
  const tone = conditionTone(condition);
  if (tone === 'nm') return 'NM';
  if (tone === 'ex') return 'EX';
  if (tone === 'sp') return 'SP';
  if (tone === 'mp') return 'MP';
  if (tone === 'pl') return 'PL';
  if (tone === 'poor') return 'PO';
  const text = String(condition || '').trim();
  return text || 'NM';
}

const CONDITION_LABEL = Object.freeze({
  nm: 'Near Mint',
  ex: 'Excellent',
  sp: 'Slightly Played',
  mp: 'Moderately Played',
  pl: 'Played',
  poor: 'Poor',
});

/** Spelled-out grade for a chip's alt/title: "Poor", not "PO". */
export function conditionLabel(condition) {
  return CONDITION_LABEL[conditionTone(condition)] || String(condition || '').trim() || 'Near Mint';
}

/** CardTrader-style condition chip SVG (one file per grade).
 *
 * Assets live in `market/public/conditions/` (see README there):
 *   nm.svg · sp.svg · mp.svg · pl.svg · po.svg (red Poor)
 * Intrinsic size 40×28. Served as `/conditions/{file}` like `/flags/*.svg`.
 * EX reuses NM; LP/SP share Slightly Played; CT Heavily Played → PL.
 */
const CONDITION_CHIP_FILE = Object.freeze({
  nm: 'nm.svg',
  ex: 'nm.svg',
  sp: 'sp.svg',
  mp: 'mp.svg',
  pl: 'pl.svg',
  poor: 'po.svg',
});

/** Background/foreground of each condition swatch, identical to `conditions/*.svg`.
 * The four lighter greens/ambers take black text; Poor and the safe fallback keep
 * white. `fallback` is a real red but no grade — a missing/unknown condition must
 * never claim NM. */
export const CONDITION_CHIP_COLORS = Object.freeze({
  nm: { background: '#6f8f3a', color: '#000000' },
  ex: { background: '#6f8f3a', color: '#000000' },
  sp: { background: '#9bb84a', color: '#000000' },
  mp: { background: '#d4a017', color: '#000000' },
  pl: { background: '#c45a22', color: '#000000' },
  poor: { background: '#d32f2f', color: '#ffffff' },
  fallback: { background: '#d0202a', color: '#ffffff' },
});

/** Palette row for a condition; the safe red (no grade) when it is missing/unknown. */
export function conditionChipColors(condition) {
  const tone = conditionTone(condition);
  return CONDITION_CHIP_COLORS[tone] || CONDITION_CHIP_COLORS.fallback;
}

/** Public URL for the SVG chip matching this condition grade. */
export function conditionChipSrc(condition) {
  const tone = conditionTone(condition) || 'nm';
  const file = CONDITION_CHIP_FILE[tone] || 'nm.svg';
  const base = (typeof import.meta !== 'undefined' && import.meta.env && import.meta.env.BASE_URL) || '/';
  return `${base}conditions/${file}`;
}

export function listingLanguageCode(language) {
  const raw = String(language || '').trim().toLowerCase();
  if (!raw) return '';
  if (raw === 'ja' || raw === 'jpn') return 'jp';
  if (raw === 'zhs' || raw === 'cn') return 'zh';
  if (raw === 'zht' || raw === 'tw') return 'zht';
  if (isSearchLang(raw)) return raw;
  const two = raw.slice(0, 2);
  if (two === 'zh' && raw.includes('t')) return 'zht';
  return isSearchLang(two) ? two : '';
}

export function listingLanguageFlag(language) {
  const code = listingLanguageCode(language);
  if (!code) return null;
  return {
    code,
    src: flagSrc(code),
    label: code.toUpperCase(),
  };
}

export function sellerCountryCode(country) {
  const raw = String(country || '').trim().toUpperCase();
  // EU is not a ship-from country — never paint the EU mark on listings.
  if (!raw || raw === 'EU' || raw === 'EUROPE' || raw === 'EUROPEAN UNION') return '';
  if (COUNTRY_FLAG[raw]) return COUNTRY_FLAG[raw];
  const lower = raw.toLowerCase();
  if (isSearchLang(lower) || lower === 'us') return lower;
  if (raw.length === 2) return lower;
  return '';
}

/** ISO alpha-2 for chips (HU, IT). Empty when missing or EU. */
export function sellerCountryShort(country) {
  const raw = String(country || '').trim().toUpperCase();
  if (!raw || raw === 'EU' || raw === 'EUROPE' || raw === 'EUROPEAN UNION') return '';
  if (raw === 'UK') return 'GB';
  return /^[A-Z]{2}$/.test(raw) ? raw : '';
}

export function sellerCountryLabel(country) {
  const raw = String(country || '').trim().toUpperCase();
  if (!raw || raw === 'EU' || raw === 'EUROPE' || raw === 'EUROPEAN UNION') return '';
  return COUNTRY_LABEL[raw] || shipFromCountryName(raw) || raw;
}

export function sellerCountryFlag(country) {
  const short = sellerCountryShort(country);
  const code = sellerCountryCode(country);
  if (!short && !code) return null;
  const emoji = countryFlagEmoji(short || code);
  return {
    code: code || String(short || '').toLowerCase(),
    short: short || String(code || '').toUpperCase(),
    emoji,
    // No image for this country (DK, SE, AT…): the emoji, never flagSrc's UK fallback.
    src: code && hasFlagFile(code) ? flagSrc(code) : '',
    label: sellerCountryLabel(country) || short || String(code || '').toUpperCase(),
  };
}

export function listingExtraTags(offer) {
  const tags = [];
  const foil = String(offer?.foilState || '').toLowerCase();
  if (offer?.reverse || foil === 'reverse') tags.push('Reverse');
  else if (foil === 'foil') tags.push('Foil');
  else if (foil === 'holo') tags.push('Holo');
  if (offer?.firstEdition) tags.push('1st Ed.');
  if (offer?.sealed) tags.push('Sealed');
  if (offer?.graded) {
    tags.push([offer.gradingCompany, offer.grade].filter(Boolean).join(' ') || 'Graded');
  }
  if (offer?.signed) tags.push('Signed');
  if (offer?.reserveAvailable) tags.push('Reserve');
  if (offer?.nftAvailable) tags.push('NFT');
  return tags;
}
