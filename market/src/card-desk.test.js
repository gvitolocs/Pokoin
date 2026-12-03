import assert from 'node:assert/strict';
import test from 'node:test';

import { canonicalCondition, canonicalLanguage } from './card-desk.js';

// PH-C051 N5: a card-desk deep link's `?condition=` / `?language=` must map to a
// CANONICAL desk code only on an exact (trimmed, case-insensitive) match. The
// lenient conditionTone / listingLanguageCode let "NM ZZZ" read as NM and "ENXYZ"
// slice to en — these reject them, so no unnormalised value reaches the desk.
test('canonicalCondition maps only an exact desk condition code (PH-C051 N5)', () => {
  assert.equal(canonicalCondition('NM'), 'NM');
  assert.equal(canonicalCondition('nm'), 'NM'); // case-insensitive → canonical
  assert.equal(canonicalCondition('  sp  '), 'SP'); // trimmed
  assert.equal(canonicalCondition('poor'), 'Poor'); // canonical casing wins
  assert.equal(canonicalCondition('Poor'), 'Poor');
  // Not codes: a trailing word, a prefix, or a label — all ignored (the old lenient bug).
  assert.equal(canonicalCondition('NM ZZZ'), '');
  assert.equal(canonicalCondition('Near Mint'), '');
  assert.equal(canonicalCondition('N'), '');
  assert.equal(canonicalCondition(''), '');
  assert.equal(canonicalCondition(null), '');
  assert.equal(canonicalCondition(undefined), '');
});

test('canonicalLanguage maps only an exact desk language code (PH-C051 N5)', () => {
  assert.equal(canonicalLanguage('EN'), 'EN');
  assert.equal(canonicalLanguage('en'), 'EN');
  assert.equal(canonicalLanguage(' jp '), 'JP');
  assert.equal(canonicalLanguage('ZHT'), 'ZHT');
  // Not codes: a suffix that would have sliced to en, a Japanese 2-letter that is
  // not the desk code, and empties — all ignored.
  assert.equal(canonicalLanguage('ENXYZ'), '');
  assert.equal(canonicalLanguage('JA'), '');
  assert.equal(canonicalLanguage(''), '');
  assert.equal(canonicalLanguage(null), '');
  assert.equal(canonicalLanguage(undefined), '');
});
