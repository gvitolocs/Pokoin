import assert from 'node:assert/strict';
import test from 'node:test';
import {
  exclusivePrintLanguage,
  exclusivePrintLabel,
  readListingLanguageForPrint,
} from './exclusive-print-language.js';
import { deskLanguageChoice } from './listing-languages.js';
import { deskOfferLanguage, listedDealLanguages, matchDeal, offerLanguage } from './card-desk.js';

const yasuo = { id: '806602', card_id: '806602', name: 'Yasuo - Unforgiven' };

test('the Korean-exclusive Riftbound promos are Korean printings', () => {
  assert.equal(exclusivePrintLanguage('riftbound', yasuo), 'KO');
  assert.equal(exclusivePrintLanguage('riftbound', { card_id: '808824' }), 'KO');
  assert.equal(exclusivePrintLanguage('riftbound', { id: '817408' }), 'KO');
  assert.equal(exclusivePrintLabel('riftbound', yasuo), 'Korean print');
});

test('other cards and other games have no exclusive print language', () => {
  assert.equal(exclusivePrintLanguage('riftbound', { id: '661766' }), '');
  assert.equal(exclusivePrintLanguage('pokemon', yasuo), '');
  assert.equal(exclusivePrintLabel('pokemon', yasuo), '');
});

test('a blank or EN listing on a Korean-only printing reads as KO on the desk', () => {
  assert.equal(readListingLanguageForPrint('EN', 'KO'), 'KO');
  assert.equal(readListingLanguageForPrint('', 'KO'), 'KO');
  assert.equal(readListingLanguageForPrint('ZH', 'KO'), 'ZH');
  assert.equal(readListingLanguageForPrint('EN', ''), 'EN');
  const card = { ...yasuo, printLanguage: 'KO' };
  const offer = { language: 'EN', condition: 'NM', pricePkn: 64022, quantityAvailable: 2, status: 'active' };
  assert.equal(deskOfferLanguage(offer, card), 'KO');
  // The sell form keeps the stored language.
  assert.equal(offerLanguage(offer, card), 'EN');
  assert.deepEqual(listedDealLanguages([offer], card), ['KO']);
  assert.equal(matchDeal([offer], 'KO', 'NM', card)?.pricePkn, 64022);
  assert.equal(matchDeal([offer], 'EN', 'NM', card), null);
});

test('a Korean-only Riftbound desk opens on KO, a pressed chip still wins', () => {
  const base = { game: 'riftbound', data: ['KO'] };
  assert.equal(deskLanguageChoice({ ...base, chosen: 'EN', printLanguage: 'KO' }), 'KO');
  assert.equal(deskLanguageChoice({ ...base, chosen: '', printLanguage: 'KO' }), 'KO');
  assert.equal(deskLanguageChoice({ ...base, chosen: 'EN', printLanguage: 'KO', pinned: true }), 'EN');
  assert.equal(deskLanguageChoice({ game: 'riftbound', chosen: 'EN' }), 'EN');
});
