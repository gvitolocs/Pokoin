import { createEffect, createMemo, createSignal, For, onSettled, Show } from 'solid-js';
import { useLocation } from '@solidjs/router';
import { useGameNavigate } from '../lib/game-navigate.js';
import { buyPauseNotice } from '../lib/pkn-buy-notice.js';
import { createPknCheckout, fetchSellerSettings } from '@market/api.js';
import { pknPauseOf } from '@market/pkn-pause.js';
import { PKN_CARD_SALES_PAUSED_MESSAGE } from '@market/pkn-pause.js';
import { formatPknNumber } from '@market/pkn.js';
import { PKN_PACKAGE_RATE, PKN_PACKAGES, buyReturnPath, pknPackageAmount } from '@market/pkn-packages.js';
import { authFrom } from '@market/punchouts.js';
import { trackJourney } from '@market/ux-journey.js';
import { Alert, DeskPanel, Metric, MetricGrid, PageHead } from '../components/Desk.jsx';
import { availablePkn } from '../stores/account.js';
import { getBearer, signedIn } from '../stores/auth.js';

/** /buy: fixed Stripe PKN packages, credited to site balance. */
export default function Buy() {
  const navigate = useGameNavigate();
  const location = useLocation();
  const [selected, setSelected] = createSignal(PKN_PACKAGES[1]);
  const [busy, setBusy] = createSignal(false);
  const [message, setMessage] = createSignal('');
  const [error, setError] = createSignal('');

  const sessionId = () => new URLSearchParams(location.search).get('session_id') || '';
  const preview = createMemo(() => pknPackageAmount(selected()));

  // PKN pause: undefined = not asked yet, null = the question failed (the page
  // looks and behaves as today), object = the API's answer.
  const [pknPause, setPknPause] = createSignal(undefined);

  // Buying PKN by card is its own switch: it stops a new purchase, never a
  // payment that Stripe already took.
  const cardSalesPaused = () => pknPause()?.cardSales === true;

  // One question per page load, once signed in: what do the PKN pause switches
  // say? The sentence above the packages reads it.
  createEffect(
    () => {
      if (pknPause() !== undefined || !signedIn()) return undefined;
      return 'ask';
    },
    (ask) => {
      if (!ask) return undefined;
      let cancelled = false;
      getBearer()
        .then((token) => fetchSellerSettings(token))
        .then((data) => { if (!cancelled) setPknPause(pknPauseOf(data)); })
        .catch(() => { if (!cancelled) setPknPause(null); });
      return () => {
        cancelled = true;
      };
    },
  );

  onSettled(() => {
    document.title = 'Buy PKN · Pokoin';
  });

  // Stripe sent the buyer back: confirm that session against the site balance.
  createEffect(
    () => (signedIn() ? sessionId() : ''),
    (id) => {
      if (!id) return undefined;
      let cancelled = false;
      setMessage('Confirming Stripe payment…');
      getBearer()
        .then((token) => createPknCheckout({ checkoutSessionId: id }, token))
        .then((data) => {
          if (cancelled) return;
          // The site balance moved: this is the top-up order being paid. The
          // session id stays in the URL, so the once-per-tab key is what keeps a
          // reload of /buy?session_id=… from paying it again in the reports.
          trackJourney('checkout_completed', { type: 'topup' }, { reportKey: `topup:${id}` });
          setMessage(`Payment confirmed. ${data.amountPkn || 'PKN'} added to site balance.`);
          setError('');
        })
        .catch((err) => {
          if (!cancelled) {
            trackJourney('error_shown', {
              type: 'checkout_topup',
              code: String(err?.code || err?.body?.code || 'payment_confirmation_failed'),
            });
            setError(err.message || 'Payment confirmation failed.');
          }
        });
      return () => {
        cancelled = true;
      };
    },
  );

  async function pay() {
    if (!signedIn()) {
      navigate(authFrom(buyReturnPath(sessionId())));
      return;
    }
    setBusy(true);
    setError('');
    trackJourney('checkout_started', { type: 'topup' });
    try {
      const token = await getBearer();
      const data = await createPknCheckout({
        pknAmount: preview(),
        fiatCents: selected().fiatCents,
        lookupKey: selected().lookupKey,
      }, token);
      if (!data?.url) {
        throw new Error('Stripe did not return a checkout URL.');
      }
      window.location.href = data.url;
    } catch (err) {
      trackJourney('error_shown', {
        type: 'checkout_topup',
        code: String(err?.code || err?.body?.code || 'checkout_failed'),
      });
      const cardSalePaused = err?.body?.code === 'pkn_card_sales_paused';
      setError(cardSalePaused ? PKN_CARD_SALES_PAUSED_MESSAGE : err.message || 'Checkout failed.');
      setBusy(false);
    }
  }

  return (
    <div class="page desk">
      <PageHead
        kicker="PKN"
        title="Buy PKN"
        lede={`Fixed packages at 1 PKN = ${PKN_PACKAGE_RATE} USDT. Credits site balance after Stripe, not chain PKN.`}
      >
        <a class="btn ghost" href="/wallet">Wallet</a>
      </PageHead>
      <MetricGrid>
        <Metric value={formatPknNumber(availablePkn())} label="Site PKN" />
        <Metric value={formatPknNumber(preview())} label={`${selected().label} package`} />
        <Metric value={`€${(selected().fiatCents / 100).toFixed(2)}`} label="Card charge" />
      </MetricGrid>
      <Show when={sessionId() && !signedIn()}>
        <p class="desk-ok">Stripe returned a session. Sign in to confirm it against site balance.</p>
      </Show>
      <Show when={message()}><p class="desk-ok">{message()}</p></Show>
      <Alert>{error()}</Alert>
      <DeskPanel
        title="Packages"
        actions={(
          <button class="btn" type="button" disabled={busy() || cardSalesPaused()} onClick={pay}>
            {busy() ? 'Opening Stripe…' : (signedIn() ? 'Pay with card' : 'Sign in to buy')}
          </button>
        )}
      >
        <Show when={buyPauseNotice(pknPause())}>
          <p class="ct-token-hint is-warn">{buyPauseNotice(pknPause())}</p>
        </Show>
        <div class="pkg-grid">
          <For each={PKN_PACKAGES}>
            {(item) => (
              <button
                type="button"
                class={['pkg-card', { on: selected().lookupKey === item.lookupKey }]}
                onClick={() => setSelected(() => item)}
              >
                <strong>{item.label}</strong>
                <span>{formatPknNumber(pknPackageAmount(item))} PKN</span>
                <em>€{(item.fiatCents / 100).toFixed(2)}</em>
              </button>
            )}
          </For>
        </div>
      </DeskPanel>
    </div>
  );
}
