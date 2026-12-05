import { createEffect, createMemo, createSignal, Show } from 'solid-js';
import {
  COOKIE_BANNER_COPY,
  COOKIE_CONSENT_ESSENTIAL,
  acceptCookieConsent,
  cookieBannerVisible,
  cookieChoiceLabel,
  hasFullCookieConsent,
  isEmbeddedMarketplace,
  shouldShowCookieBanner,
} from '@market/cookie-consent.js';
import { dropInterestProfile } from '@market/interest-profile.js';
import { dropJourneyIds } from '@market/ux-journey.js';
import AppLink from './AppLink.jsx';

/**
 * Cookie notice. Once answered it closes, and only the footer's "Cookie
 * settings" opens it again — `settingsOpen` is module level because the footer
 * and the banner are separate components.
 *
 * While open it publishes its height as --cookie-banner-h so the bottom-right
 * chat button and panel sit above it instead of covering Accept; the observer
 * and resize listener exist only while it is open.
 */
const [settingsOpen, setSettingsOpen] = createSignal(false);

/** Open the banner again so a choice that was already made can be changed. */
export function openCookieSettings() {
  setSettingsOpen(true);
}

export default function CookieBanner() {
  const [answered, setAnswered] = createSignal(!shouldShowCookieBanner());
  const [node, setNode] = createSignal(null);
  const open = createMemo(() => cookieBannerVisible({
    hasAnswer: answered(),
    requested: settingsOpen(),
    embedded: isEmbeddedMarketplace(),
  }));

  createEffect(
    () => (open() ? node() : null),
    (el) => {
      if (!el) return undefined;
      const root = document.documentElement;
      const sync = () => {
        root.style.setProperty('--cookie-banner-h', `${Math.ceil(el.getBoundingClientRect().height)}px`);
      };
      sync();
      // The copy wraps to more lines on a phone; follow the real height.
      const observer = typeof ResizeObserver === 'function' ? new ResizeObserver(sync) : null;
      observer?.observe(el);
      window.addEventListener('resize', sync);
      return () => {
        observer?.disconnect();
        window.removeEventListener('resize', sync);
        root.style.removeProperty('--cookie-banner-h');
      };
    },
  );

  const closeAfterAnswer = () => {
    setAnswered(true);
    setSettingsOpen(false);
  };

  return (
    <Show when={open()}>
      <div ref={setNode} class="cookie-banner" role="dialog" aria-label="Cookies">
        <p>
          {COOKIE_BANNER_COPY}
          {' '}
          <AppLink to="/privacy">Privacy</AppLink>
        </p>
        <Show when={cookieChoiceLabel()}>
          <p class="cookie-current">Current choice: {cookieChoiceLabel()}</p>
        </Show>
        <div class="cookie-actions">
          {/* A real choice: essential-only keeps sign-in and cart, and skips Google's store badge. */}
          <button
            type="button"
            class="cookie-essential"
            onClick={() => {
              // The badge went up on the "Accept all" answer, so only a visitor
              // coming off that one has it taken down.
              const withdraws = hasFullCookieConsent();
              acceptCookieConsent(undefined, COOKIE_CONSENT_ESSENTIAL);
              // Essential pays for sign-in and cart, not for a persistent id:
              // the pair an accepted visit minted is deleted here, not hidden.
              dropJourneyIds();
              // Nor for a list of the desks they viewed: the search popup goes
              // back to the plain ranking with nothing to personalize from.
              dropInterestProfile();
              if (withdraws) {
                import('@market/google-reviews.js')
                  .then(({ removeReviewsBadge }) => removeReviewsBadge())
                  .catch(() => {});
              }
              closeAfterAnswer();
            }}
          >
            Essential only
          </button>
          <button
            type="button"
            onClick={() => {
              acceptCookieConsent();
              closeAfterAnswer();
              import('@market/google-reviews.js').then(({ showReviewsBadge }) => showReviewsBadge()).catch(() => {});
            }}
          >
            Accept all
          </button>
        </div>
      </div>
    </Show>
  );
}
