// The checkout quote round, wired the way the page wires it and driven with
// mocked timers: one request per change of the request, of the pause, of the
// round or of a tab coming back to a quote older than five minutes, and none
// for an answer that changes nothing. Runs as a child process with the browser
// condition, where Solid's effects do run, and prints one line of JSON.
import { mock } from 'node:test';
import { createEffect, createMemo, createRoot, createSignal, flush } from 'solid-js';
import { createCheckoutQuote, refusalAsksAgain } from './checkout-quote.js';
import { quoteAfterCardPause } from './pkn-pause-flow.js';
import {
  checkoutParcelShipping,
  checkoutRequestBody,
  checkoutSellerParcels,
} from '../../../market/src/checkout-model.js';

mock.timers.enable({ apis: ['setTimeout', 'Date'] });

// One card from one Italian seller, mailed to Denmark: the lane the page books.
const ROW = {
  id: 'row-1',
  listingId: 'listing-1',
  sellerUid: 'red',
  sellerName: 'redshakkio',
  sellerCountry: 'IT',
  pricePkn: 200,
  qty: 1,
  cardId: 7,
  name: 'One card',
};

const TOTAL = { grandTotalCents: 1250, chargeCents: 1250, preview: false };

/** Promises and Solid's queue, in small turns. */
async function drain() {
  for (let turn = 0; turn < 40; turn += 1) await Promise.resolve();
  flush();
}

/** Silence, in 50 ms steps, so every timer and every answer lands in turn. */
async function quiet(ms) {
  let left = ms;
  while (left > 0) {
    const step = Math.min(50, left);
    mock.timers.tick(step);
    left -= step;
    await drain();
  }
}

/**
 * The page's wiring. The quote comes first because its sellers' countries feed
 * the parcels and the parcels feed the request the quote is asked with; while
 * the page is set up the addresses are not loaded, so the first request waits
 * for them. `ask` is the only stand-in: it counts, keeps what it got and
 * answers after 100 ms.
 */
function wired() {
  const asks = [];
  let answer = () => ({ ...TOTAL, sellerOrigins: {} });
  let failing = false;
  const ask = (request) => new Promise((resolve, reject) => {
    asks.push(request);
    setTimeout(() => {
      if (failing) reject(new Error(''));
      else resolve(answer());
    }, 100);
  });

  return createRoot(() => {
    const [rows, setRows] = createSignal([ROW]);
    const [addressId, setAddressId] = createSignal('addr-1');
    const [useBalance, setUseBalance] = createSignal(false);
    const [paused, setPaused] = createSignal(false);
    const [loaded, setLoaded] = createSignal(false);
    const buyerCountry = () => 'DK';

    const { quote, setQuote, quoteError, sellerOrigins, askAgain, refreshIfOld } = createCheckoutQuote({
      paused,
      body: () => {
        if (!loaded() || !rows().length || !buyerCountry()) return null;
        paused();
        return checkoutRequestBody({
          items: rows(),
          addressId: addressId(),
          toCountry: buyerCountry(),
          services: shippingServices(),
          insurance: false,
          useBalance: useBalance(),
        });
      },
      ask,
    });

    const sellerParcels = createMemo(() => checkoutSellerParcels(rows(), sellerOrigins()));
    const parcelShipping = createMemo(() => checkoutParcelShipping({
      nft: false,
      sellerParcels: sellerParcels(),
      buyerCountry: buyerCountry(),
      allowUntracked: true,
      picks: {},
      service: '',
    }));
    const shippingServices = () => parcelShipping().services;

    return {
      asks,
      setAddressId,
      setUseBalance,
      setPaused,
      setRows,
      setLoaded,
      quote,
      setQuote,
      quoteError,
      sellerOrigins,
      askAgain,
      refreshIfOld,
      answer: (next) => { answer = next; },
      fail: (next) => { failing = next; },
    };
  });
}

