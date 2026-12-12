import { createEffect, createMemo, createSignal, For, onSettled, Show, untrack } from 'solid-js';
import { Portal } from '@solidjs/web';
import { createListing } from '@market/api.js';
import {
  BUYER_MESSAGE_MAX,
  buyerMessageError,
  buyerMessageLength,
  errorMessage,
  offerPriceLabel,
  offerPricePkn,
  sellIntoBuyOrder,
  sellToHouse,
  storedOfferUnit,
} from '@market/buy-orders.js';
import { conditionChipSrc } from '@market/listing-meta.js';
import { LISTING_MAX_COPIES, listingAskProblem, listingCreateBody } from '@market/listing-row-edit.js';
import { createSubmissionKey, listingAlreadySent, listingEditHref } from '@market/listing-submission.js';
import { flagSrc } from '@market/locale.js';
import { formatPkn } from '@market/pkn.js';
import { authFrom } from '@market/punchouts.js';
import { sellerNameOf } from '@market/auth-session.js';
import { useGameNavigate } from '../../lib/game-navigate.js';
import { authUser, getBearer, signedIn } from '../../stores/auth.js';
import { buyerCurrency, sellerSettings } from '../../stores/buyer.js';
import { profile } from '../../stores/session.js';
import AppLink from '../AppLink.jsx';

const FOCUSABLE = 'button:not([disabled]), input:not([disabled]), select:not([disabled]), textarea:not([disabled]), a[href], [tabindex]:not([tabindex="-1"])';
const SHEET_QUERY = '(max-width: 720px)';
let titleSeq = 0;

/**
 * Quick Sell: the whole sell path, in its own dialog, opened from every Sell
 * action — a Buy offers row, Pokoin's starting offer, the "Have this card?"
 * strip and the BuySell board. It sells into one exact target (`sellTarget(row)`
 * in lib/buy-book.js), so nothing here waits for a chip to move, and the Define
 * offer popup stays on the buyer's side of the trade.
 * A listing is not a sale: the buyer is told, and pays only if they buy it.
 * props.target is { house, orderId, remaining, pricePkn, condition, language,
 * reverse, firstEdition }; props.card is { name, imageUrl, set, number };
 * props.buyerName only when the caller knows one (the book names nobody).
 * props.onDone runs after a sale, and after a 409 that says the offer moved, so
 * the caller's book or board is fresh again.
 *
 * Facets the seller can change: with props.choices ({ conditions: [{ value,
 * label }], languages: [code], reverse, firstEdition }) and props.resolve(facets)
 * the facet line becomes chips. Each pick asks the caller for the target of that
 * exact printing (its best buyer offer, or Pokoin's starting one), so the price,
 * the buyer and the copies limit follow. Without them (a BuySell row is one
 * buyer's order) the facets are the order's own and only shown.
 *
 * The "Your price" field prefills with the offer and takes the dialog's unit. At
 * the offer it is the same sale as before; above it the press is a normal listing
 * at that price (`listingCreateBody`), the offer stands unfilled and nobody is
 * told, so the note and the wanted-copies cap leave the dialog. Below the offer,
 * or not a price, the press is disabled with the reason.
 */
