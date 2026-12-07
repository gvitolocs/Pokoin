/**
 * Printings that exist in exactly one printed language, keyed by game and
 * public card id.
 *
 * Riftbound's CardTrader catalog files the Korean-exclusive promos under the
 * shared "Promos" expansion, so the expansion's print nationality cannot say
 * they are Korean, and the blueprint carries no language property. Their
 * scans print "· KR" in the footer. Read from the catalog scans on
 * 2026-12-07 (footer OCR of every Riftbound promo): three printings.
 *
 *   806602  Yasuo - Unforgiven (CardTrader name), Promos 076b,
 *           "2026 Fan Festa Promo" — footer OGN·076b/298·P·KR (Yasuo, Remorseful)
 *   808824  Jinx - Demolitionist, Promos, "2026 Fan Festa Promo"
 *           — footer OGN·030/298·P·KR (Launch Special Edition)
 *   817408  Ahri - Nine-Tailed Fox, Promos 303a, "Korean Exclusive | Signed"
 *           — footer OGN·303a/298·S·KR
 */
const EXCLUSIVE_PRINT_LANGUAGE = {
  riftbound: {
    806602: 'KO',
    808824: 'KO',
    817408: 'KO',
  },
};

export const PRINT_LANGUAGE_NAMES = {
  KO: 'Korean',
  ZH: 'Chinese',
  FR: 'French',
  EN: 'English',
};

/** Listing-language code of the only language this printing exists in, or ''. */
export function exclusivePrintLanguage(game, card) {
  const table = EXCLUSIVE_PRINT_LANGUAGE[String(game || '').trim().toLowerCase()];
  if (!table || !card) return '';
  for (const key of [card.id, card.card_id, card.cardId]) {
    const id = String(key ?? '').trim();
    if (id && Object.hasOwn(table, id)) return table[id];
  }
  return '';
}

/** Desk caption under the scan: "Korean print". */
export function exclusivePrintLabel(game, card) {
  const code = exclusivePrintLanguage(game, card);
  return code ? `${PRINT_LANGUAGE_NAMES[code] || code} print` : '';
}

/**
 * A listing's language as the desk should read it for this printing. A
 * CardTrader product of a Riftbound blueprint has no language property, so
 * the seller import stores its default EN; on a printing that only exists in
 * Korean that EN is the import default, not an English copy. Display only:
 * the stored listing is not changed.
 */
export function readListingLanguageForPrint(language, printLanguage) {
  const code = String(language || '').trim().toUpperCase();
  if (printLanguage && (!code || code === 'EN')) return printLanguage;
  return code;
}