/**
 * The wiring the page had: the effect hands the request object to its effect
 * function and the parcels read the quote, so every answer leaves the request
 * as a new object and starts another round.
 */
function wiredBefore() {
  const asks = [];
  const ask = (request) => new Promise((resolve) => {
    asks.push(request);
    setTimeout(() => resolve({ ...TOTAL, sellerOrigins: {} }), 100);
  });

  return createRoot(() => {
    const [quote, setQuote] = createSignal(null);
    const [quoteError, setQuoteError] = createSignal('');
    const [addressId, setAddressId] = createSignal('addr-1');
    const [useBalance, setUseBalance] = createSignal(false);
    const [paused, setPaused] = createSignal(false);
    const [loaded, setLoaded] = createSignal(false);
    const sellerParcels = createMemo(() => checkoutSellerParcels([ROW], quote()?.sellerOrigins || {}));
    const parcelShipping = createMemo(() => checkoutParcelShipping({
      nft: false,
      sellerParcels: sellerParcels(),
      buyerCountry: 'DK',
      allowUntracked: true,
      picks: {},
      service: '',
    }));
    const shippingServices = () => parcelShipping().services;

    createEffect(
      () => {
        if (!loaded()) return null;
        paused();
        return checkoutRequestBody({
          items: [ROW],
          addressId: addressId(),
          toCountry: 'DK',
          services: shippingServices(),
          insurance: false,
          useBalance: useBalance(),
        });
      },
      (body) => {
        if (!body) {
          setQuote(null);
          setQuoteError('');
          return undefined;
        }
        let cancelled = false;
        const timer = setTimeout(async () => {
          try {
            const data = await ask(body);
            if (cancelled) return;
            setQuote(() => data);
            setQuoteError('');
          } catch (err) {
            if (cancelled) return;
            setQuote(null);
            setQuoteError(err.message || '');
          }
        }, 200);
        return () => {
          cancelled = true;
          clearTimeout(timer);
        };
      },
    );

    return { asks, setLoaded, quote };
  });
}

/**
 * What Checkout.jsx's placeStripe does with a refused payment, as far as the rails
 * go: on every 4xx but a 401, drop the quote only for pkn_paused and ask once.
 */
function refuse(p, err) {
  if (!refusalAsksAgain(err)) return;
  const paused = err?.body?.code === 'pkn_paused';
  p.setQuote(quoteAfterCardPause({ paused, quote: p.quote() }));
  p.askAgain();
}

const report = {};

// 1. The page is open, the addresses answer and the first quote lands.
{
  const p = wired();
  p.setLoaded(true);
  await drain();
  await quiet(6000);
  report.open = p.asks.length;
  report.openAnswered = Boolean(p.quote());
}

// 2. The address changed: one more request.
{
  const p = wired();
  p.setLoaded(true);
  await drain();
  await quiet(6000);
  const before = p.asks.length;
  p.setAddressId('addr-2');
  await drain();
  await quiet(6000);
  report.address = p.asks.length - before;
}

// 3. The balance box was ticked: one more request.
{
  const p = wired();
  p.setLoaded(true);
  await drain();
  await quiet(6000);
  const before = p.asks.length;
  p.setUseBalance(true);
  await drain();
  await quiet(6000);
  report.balance = p.asks.length - before;
}

// 4. The pause is new and the refused card payment drops the quote at the same
//    moment: one request, not two.
{
  const p = wired();
  p.setLoaded(true);
  await drain();
  await quiet(6000);
  const before = p.asks.length;
  p.setPaused(true);
  p.setQuote(null);
  p.askAgain();
  await drain();
  await quiet(6000);
  report.pauseNew = p.asks.length - before;
}

// 5. The pause was already known and the refused card payment drops the quote:
//    one more request.
{
  const p = wired();
  p.setLoaded(true);
  await drain();
  await quiet(6000);
  p.setPaused(true);
  await drain();
  await quiet(6000);
  const before = p.asks.length;
  p.setQuote(null);
  p.askAgain();
  await drain();
  await quiet(6000);
  report.pauseKnown = p.asks.length - before;
}