export default function QuickSellDialog(props) {
  const navigate = useGameNavigate();
  const [qty, setQty] = createSignal(1);
  const [note, setNote] = createSignal('');
  const [busy, setBusy] = createSignal(false);
  const [error, setErrorLine] = createSignal('');
  // The listing an earlier press of this dialog already made, while its line shows.
  const [sentListingId, setSentListingId] = createSignal('');
  /** The error line carries text, never a node: a link is JSX, and JSX made after an
   * await has no component owner to render it in. Showing a line spends the link. */
  function setError(text) {
    setSentListingId('');
    setErrorLine(text);
  }
  const [done, setDone] = createSignal(false);
  const [titleId] = createSignal(`quick-sell-title-${(titleSeq += 1)}`);

  let box;

  const [picked, setPicked] = createSignal({
    condition: props.target?.condition || 'NM',
    language: String(props.target?.language || 'EN').toUpperCase(),
    reverse: Boolean(props.target?.reverse),
    firstEdition: Boolean(props.target?.firstEdition),
  });
  const editable = () => Boolean(props.choices && props.resolve);
  const resolved = createMemo(() => (editable() ? props.resolve(picked()) : null));
  const target = () => resolved() || props.target || {};
  function pick(key, value) {
    if (busy()) return;
    // Keep the copies the seller sees: a cap from the previous offer sticks.
    setQty(copies());
    setPicked({ ...picked(), [key]: value });
    setError('');
  }
  const house = () => Boolean(target().house);
  const offerRemaining = () => Math.max(1, Number(target().remaining) || 1);
  // A normal listing is not capped by what one buyer wants: above the offer the
  // ceiling is the one the sell form uses.
  const remaining = () => (ownPrice() ? LISTING_MAX_COPIES : offerRemaining());
  // A smaller offer after a facet change caps the copies already chosen.
  const copies = () => Math.min(qty(), remaining());
  const pricePkn = () => Number(target().pricePkn) || 0;
  // The price is shown in the unit the visitor already picked for offers, so the
  // dialog and the Define offer popup never say two different amounts.
  const unit = () => storedOfferUnit(buyerCurrency(props.pinned));
  const price = () => offerPriceLabel(pricePkn(), unit());
  // The seller's own ask, prefilled with the offer in the unit the dialog shows, so
  // leaving it alone is the same sale it always was. The prefill takes the offer
  // line's own digits — 21 PKN is 0.83 DKK there, not the 0.79 a plain conversion
  // says — and the offer is compared through that same round trip: the field never
  // disagrees with the line above it, and an untouched prefill is never a raise.
  const fieldNumber = (pkn) => offerPriceLabel(pkn, unit()).replace(/[^0-9.]/g, '');
  const [ask, setAsk] = createSignal(fieldNumber(pricePkn()));
  const askPkn = () => offerPricePkn(ask(), unit());
  const offerAskPkn = () => offerPricePkn(fieldNumber(pricePkn()), unit()) ?? pricePkn();
  const ownPrice = () => askPkn() != null && askPkn() > offerAskPkn();
  const askLabel = () => offerPriceLabel(askPkn() ?? pricePkn(), unit());
  // Below the offer, or not a price at all, nothing can be listed. The validity
  // sentence is the sell form's own, so both surfaces say the same thing.
  const askProblem = () => {
    const invalid = listingAskProblem(askPkn(), copies());
    if (invalid) return invalid;
    return askPkn() < offerAskPkn() ? `The offer is ${price()}. List at that price or higher.` : '';
  };
  // A facet chip re-resolves the offer. The typed price stays while it still
  // reaches the new one, else the field goes back to the new offer. The offer is
  // the only dependency: what the field holds is read untracked, so a keystroke
  // never runs this and a reset never runs it again.
  createEffect(pricePkn, () => {
    untrack(() => {
      const typed = askPkn();
      if (typed == null || typed < offerAskPkn()) setAsk(fieldNumber(pricePkn()));
    });
  }, { defer: true });
  const pknLine = () => (unit() === 'PKN' ? '' : formatPkn(pricePkn()));
  const facets = () => [
    target().condition,
    target().language,
    target().reverse ? 'Reverse' : '',
    target().firstEdition ? '1st Ed.' : '',
  ].filter(Boolean).join(' · ');
  const who = () => (house() ? '' : String(props.buyerName || '').trim() || 'A buyer');
  const count = () => buyerMessageLength(note());
  const noteBad = () => buyerMessageError(note());
  // The note reaches a buyer or Pokoin only when this dialog sells into an offer;
  // a listing at the seller's own price goes to nobody, so nothing is written.
  const sendsNote = () => !ownPrice();
  const sellerName = () => sellerNameOf(authUser(), profile());
  const shipFrom = () => String(sellerSettings()?.shipFromCountry || '').toUpperCase();
  const blocked = () => busy() || Boolean(askProblem()) || (sendsNote() && Boolean(noteBad()));

  function close() {
    if (busy()) return;
    props.onClose?.();
  }

  function toSignIn() {
    navigate(authFrom(props.fromPath || '/marketplace'));
  }

  function step(delta) {
    setQty(Math.min(remaining(), Math.max(1, copies() + delta)));
  }

  /** Above the offer this is a normal listing: same path and body as the sell form's.
   * One holder per opened dialog: every send of this listing carries its key, so a
   * press whose answer never arrived is the same listing, not a second one. */
  let submission = createSubmissionKey();
  createEffect(() => props.cardId, () => {
    submission = createSubmissionKey();
    setSentListingId('');
  });

  function listOwnPrice(token) {
    return createListing(listingCreateBody({
      cardId: props.cardId,
      sellerName: sellerName(),
      sellerCountry: shipFrom(),
      amount: askPkn(),
      quantity: copies(),
      condition: target().condition,
      language: target().language,
      foil: target().reverse ? 'reverse' : 'standard',
      flags: { firstEd: Boolean(target().firstEdition), shipping: true },
      cardName: props.card?.name || '',
      cardImageUrl: props.card?.imageUrl || '',
      setName: props.card?.set || '',
      collectorNumber: props.card?.number || '',
    }), token, submission);
  }

  async function submit() {
    if (blocked()) return;
    if (props.preview) {
      setDone(true);
      props.onDone?.();
      return;
    }
    if (!signedIn()) {
      toSignIn();
      return;
    }
    setBusy(true);
    setError('');
    try {
      const token = await getBearer();
      if (!token) {
        toSignIn();
        return;
      }
      const text = note();
      const result = ownPrice()
        ? await listOwnPrice(token)
        : house()
          ? await sellToHouse({
            cardId: props.cardId,
            condition: target().condition,
            language: target().language,
            reverse: target().reverse,
            firstEdition: target().firstEdition,
            quantity: copies(),
            card: props.card,
            buyerMessage: text,
          }, token)
          : await sellIntoBuyOrder(target().orderId, copies(), token, text);
      setDone(true);
      props.onDone?.(result);
    } catch (err) {
      if (err.status === 401) {
        toSignIn();
        return;
      }
      // The key was already spent on a listing: an earlier press of this one went
      // through and its answer never arrived. Nothing is changed for the seller;
      // the line names the listing its price belongs on and the link below it
      // opens it. Pressing again is a new key, so a second copy can be listed.
      const listed = ownPrice() ? listingAlreadySent(err) : null;
      if (listed) {
        setError(listed.line);
        setSentListingId(listed.listingId);
        return;
      }
      setError(errorMessage(err));
      // A 409 means the copies or the price moved under this dialog: the form
      // stays open with the sentence, and the caller reloads so the limit is fresh.
      if (err.status === 409) props.onDone?.();
    } finally {
      setBusy(false);
    }
  }

  onSettled(() => {
    const trigger = document.activeElement;
    const overflow = document.body.style.overflow;
    document.body.style.overflow = 'hidden';
    const frame = requestAnimationFrame(() => box?.focus());
    const onKey = (event) => {
      if (event.key === 'Escape') {
        if (busy()) return;
        event.preventDefault();
        close();
        return;
      }
      if (event.key !== 'Tab' || !box) return;
      const items = [...box.querySelectorAll(FOCUSABLE)];
      if (!items.length) return;
      const first = items[0];
      const last = items[items.length - 1];
      const here = items.indexOf(document.activeElement);
      // -1 is the container itself, which is where focus lands on open.
      if (event.shiftKey && here <= 0) {
        event.preventDefault();
        last.focus();
      } else if (!event.shiftKey && here === items.length - 1) {
        event.preventDefault();
        first.focus();
      }
    };
    const onPointer = (event) => {
      if (busy() || box?.contains(event.target)) return;
      close();
    };
    document.addEventListener('keydown', onKey);
    document.addEventListener('pointerdown', onPointer, true);
    return () => {
      cancelAnimationFrame(frame);
      document.removeEventListener('keydown', onKey);
      document.removeEventListener('pointerdown', onPointer, true);
      document.body.style.overflow = overflow;
      // Back to the Sell button that opened this, except on a phone, where the
      // sheet covered it and the visitor has already moved on.
      if (!window.matchMedia?.(SHEET_QUERY).matches) trigger?.focus?.();
    };
  });

  return (
    <Portal mount={document.body}>
      <div class="qs-scrim" aria-hidden="true" />
      <div
        ref={box}
        class="qs-pop"
        role="dialog"
        aria-modal="true"
        aria-labelledby={titleId()}
        tabindex="-1"
      >
        <div class="qs-head">
          <h3 id={titleId()} class="qs-title">Sell this card</h3>
          <button type="button" class="qs-close" aria-label="Close" disabled={busy()} onClick={close}>×</button>
        </div>
        <div class="qs-card">
          <Show when={props.card?.imageUrl}>
            <img class="qs-art" src={props.card.imageUrl} alt="" width="48" height="67" draggable="false" />
          </Show>
          <span class="qs-card-lines">
            <strong class="qs-card-name">{props.card?.name || 'Card'}</strong>
            <Show when={props.card?.set || props.card?.number}>
              <span class="qs-card-set">{[props.card.set, props.card.number ? `#${props.card.number}` : ''].filter(Boolean).join(' · ')}</span>
            </Show>
            <Show when={!editable() || done()}>
              <span class="qs-card-facets">{facets()}</span>
            </Show>
          </span>
        </div>
        <Show when={!done()}>
          <Show when={editable()}>
            <div class="qs-facets">
              <div class="qs-facet-row" role="radiogroup" aria-label="Condition">
                <For each={props.choices.conditions}>
                  {(row) => (
                    <button
                      type="button"
                      role="radio"
                      class={['deal-chip', 'qs-chip', { 'is-on': picked().condition === row.value }]}
                      aria-checked={picked().condition === row.value ? 'true' : 'false'}
                      aria-label={row.label}
                      title={row.label}
                      disabled={busy()}
                      onClick={() => pick('condition', row.value)}
                    >
                      <img class="shop-cond" src={conditionChipSrc(row.value)} alt="" width="40" height="28" draggable="false" />
                    </button>
                  )}
                </For>
              </div>
              <Show when={props.choices.languages?.length}>
                <div class="qs-facet-row" role="radiogroup" aria-label="Language">
                  <For each={props.choices.languages}>
                    {(code) => (
                      <button
                        type="button"
                        role="radio"
                        class={['deal-chip', 'qs-chip', { 'is-on': picked().language === code }]}
                        aria-checked={picked().language === code ? 'true' : 'false'}
                        aria-label={code}
                        disabled={busy()}
                        onClick={() => pick('language', code)}
                      >
                        <img class="deal-flag" src={flagSrc(code)} alt="" width="18" height="18" />
                        <span>{code}</span>
                      </button>
                    )}
                  </For>
                </div>
              </Show>
              <Show when={props.choices.reverse || props.choices.firstEdition}>
                <div class="qs-facet-row" role="group" aria-label="Finish">
                  <Show when={props.choices.reverse}>
                    <button
                      type="button"
                      class={['deal-chip', 'qs-chip', { 'is-on': picked().reverse }]}
                      aria-pressed={picked().reverse ? 'true' : 'false'}
                      disabled={busy()}
                      onClick={() => pick('reverse', !picked().reverse)}
                    >
                      {props.choices.reverseLabel || 'Reverse'}
                    </button>
                  </Show>
                  <Show when={props.choices.firstEdition}>
                    <button
                      type="button"
                      class={['deal-chip', 'qs-chip', { 'is-on': picked().firstEdition }]}
                      aria-pressed={picked().firstEdition ? 'true' : 'false'}
                      disabled={busy()}
                      onClick={() => pick('firstEdition', !picked().firstEdition)}
                    >
                      1st Ed.
                    </button>
                  </Show>
                </div>
              </Show>
            </div>
          </Show>
          <div class="qs-offer">
            <span class="qs-offer-what">
              <span class="qs-label">{house() ? "Pokoin's offer" : 'Buyer offer'}</span>
              <Show when={who()}>
                <span class="qs-offer-who">{who()}</span>
              </Show>
            </span>
            <span class="qs-offer-price">
              <strong>{price()}</strong>
              <Show when={pknLine()}>
                <span class="qs-offer-pkn">{pknLine()}</span>
              </Show>
            </span>
          </div>
          <label class="sell-field qs-field">
            <span class="qs-label">Your price</span>
            <input
              inputmode="decimal"
              value={ask()}
              disabled={busy()}
              onInput={(event) => setAsk(event.currentTarget.value)}
            />
          </label>
          <div class="qs-copies">
            <span class="qs-label" id={`${titleId()}-copies`}>Copies</span>
            <span class="qs-stepper" role="group" aria-labelledby={`${titleId()}-copies`}>
              <button type="button" class="qs-step" disabled={busy() || copies() <= 1} onClick={() => step(-1)} aria-label="One copy fewer">−</button>
              <span class="qs-qty">{copies()}</span>
              <button type="button" class="qs-step" disabled={busy() || copies() >= remaining()} onClick={() => step(1)} aria-label="One copy more">+</button>
            </span>
            <span class="qs-hint">{ownPrice() ? `up to ${LISTING_MAX_COPIES} copies` : remaining() === 1 ? 'only 1 wanted' : `up to ${remaining()} wanted`}</span>
          </div>
          <Show when={sendsNote()}>
            <label class="sell-field qs-field">
              <span class="qs-label-line">
                <span class="qs-label">{house() ? 'Note to Pokoin (optional)' : 'Message to buyer (optional)'}</span>
                <span class={['qs-count', { 'is-over': count() > BUYER_MESSAGE_MAX }]} aria-live="polite">{count()}/{BUYER_MESSAGE_MAX}</span>
              </span>
              <textarea
                rows="3"
                placeholder="Sleeved since opening, ready to ship…"
                value={note()}
                onInput={(event) => setNote(event.currentTarget.value)}
              />
            </label>
            <p class="qs-help">{house() ? 'Sent to Pokoin with the notification.' : 'Sent to the buyer with the notification.'} This is not a chat.</p>
          </Show>
          <p class="qs-fine">
            {ownPrice()
              ? 'This creates a listing at your price. Buyers see it under Cheapest listings; nobody is charged until they buy it.'
              : house()
                ? "This creates a listing at Pokoin's starting price. Pokoin is not charged automatically; you are paid only if it buys it."
                : "This creates a listing at the buyer's offered price. They are not charged automatically; you are paid only if they buy it."}
          </p>
          <Show when={askProblem() || error()}><p class="sell-msg error">{askProblem() || error()}</p></Show>
          <Show when={sentListingId() && !askProblem()}>
            <p class="qs-help">
              <AppLink to={listingEditHref(sentListingId())}>Open the listing</AppLink>
            </p>
          </Show>
          <div class="sell-now-actions">
            <button type="button" class="btn" disabled={blocked()} onClick={submit}>{busy() ? 'Listing…' : `List at ${askLabel()}`}</button>
            <button type="button" class="btn ghost" disabled={busy()} onClick={close}>Cancel</button>
          </div>
        </Show>
        <Show when={done()}>
          <p class="sell-msg ok">
            {ownPrice()
              ? `Listed at ${askLabel()}.`
              : house() ? `Listed at ${price()}. Pokoin will be notified.` : `Listed at ${price()}. The buyer will be notified.`}
          </p>
          <div class="sell-now-actions">
            <AppLink class="btn" to="/mypokoin">See your listings</AppLink>
            <button type="button" class="btn ghost" onClick={close}>Done</button>
          </div>
        </Show>
      </div>
    </Portal>
  );
}
