import assert from 'node:assert/strict';
import fs from 'node:fs';
import test from 'node:test';

// Source pins for the PKN payouts pause on /exchange: the page asks the API
// once, the WPKN exchange card shows the message instead of its buttons while
// payouts are paused, and PokoinSwap is untouched.
const src = fs.readFileSync(new URL('./Exchange.jsx', import.meta.url), 'utf8');

function wpknCard() {
  const from = src.indexOf('<h2>WPKN exchange</h2>');
  const to = src.indexOf('<h2>PokoinSwap</h2>');
  assert.ok(from >= 0 && to > from, 'the WPKN card is not in the page');
  return src.slice(from, to);
}

function swapCard() {
  const from = src.indexOf('<h2>PokoinSwap</h2>');
  assert.ok(from >= 0, 'the PokoinSwap card is not in the page');
  return src.slice(from);
}

test('the page asks the payouts switch once and reads it only as an answer', () => {
  assert.match(
    src,
    /import \{ pknPauseOf, PKN_PAYOUTS_PAUSED_MESSAGE \} from '@market\/pkn-pause\.js';/,
  );
  assert.match(src, /fetchSellerSettings\(token\)/);
  assert.equal((src.match(/fetchSellerSettings\(token\)/g) || []).length, 1);
  // undefined = not asked yet, null = the question failed, object = the answer.
  assert.match(src, /const \[pknPause, setPknPause\] = createSignal\(undefined\);/);
  assert.match(src, /const payoutsPaused = \(\) => pknPause\(\)\?\.payouts === true;/);
  // One question per page load, once signed in; a failed question behaves as
  // if open — the API refuses the request anyway.
  assert.match(src, /if \(pknPause\(\) !== undefined \|\| !signedIn\(\)\) return undefined;/);
  assert.match(src, /if \(!ask\) return undefined;/);
  assert.match(src, /\.catch\(\(\) => \{ if \(!cancelled\) setPknPause\(null\); \}\);/);
});

test('the WPKN exchange shows the pause message instead of its buttons', () => {
  const card = wpknCard();
  assert.match(card, /<Show\s+when=\{payoutsPaused\(\)\}\s+fallback=\{\(/);
  // The buttons stand inside the fallback, so paused hides them and the message
  // stands in their place — once, and not beside the buttons.
  const fallback = card.indexOf('fallback={(');
  const actions = card.indexOf('wallet-tool-actions');
  const message = card.indexOf('<p class="wallet-card-lede">{PKN_PAYOUTS_PAUSED_MESSAGE}</p>');
  assert.ok(fallback > 0, 'the card has no fallback');
  assert.ok(actions > fallback, 'the buttons are not inside the fallback');
  assert.ok(message > actions, 'the message does not stand in the buttons place');
  assert.equal((card.match(/\{PKN_PAYOUTS_PAUSED_MESSAGE\}/g) || []).length, 1);
  // The send it hides is still the page's own: it comes back when open.
  assert.match(
    card,
    /await requestWpknExchange\(\{ quoteId, direction: wpknDirection\(\), toAddress: walletAddress\(\) \}, token\);/,
  );
  assert.match(card, /await fetchWpknQuote\(/);
});

test('PokoinSwap works as now while payouts are paused', () => {
  const swap = swapCard();
  // The AMM swap is not a PKN payout: it keeps its buttons and its send.
  assert.match(swap, /wallet-tool-actions/);
  assert.match(swap, /await sendSwapTransaction\(/);
  assert.doesNotMatch(swap, /payoutsPaused/);
  assert.doesNotMatch(swap, /PKN_PAYOUTS_PAUSED_MESSAGE/);
  assert.doesNotMatch(swap, /fetchSellerSettings/);
});

test('an unanswered question leaves the page as it is', () => {
  // A missing field is not a pause: an older API answers without pknPaused,
  // and a question that fails answers null. Neither hides the buttons.
  assert.doesNotMatch(src, /pknPause\(\)\?\.payouts !== true/);
  assert.doesNotMatch(src, /pknPause\(\) === null/);
  assert.equal((src.match(/payoutsPaused\(\)/g) || []).length, 1);
});