// 6. The answer is an error: one more request for the change that led to it,
//    then none, the quote is null and the error text is on the page. 7. The
//    buyer presses "Try again": one more request and the quote is back.
{
  const p = wired();
  p.setLoaded(true);
  await drain();
  await quiet(6000);
  const before = p.asks.length;
  p.fail(true);
  p.setAddressId('addr-3');
  await drain();
  await quiet(6000);
  report.errorChanged = p.asks.length - before;
  report.errorQuote = p.quote();
  report.errorText = p.quoteError();
  const after = p.asks.length;
  await quiet(6000);
  report.errorQuiet = p.asks.length - after;

  p.answer(() => ({ ...TOTAL, sellerOrigins: {} }));
  p.fail(false);
  const retried = p.asks.length;
  p.askAgain();
  await drain();
  await quiet(6000);
  report.retryChanged = p.asks.length - retried;
  report.retryQuote = Boolean(p.quote());
  report.retryError = p.quoteError();
}

// 8. The first answer names another country for the seller than the cart does,
//    so the request really changes once: two requests in all, then none. An
//    error after that takes no turns either, and leaves the countries alone.
{
  const p = wired();
  p.answer(() => ({ ...TOTAL, sellerOrigins: { red: 'JP' } }));
  p.setLoaded(true);
  await drain();
  await quiet(6000);
  report.originsTotal = p.asks.length;
  const before = p.asks.length;
  await quiet(6000);
  report.originsQuiet = p.asks.length - before;

  p.fail(true);
  p.setUseBalance(true);
  await drain();
  await quiet(6000);
  report.originsErrorChanged = p.asks.length - before;
  const after = p.asks.length;
  await quiet(6000);
  report.originsErrorQuiet = p.asks.length - after;
  report.originsKept = p.sellerOrigins();
}

// 9. The request is gone: the quote and the error are cleared and nothing is
//    asked.
{
  const p = wired();
  p.setLoaded(true);
  await drain();
  await quiet(6000);
  p.fail(true);
  p.setAddressId('addr-4');
  await drain();
  await quiet(6000);
  const errorShown = p.quoteError();
  const before = p.asks.length;
  p.fail(false);
  p.setRows([]);
  await drain();
  await quiet(6000);
  report.dropped = p.asks.length - before;
  report.droppedQuote = p.quote();
  report.droppedErrorWas = errorShown;
  report.droppedError = p.quoteError();
}

// 10. The pause changes on its own: no dropped quote and no "Try again", and
//     still one more request each way.
{
  const p = wired();
  p.setLoaded(true);
  await drain();
  await quiet(6000);
  const before = p.asks.length;
  p.setPaused(true);
  await drain();
  await quiet(6000);
  report.pauseAlone = p.asks.length - before;
  const after = p.asks.length;
  p.setPaused(false);
  await drain();
  await quiet(6000);
  report.pauseEnded = p.asks.length - after;
}

// 11. Back in the foreground after four minutes: the quote is young, so nothing
//     is asked.
{
  const p = wired();
  p.setLoaded(true);
  await drain();
  await quiet(6000);
  const before = p.asks.length;
  mock.timers.tick(4 * 60 * 1000);
  p.refreshIfOld();
  await drain();
  await quiet(6000);
  report.freshRecent = p.asks.length - before;
}

// 12. Back after six minutes: one more request, and the quote is on the page.
{
  const p = wired();
  p.setLoaded(true);
  await drain();
  await quiet(6000);
  const before = p.asks.length;
  mock.timers.tick(6 * 60 * 1000);
  p.refreshIfOld();
  await drain();
  await quiet(6000);
  report.freshOld = p.asks.length - before;
  report.freshQuote = Boolean(p.quote());
}

