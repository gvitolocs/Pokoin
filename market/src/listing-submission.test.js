import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';

import {
  createSubmissionKey,
  listingAlreadySent,
  listingEditHref,
  newSubmissionKey,
  settlesSubmissionKey,
} from './listing-submission.js';
import { createListing } from './api.js';

const IS_UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/;

// A desk body (market/src/listing-row-edit.js) trimmed to what this contract reads.
const BODY = { cardId: '813624', sellerName: 'alice', pricePkn: 40, quantityAvailable: 1 };

/**
 * One run against the listings API: `send` is one press of the seller's List button
 * and answers from `answers` — `{ status, body }`, or an Error, the way a connection
 * that never answered is — while `sent` collects every body that went out, newest
 * last. `fetch` and `window` are put back whatever the run does.
 */
async function withServer(run) {
  const previousFetch = globalThis.fetch;
  const previousWindow = globalThis.window;
  const answers = [];
  const sent = [];
  globalThis.window = {
    location: { hostname: 'pokoin.com', pathname: '/marketplace/en/cards/813624', search: '' },
  };
  globalThis.fetch = async (url, options) => {
    sent.push(JSON.parse(options.body));
    const answer = answers.shift();
    if (answer instanceof Error) throw answer;
    return {
      ok: answer.status < 400,
      status: answer.status,
      headers: { get: () => '' },
      text: async () => JSON.stringify(answer.body ?? {}),
    };
  };
  async function send(submission, answer, body = BODY) {
    answers.push(answer);
    try {
      return { data: await createListing(body, 'token', submission), threw: null };
    } catch (err) {
      return { data: null, threw: err };
    }
  }
  try {
    return await run({ send, sent, lastSent: () => sent[sent.length - 1] });
  } finally {
    globalThis.fetch = previousFetch;
    if (previousWindow === undefined) delete globalThis.window;
    else globalThis.window = previousWindow;
  }
}

/** One run as a page whose `crypto` is `value`: put back whatever it does. */
async function withCrypto(value, run) {
  const stored = Object.getOwnPropertyDescriptor(globalThis, 'crypto');
  try {
    Object.defineProperty(globalThis, 'crypto', { configurable: true, writable: true, value });
    return await run();
  } finally {
    if (stored) Object.defineProperty(globalThis, 'crypto', stored);
    else delete globalThis.crypto;
  }
}

const reused = (listingId = 'L-77') => ({
  status: 409,
  body: { code: 'submission_key_reused', listingId, error: 'Submission key already used.' },
});
const gone = { status: 409, body: { code: 'submission_listing_gone', error: 'Submission key already used.' } };
const made = { status: 200, body: { listing: { id: 'L-77', pricePkn: 40 } } };
const lost = () => new TypeError('Failed to fetch');

test('one holder makes one key, when the first send needs it', () => {
  let minted = 0;
  const submission = createSubmissionKey(() => {
    minted += 1;
    return 'k-00000001';
  });
  assert.equal(minted, 0, 'a listing that is never sent names nothing');
  assert.equal(submission.key(), 'k-00000001');
  assert.equal(submission.key(), 'k-00000001', 'and the same key on every further send');
  assert.equal(minted, 1);
});

test('a lost answer, then a 401, then a success: all three sends carry one key', async () => {
  await withServer(async ({ send, lastSent }) => {
    const submission = createSubmissionKey();
    const first = await send(submission, lost());
    assert.equal(first.threw?.message, 'The network request failed.', 'the send went out and never answered');
    const key = lastSent().submissionKey;
    assert.match(key, IS_UUID);

    const second = await send(submission, { status: 401, body: { error: 'Sign in again.' } });
    assert.equal(second.threw.status, 401);
    assert.equal(lastSent().submissionKey, key, 'a 401 cannot say the listing was never made');

    const third = await send(submission, made);
    assert.equal(lastSent().submissionKey, key, 'the send that finally answered is the same send');
    assert.equal(third.data.listing.id, 'L-77');
  });
});

test('a listing sent after a settled key is another listing, under a new key', async () => {
  await withServer(async ({ send, lastSent }) => {
    const submission = createSubmissionKey();
    await send(submission, made);
    const spent = lastSent().submissionKey;
    await send(submission, made);
    assert.notEqual(lastSent().submissionKey, spent);
  });
});

test('the price the seller changed between two sends does not change the key', async () => {
  await withServer(async ({ send, lastSent }) => {
    const submission = createSubmissionKey();
    await send(submission, lost());
    const key = lastSent().submissionKey;
    // The ask moves and the seller presses again: it is still the same listing they are
    // trying to make, so the server is sent the key it has not settled.
    await send(submission, lost(), { ...BODY, pricePkn: 36 });
    assert.equal(lastSent().submissionKey, key);
    assert.equal(lastSent().pricePkn, 36, 'the field that moved rides along with the kept key');
  });
});

test('a 408, a 429, a 500 and a dead connection all keep the key', async () => {
  await withServer(async ({ send, lastSent }) => {
    for (const answer of [
      { status: 408, body: { error: 'Timeout.' } },
      { status: 429, body: { error: 'Too many requests.' } },
      { status: 500, body: { error: 'Server error.' } },
      lost(),
    ]) {
      const submission = createSubmissionKey();
      const key = submission.key();
      await send(submission, answer);
      assert.equal(lastSent().submissionKey, key);
      // Pressing again after any of these is the same send, not a second listing.
      await send(submission, answer);
      assert.equal(lastSent().submissionKey, key, `${answer.status || 'a lost answer'} keeps the key`);
    }
  });
});

