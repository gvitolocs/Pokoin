import assert from 'node:assert/strict';
import fs from 'node:fs';
import test from 'node:test';

const src = fs.readFileSync(new URL('./Wallet.jsx', import.meta.url), 'utf8');
const ids = fs.readFileSync(
  new URL('../../../market/src/wallet-request-id.js', import.meta.url),
  'utf8',
);

test('the wallet page takes its request ids from the tested intent holder', () => {
  // One holder for the page: the id of an intent is minted by the module that
  // rules say keeps it, never inline in a press handler.
  assert.match(
    src,
    /import \{ createRequestIds, walletIntent \} from '@market\/wallet-request-id\.js';/,
  );
  assert.match(src, /const requestIds = createRequestIds\(\);/);
  assert.doesNotMatch(src, /randomUUID/, 'the page must not mint an id per attempt');
  assert.match(ids, /export function createRequestIds/);
  assert.match(ids, /export function walletIntent/);
});

test('a sheet asks its request id from the intent it is sending', () => {
  assert.match(src, /requestIds\.idFor\(walletIntent\('transfer', recipient, amount\)\)/);
  assert.match(src, /requestIds\.idFor\(walletIntent\('withdraw', to, amount\)\)/);
  // …and the id travels with the request it names.
  assert.match(src, /amountPkn: Math\.round\(Number\(amount\)\),\n {16}requestId,\n {14}\}, token\);/);
});

test('a browser that cannot name a request shows that it cannot send PKN safely', () => {
  // The id module throws this sentence, and the page paints the error it caught.
  assert.equal(
    ids.match(/export const UNSAFE_BROWSER_MESSAGE = '([^']+)';/)?.[1],
    'This browser cannot send PKN safely; update it.',
  );
  assert.match(ids, /throw new Error\(UNSAFE_BROWSER_MESSAGE\)/);
  assert.match(src, /setError\(err\.message \|\| 'Something went wrong\.'\)/);
  assert.match(src, /class="wallet-error">\{error\(\)\}/);
});

test('a request id is spent only once its request answered', () => {
  const sheets = [
    {
      opener: 'onTransfer={',
      intent: "walletIntent('transfer'",
      sender: 'await transferAccountBalance(',
    },
    {
      opener: 'onWithdraw={',
      intent: "walletIntent('withdraw'",
      sender: 'await requestPknWithdraw(',
    },
  ];
  for (const sheet of sheets) {
    const opened = src.indexOf(sheet.opener);
    assert.ok(opened >= 0, `${sheet.opener} is not in the page`);
    const after = src.slice(opened + sheet.opener.length);
    // One handler's own body: the slice ends at the next prop of the same
    // element, or at the element's end. A sheet is judged on its own code, so
    // another sheet's settle cannot cover a missing one here.
    const nextProp = after.indexOf('\n            on');
    const elementEnd = after.indexOf('/>');
    const ends = [nextProp, elementEnd].filter((edge) => edge > 0);
    const handler = after.slice(0, ends.length ? Math.min(...ends) : after.length);
    const sent = handler.indexOf(sheet.sender);
    const settled = handler.indexOf('requestIds.settle()');
    assert.ok(handler.includes(sheet.intent), `${sheet.opener}: it names no intent`);
    assert.ok(sent >= 0, `${sheet.opener}: ${sheet.sender} is not awaited`);
    assert.ok(settled > sent, `${sheet.opener}: its id is spent before the request answered`);
    // One id per request: the handler spends exactly the one it took.
    assert.equal(
      handler.split('requestIds.settle()').length - 1,
      1,
      `${sheet.opener}: it spends more than its own id`,
    );
  }
});

// The top-up press handler's own body: the slice ends at the element's end,
// so another sheet's code cannot cover a missing guard here.
function topUpHandler() {
  const opener = 'onTopUp={';
  const opened = src.indexOf(opener);
  assert.ok(opened >= 0, `${opener} is not in the page`);
  const after = src.slice(opened + opener.length);
  const elementEnd = after.indexOf('/>');
  return after.slice(0, elementEnd > 0 ? elementEnd : after.length);
}

test('the top-up sheet shows the pause message instead of the form', () => {
  assert.match(src, /\n  fetchSellerSettings,\n/);
  assert.match(
    src,
    /import \{ pknPauseOf, PKN_TOP_UPS_PAUSED_MESSAGE \} from '@market\/pkn-pause\.js';/,
  );
  assert.match(src, /const \[pknPause, setPknPause\] = createSignal\(undefined\);/);
  assert.match(src, /const topUpsPaused = \(\) => pknPause\(\)\?\.topUps === true;/);
  // One question per page load, once signed in; a failed question behaves as
  // if open — the API refuses the send anyway.
  assert.match(src, /if \(pknPause\(\) !== undefined \|\| !signedIn\(\)\) return undefined;/);
  assert.match(src, /\.catch\(\(\) => \{ if \(!cancelled\) setPknPause\(null\); \}\);/);
  // The sheet shows the message in the form's place, and nowhere else.
  assert.match(src, /topUpsPaused=\{topUpsPaused\(\)\}/);
  assert.match(src, /<Show\s+when=\{props\.topUpsPaused\}\s+fallback=/);
  assert.match(src, /<p class="wallet-sheet-note">\{PKN_TOP_UPS_PAUSED_MESSAGE\}<\/p>/);
  assert.equal((src.match(/\{PKN_TOP_UPS_PAUSED_MESSAGE\}/g) || []).length, 1);
});