// 13. Back twice in a row while that request is on its way: still one.
{
  const p = wired();
  p.setLoaded(true);
  await drain();
  await quiet(6000);
  const before = p.asks.length;
  mock.timers.tick(6 * 60 * 1000);
  p.refreshIfOld();
  p.refreshIfOld();
  await drain();
  await quiet(6000);
  report.freshTwice = p.asks.length - before;
}

// 14. Six minutes pass in the foreground and the tab never comes back: nothing
//     is asked.
{
  const p = wired();
  p.setLoaded(true);
  await drain();
  await quiet(6000);
  const before = p.asks.length;
  mock.timers.tick(6 * 60 * 1000);
  await quiet(6000);
  report.freshIdle = p.asks.length - before;
}

// 15. Back after six minutes with an error on the page: there is no quote to
//     refresh, so nothing is asked.
{
  const p = wired();
  p.setLoaded(true);
  await drain();
  await quiet(6000);
  p.fail(true);
  p.setAddressId('addr-4');
  await drain();
  await quiet(6000);
  const before = p.asks.length;
  mock.timers.tick(6 * 60 * 1000);
  p.refreshIfOld();
  await drain();
  await quiet(6000);
  report.freshError = p.asks.length - before;
}

// 16. The server refuses the card payment with a 409: the quote on the page stays
//     while the new one is on its way, one request goes out, then quiet.
{
  const p = wired();
  p.setLoaded(true);
  await drain();
  await quiet(6000);
  const before = p.asks.length;
  refuse(p, { status: 409, message: 'Listing price changed. Refresh your cart.' });
  await drain();
  report.refuseKept = Boolean(p.quote());
  await quiet(6000);
  report.refuseChanged = p.asks.length - before;
  const after = p.asks.length;
  await quiet(6000);
  report.refuseQuiet = p.asks.length - after;
}

// 17. The refusal is the purchases pause: the discounted quote goes with it and
//     one more request goes out.
{
  const p = wired();
  p.setLoaded(true);
  await drain();
  await quiet(6000);
  const before = p.asks.length;
  refuse(p, { status: 409, body: { code: 'pkn_paused' }, message: 'Purchases are paused.' });
  await drain();
  report.pausedDropped = p.quote();
  await quiet(6000);
  report.pausedAsks = p.asks.length - before;
}

// 18. A network error, a 401 and a 503 are not the server refusing this order:
//     no request goes out for any of them.
{
  const p = wired();
  p.setLoaded(true);
  await drain();
  await quiet(6000);
  const before = p.asks.length;
  refuse(p, new TypeError('Failed to fetch'));
  refuse(p, { status: 401, message: 'Your card was declined.' });
  refuse(p, { status: 503, message: 'Gateway timeout.' });
  await drain();
  await quiet(6000);
  report.refuseNothing = p.asks.length - before;
  report.refuseNothingQuote = Boolean(p.quote());
}

// 19. The decision itself, over the statuses the rails can carry.
report.refusalDecision = {
  '400': refusalAsksAgain({ status: 400 }),
  '401': refusalAsksAgain({ status: 401 }),
  '409': refusalAsksAgain({ status: 409, body: { code: 'pkn_paused' } }),
  '422': refusalAsksAgain({ status: 422 }),
  '499': refusalAsksAgain({ status: 499 }),
  '500': refusalAsksAgain({ status: 500 }),
  '503': refusalAsksAgain({ status: 503 }),
  network: refusalAsksAgain(new TypeError('Failed to fetch')),
  nothing: refusalAsksAgain(undefined),
};

// The counter check: the wiring the page had, over the same six quiet seconds.
{
  const p = wiredBefore();
  p.setLoaded(true);
  await drain();
  await quiet(6000);
  report.beforeRequests = p.asks.length;
}

process.stdout.write(`${JSON.stringify(report)}\n`);