test('both 409 codes and a success spend the key, and nothing else does', async () => {
  await withServer(async ({ send }) => {
    for (const answer of [reused(), gone, made]) {
      const submission = createSubmissionKey();
      const key = submission.key();
      await send(submission, answer);
      assert.notEqual(submission.key(), key, `${answer.body.code || 'the success'} settles it`);
    }
    for (const answer of [
      { status: 409, body: { code: 'cardtrader_refused', error: 'CardTrader said no.' } },
      { status: 400, body: { code: 'submission_key_reused' } },
      { status: 409, body: { error: 'no code here' } },
    ]) {
      const submission = createSubmissionKey();
      const key = submission.key();
      await send(submission, answer);
      assert.equal(submission.key(), key, `${answer.status} ${answer.body.code || 'without our code'} keeps it`);
    }
  });
  assert.equal(settlesSubmissionKey(reused()), true);
  assert.equal(settlesSubmissionKey(gone), true);
  assert.equal(settlesSubmissionKey({ status: 409, body: { code: 'quantity_changed' } }), false);
  assert.equal(settlesSubmissionKey(null), false);
});

test('code and listingId reach the caller the way status and body do', async () => {
  await withServer(async ({ send }) => {
    const { threw } = await send(createSubmissionKey(), reused('L-900'));
    assert.equal(threw.status, 409);
    assert.equal(threw.code, 'submission_key_reused');
    assert.equal(threw.listingId, 'L-900');
    assert.equal(threw.body.listingId, 'L-900', 'the body carries them as it always did');
    const other = await send(createSubmissionKey(), { status: 400, body: { error: 'Bad ask.' } });
    assert.equal(other.threw.code, '');
    assert.equal(other.threw.listingId, '');
  });
});

test('a spent key says the card is listed already, and how to press again', () => {
  const taken = listingAlreadySent(reused('L-900'));
  assert.equal(taken.listingId, 'L-900');
  assert.equal(
    taken.line,
    'This card is already listed. Open that listing to change its price. Press the button again only if you want to list another copy.',
  );
  // A surface that shows no link says where the listing is instead.
  assert.equal(taken.boardLine, `${taken.line} You find it under MyPokoin.`);
  const removed = listingAlreadySent(gone);
  assert.equal(removed.listingId, '', 'a listing that is gone has no id to open');
  assert.equal(
    removed.line,
    'You listed this card a moment ago, but that listing is gone. Press the button again to list it once more.',
  );
  assert.equal(removed.boardLine, removed.line, 'nothing is left to find');
  assert.equal(listingAlreadySent({ status: 409, body: { code: 'quantity_changed' } }), null);
  assert.equal(listingAlreadySent(lost()), null);
});

test('the key of one holder is never the key of another', () => {
  const keys = new Set();
  for (let index = 0; index < 200; index += 1) keys.add(createSubmissionKey().key());
  assert.equal(keys.size, 200, 'two rows of one card are two sends');
  assert.match(newSubmissionKey(), IS_UUID);
  assert.equal(newSubmissionKey().length, 36);
  assert.notEqual(newSubmissionKey(), newSubmissionKey());
});

test('a page without randomUUID names its key from getRandomValues', async () => {
  // A page served outside a secure context has no randomUUID to borrow, and listing
  // a card cannot wait for the browser to grow one.
  let seed = 3;
  await withCrypto({
    randomUUID: undefined,
    getRandomValues: (bytes) => {
      for (let index = 0; index < bytes.length; index += 1) {
        seed = (seed * 37 + 17) % 256;
        bytes[index] = seed;
      }
      return bytes;
    },
  }, () => {
    const first = newSubmissionKey();
    assert.match(first, IS_UUID, 'the v4 bits of a UUID, whatever made its bytes');
    assert.equal(first.length, 36);
    assert.match(createSubmissionKey().key(), IS_UUID, 'the holder takes the same route');
    assert.notEqual(newSubmissionKey(), first, 'and a different key every time');
  });
});

test('a page with neither key maker lists the card under no key', async () => {
  await withServer(async ({ send, sent, lastSent }) => withCrypto(
    { randomUUID: undefined, getRandomValues: undefined },
    async () => {
      assert.equal(newSubmissionKey(), '', 'there is no name this page can make');
      const { data, threw } = await send(createSubmissionKey(), made);
      assert.equal(threw, null, 'the listing is sent all the same');
      assert.equal(data.listing.id, 'L-77');
      assert.equal(sent.length, 1);
      assert.deepEqual(lastSent(), BODY, 'no empty submissionKey, only no submissionKey');
    },
  ));
});

test('a send without a holder posts the body it was handed, and no key', async () => {
  await withServer(async ({ send, lastSent }) => {
    const { data } = await send(null, made);
    assert.deepEqual(data, made.body);
    assert.deepEqual(lastSent(), BODY, 'no submissionKey, every other field as it came in');
    await send(null, made, { ...BODY, cardId: 991 });
    assert.deepEqual(lastSent(), { ...BODY, cardId: 991 });
  });
});

test('the listing a spent key names opens on the MyPokoin board', () => {
  assert.equal(listingEditHref('L-900'), '/mypokoin?listing=L-900');
  assert.equal(listingEditHref(42), '/mypokoin?listing=42');
  assert.equal(listingEditHref('  '), '/mypokoin?listing=');
  assert.equal(listingEditHref('a b'), '/mypokoin?listing=a%20b');
});

test('a key is memory only: no storage, no cookie, no request of its own', () => {
  const source = readFileSync(new URL('./listing-submission.js', import.meta.url), 'utf8');
  assert.doesNotMatch(source, /localStorage|sessionStorage|indexedDB|document\.cookie|fetch\(/);
});