test('the page asks the API right before sendPkn and sends only when open', () => {
  const handler = topUpHandler();
  const asked = handler.indexOf('await topUpsOpen()');
  const sent = handler.indexOf('await sendPkn(');
  assert.ok(asked >= 0, 'the handler does not ask the API');
  assert.ok(sent >= 0, 'the handler does not send PKN');
  assert.ok(asked < sent, 'the wallet opens before the answer');
  // Paused and no answer both stop before the wallet: neither calls sendPkn.
  const pausedStop = handler.indexOf('if (!open) throw new Error(PKN_TOP_UPS_PAUSED_MESSAGE);');
  const uncheckedStop = handler.indexOf(
    'if (open === null) throw new Error(TOP_UP_UNCHECKED_MESSAGE);',
  );
  assert.ok(pausedStop >= 0 && pausedStop < sent, 'a paused answer still opens the wallet');
  assert.ok(uncheckedStop >= 0 && uncheckedStop < sent, 'no answer still opens the wallet');
  // The question answers null when it fails and true only for an open answer.
  assert.match(
    src,
    /async function topUpsOpen\(\) \{[\s\S]*?return !pknPauseOf\(data\)\.topUps;[\s\S]*?catch \(_\) \{\s*return null;\s*\}/,
  );
});

test('a top-up that could not be checked sends nothing and says so', () => {
  assert.equal(
    src.match(/const TOP_UP_UNCHECKED_MESSAGE =\n {2}"([^"]+)";/)?.[1],
    "Couldn't check whether top-ups are open. Nothing was sent. Please try again.",
  );
  assert.match(
    topUpHandler(),
    /if \(open === null\) throw new Error\(TOP_UP_UNCHECKED_MESSAGE\);/,
  );
});

test('a refusal after the PKN were sent shows the transaction id to keep', () => {
  assert.equal(
    src.match(/const TOP_UP_SENT_MESSAGE =\n {2}'([^']+)';/)?.[1],
    'Your PKN were sent. Keep this transaction id so they can be credited later:',
  );
  const handler = topUpHandler();
  // The refusal goes through the flow helper: the pause message stands beside
  // the id, and the id is written only from a newer one.
  assert.match(handler, /const message = topUpRefusalMessage\(err\);/);
  assert.match(handler, /setSentTopUpHash\(topUpIdShown\(\{ shown: sentTopUpHash\(\), sent: hash \}\)\);/);
  assert.match(src, /const \[sentTopUpHash, setSentTopUpHash\] = createSignal\(''\);/);
  // The sentence stands once, with the id and its copy button.
  assert.equal((src.match(/\{TOP_UP_SENT_MESSAGE\}/g) || []).length, 1);
  assert.match(
    src,
    /<Show when=\{sentTopUpHash\(\)\}>\n {10}<p class="wallet-error">\{TOP_UP_SENT_MESSAGE\}<\/p>\n {10}<CopyRow label="Transaction id" value=\{sentTopUpHash\(\)\} \/>\n {8}<\/Show>/,
  );
});

// The payouts pause reads the same answer as the top-ups: one question per page
// load, and the message in the withdraw form's place.
function withdrawSheet() {
  const from = src.indexOf('function WithdrawSheet(props) {');
  const to = src.indexOf('function TopUpSheet(props) {');
  assert.ok(from >= 0 && to > from, 'the withdraw sheet is not in the page');
  return src.slice(from, to);
}

test('the withdraw sheet shows the pause message instead of the form', () => {
  assert.match(src, /import \{ PKN_PAYOUTS_PAUSED_MESSAGE \} from '@market\/pkn-pause\.js';/);
  assert.match(src, /const payoutsPaused = \(\) => pknPause\(\)\?\.payouts === true;/);
  assert.match(src, /payoutsPaused=\{payoutsPaused\(\)\}/);
  const sheet = withdrawSheet();
  assert.match(sheet, /<Show\s+when=\{props\.payoutsPaused\}\s+fallback=\{\(/);
  // The form stands inside the fallback, so paused hides it and the message
  // stands in its place — once, and not beside the form.
  const fallback = sheet.indexOf('fallback={(');
  const form = sheet.indexOf('props.onWithdraw(to, String(value));');
  const message = sheet.indexOf('<p class="wallet-sheet-note">{PKN_PAYOUTS_PAUSED_MESSAGE}</p>');
  assert.ok(fallback > 0, 'the sheet has no fallback');
  assert.ok(form > fallback, 'the withdraw handler is not inside the fallback');
  assert.ok(message > form, 'the message does not stand in the form place');
  assert.equal((sheet.match(/\{PKN_PAYOUTS_PAUSED_MESSAGE\}/g) || []).length, 1);
});

test('one answer rules the withdraw sheet, and an unanswered one leaves it as it is', () => {
  // The same question the top-up sheet reads: undefined is a question still
  // open, null a question that failed, and only the API's own `payouts: true`
  // hides the form — a missing field is not a pause.
  assert.match(src, /const \[pknPause, setPknPause\] = createSignal\(undefined\);/);
  assert.match(src, /if \(pknPause\(\) !== undefined \|\| !signedIn\(\)\) return undefined;/);
  assert.match(src, /if \(!ask\) return undefined;/);
  assert.match(src, /\.catch\(\(\) => \{ if \(!cancelled\) setPknPause\(null\); \}\);/);
  assert.match(src, /const topUpsPaused = \(\) => pknPause\(\)\?\.topUps === true;/);
  assert.equal((src.match(/payoutsPaused=\{payoutsPaused\(\)\}/g) || []).length, 1);
  assert.equal((src.match(/topUpsPaused=\{topUpsPaused\(\)\}/g) || []).length, 1);
});
