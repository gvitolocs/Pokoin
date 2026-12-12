import { createEffect, createMemo, createSignal, untrack } from 'solid-js';

const NO_ROUTE = 'Shipping is not available for this route.';

/**
 * Whether a refused card payment asks for one new quote: every status the server
 * wrote between 400 and 499, except a 401. A gateway answer, a 5xx and a network
 * error (which carries no status) are not the server refusing this order.
 */
export function refusalAsksAgain(err) {
  const status = Number(err?.status);
  return Number.isInteger(status) && status >= 400 && status <= 499 && status !== 401;
}

/**
 * The checkout's server quote. One request per change of the request, of the
 * purchases pause or of the round: the memo's string is the guard, and an
 * unchanged string never runs the effect again, so an answer that leaves the
 * request as it was ends the round instead of starting another.
 */
export function createCheckoutQuote({ body, paused, ask, delayMs = 200, maxAgeMs = 5 * 60 * 1000 }) {
  const [quote, setQuote] = createSignal(null);
  const [quoteError, setQuoteError] = createSignal('');
  const [sellerOrigins, setSellerOrigins] = createSignal({});
  const [round, setRound] = createSignal(0);
  // When the request last went out, read without a subscription.
  let askedAt = 0;

  const request = createMemo(() => {
    const current = body();
    if (!current) return null;
    return `${round()}|${paused() ? 'paused' : 'open'}|${JSON.stringify(current)}`;
  });

  createEffect(request, (key) => {
    if (!key) {
      setQuote(null);
      setQuoteError('');
      return undefined;
    }
    const current = untrack(body);
    let cancelled = false;
    const timer = setTimeout(async () => {
      askedAt = Date.now();
      try {
        const data = await ask(current);
        if (cancelled) return;
        setQuote(() => data);
        setQuoteError('');
        // Only an answer names the sellers' countries. An error or a dropped
        // quote leaves them alone, or the request turns back and the two ask
        // each other for ever.
        setSellerOrigins(() => data?.sellerOrigins || {});
      } catch (err) {
        if (cancelled) return;
        setQuote(null);
        setQuoteError(err.message || NO_ROUTE);
      }
    }, delayMs);
    return () => {
      cancelled = true;
      clearTimeout(timer);
    };
  });

  /** The buyer pressed "Try again": a new round, whatever the request holds. */
  function askAgain() {
    setQuoteError('');
    setRound((current) => current + 1);
  }

  /** The tab came back: a quote on the page older than maxAgeMs is asked for again. */
  function refreshIfOld() {
    if (!untrack(quote)) return;
    if (Date.now() - askedAt <= maxAgeMs) return;
    askAgain();
  }

  return { quote, setQuote, quoteError, sellerOrigins, askAgain, refreshIfOld };
}
