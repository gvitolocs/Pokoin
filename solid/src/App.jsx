import { createEffect, createSignal, Errored, getOwner, Loading, onCleanup, onSettled, runWithOwner, Show, untrack } from 'solid-js';
import { useLocation } from '@solidjs/router';
import { useGameNavigate } from './lib/game-navigate.js';
import { hasFullCookieConsent } from '@market/cookie-consent.js';
import { framedByChromeExtension } from '@market/extension-auth-bridge.js';
import { gameBasename, gameHref, gameSwitchReloads, setGamePathSource } from '@market/game.js';
import { isGamePrivatePath } from '@market/game-private-path.js';
import { legacyDashboardHref } from '@market/punchouts.js';
import { warmRecentsRail } from '@market/recents-rail.js';
import { isDashboardHost } from '@market/scan-api.js';
import { subscribeOriginDown } from '@market/working-page.js';
import { trackJourney, trackPageView } from '@market/ux-journey.js';
import { getChatDock, openChatList, subscribeChatDock } from '@market/chat-dock-store.js';
import '@market/chat-dock.css';
import Chrome from './components/Chrome.jsx';
import CookieBanner from './components/CookieBanner.jsx';
import WorkingOnIt from './components/WorkingOnIt.jsx';
import { isBarePath } from './lib/bare-pages.js';
import { chatDock } from './lib/chat-dock-loader.js';
import { whenIdle } from './lib/idle.js';
import { afterHero } from '@market/hero-gate.js';
import { warmLikelyRoutes } from './lib/route-warmup.js';
import { setLinkNavigator, setPublicLinkNavigator } from './lib/yield-nav.js';
import { reportClientError } from './lib/client-error.js';
import { refreshAccount, watchAccount } from './stores/account.js';
import { signedIn, warmAuthWhenIdle, watchDeskSession } from './stores/auth.js';
import { ensureSellerSettings } from './stores/buyer.js';
import { startCartSync } from './stores/cart.js';

/** Route placeholder: keeps the desk shell, no CLS. */
// A full viewport: with 55vh the footer showed under a cold route chunk and
// jumped away when the page painted (CLS 0.1–0.2 on every deep link).
function RoutePending() {
  return <div class="page desk" style={{ 'min-height': '100vh' }} role="status" aria-busy="true" />;
}

// The placeholder can repaint on the same failure; a route error is one step.
let routeErrorTracked = null;

function RouteError(props) {
  // A route chunk from an older release that this version no longer has:
  // public/chunk-reload.js reloads once the file or a newer shell is live.
  const updating = Boolean(window.__pokoinChunkReload?.(props.error));
  if (!updating) reportClientError(props.error, signedIn());
  // The step says a route failed to render and names the error class: the
  // message itself is a stack of internals and belongs in the journal, not here.
  if (routeErrorTracked !== props.error) {
    routeErrorTracked = props.error;
    trackJourney('error_shown', {
      type: 'route_error',
      code: String(props.error?.code || props.error?.name || 'route_error'),
    });
  }
  const detail = String(props.error?.message || props.error || '').slice(0, 200);
  if (updating) {
    return (
      <div class="page desk" style={{ padding: '2.5rem 1.25rem', color: 'var(--muted)' }} role="status">
        Loading the latest Pokoin…
      </div>
    );
  }
  return (
    <div class="page desk" style={{ padding: '2.5rem 1.25rem' }} role="alert">
      <p>Something went wrong loading this page.</p>
      <Show when={detail}>
        <p style={{ color: 'var(--muted)', 'font-size': '0.8rem' }}>{detail}</p>
      </Show>
      <button type="button" class="btn" onClick={() => props.reset()}>Try again</button>
    </div>
  );
}

/** Leave this host or game prefix for the same page elsewhere. */
function DashboardMarketHandoff(props) {
  onSettled(() => {
    window.location.replace(props.target);
  });
  return (
    <div class="page desk" style={{ padding: '2.5rem 1.25rem', color: 'var(--muted)' }} role="status">
      Opening Pokoin…
    </div>
  );
}

/**
 * Root layout: the header stays mounted across
 * navigations; only the route content swaps. Loading covers a route chunk /
 * first data read; once a page has rendered, revalidation keeps it visible.
 * Shell extras: the cookie notice, invite-code claims, the origin-down page,
 * and the chat dock — its own chunk, loaded when the page goes idle.
 */
export default function App(props) {
  // Claimed clicks navigate to the full URL path: an unprefixed link the hrefs missed
  // still stays on this game (gameHref) instead of leaving the router base.
  const navigate = useGameNavigate();
  setLinkNavigator((path, options) => navigate(gameHref(path), options));
  setPublicLinkNavigator((path, options) => navigate(path, { ...options, gamePath: true }));
  const location = useLocation();
  // Before Chrome renders: game() follows the router, so a TCG switch does not
  // reload the document. Unset on teardown so a later tree is not stuck on a
  // disposed location.
  setGamePathSource(() => location.pathname);
  onCleanup(() => setGamePathSource(null));
  const framed = framedByChromeExtension();
  const [originDown, setOriginDown] = createSignal(typeof window !== 'undefined' && Boolean(window.__pokoinOriginDown));
  const [messagesUnread, setMessagesUnread] = createSignal(0);

  const owner = getOwner();
  // Firebase Auth after the first paint; buyer currency once a session exists.
  // Idle: the chat dock, invite-code claims, the account cart sync, the
  // Recently seen rail (market/src/recents-rail.js: ready before the
  // marketplace opens) and the Google reviews badge — none of them is on the
  // first paint.
  onSettled(() => {
    // React legacy tripwire (lib/react-legacy.js): the entry names whatever
    // would once have picked the React UI; report it so the console, test
    // crawls and the API journal show where React is still referenced.
    const legacy = window.__POKOIN_REACT_LEGACY__;
    if (legacy) reportClientError(new Error(`[react-legacy] ${legacy} ${location.pathname}`));
    // On a card desk these wait for its hero scan (market/src/hero-gate.js).
    const stopAuthWait = afterHero(warmAuthWhenIdle);
    const stopDeskSession = watchDeskSession(() => refreshAccount());
    const unsubscribe = subscribeOriginDown(() => setOriginDown(true));
    const openDock = () => { if (getChatDock().open) chatDock.warm(); };
    const unsubscribeDock = subscribeChatDock(openDock);
    openDock();
    document.documentElement.classList.toggle('is-extension-desk', framed);
    let cancelIdle = () => {};
    const stopIdleWait = afterHero(() => { cancelIdle = whenIdle(() => {
      if (!location.pathname.startsWith('/mypokoin')) warmLikelyRoutes();
      startCartSync();
      void warmRecentsRail({ account: signedIn() });
      import('./lib/referral-claim.js')
        .then(({ watchReferralClaims }) => runWithOwner(owner, () => watchReferralClaims(location)))
        .catch(() => {});
      // Google's store badge is a third-party widget: only after "Accept all".
      if (hasFullCookieConsent()) {
        import('@market/google-reviews.js').then(({ showReviewsBadge }) => showReviewsBadge()).catch(() => {});
      }
    }); });
    return () => {
      stopAuthWait();
      stopIdleWait();
      stopDeskSession();
      unsubscribe();
      unsubscribeDock();
      cancelIdle();
      document.documentElement.classList.remove('is-extension-desk');
    };
  });
  createEffect(() => signedIn(), (on) => {
    if (on) ensureSellerSettings();
  });
  watchAccount();

  // Test boards and the extension sign-in bridge are bare pages: no header, no origin-down page, and they stay on the legacy
  // dashboard host.
  const bare = () => isBarePath(location.pathname);
  // Account and site pages live on the Pokemon apex: /one-piece/wallet reloads
  // as /wallet. The router keeps the game prefix in pathname.
  const gameBase = () => gameBasename(location.pathname);
  const routerPath = () => location.pathname.slice(gameBase().length) || '/';
  const gamePrivate = () => Boolean(gameBase()) && isGamePrivatePath(routerPath());
  // Back/forward (or anything else) that lands on another game off the
  // marketplace home keeps today's full document load. Crossing into the
  // marketplace home stays in this shell.
  let seenPath = untrack(() => location.pathname);
  trackPageView(seenPath);
  createEffect(() => location.pathname, (pathname) => {
    if (pathname === seenPath) return;
    const prev = seenPath;
    seenPath = pathname;
    trackPageView(pathname);
    if (gameSwitchReloads(prev, pathname)) window.location.reload();
  }, { defer: true });
  const route = () => (
    <Errored fallback={(err, reset) => <RouteError error={err()} reset={reset} />}>
      <Loading fallback={<RoutePending />}>{props.children}</Loading>
    </Errored>
  );

  if (isDashboardHost() && !untrack(bare)) {
    return <DashboardMarketHandoff target={untrack(() => legacyDashboardHref(location.pathname, location.search))} />;
  }

  return (
    <Show when={!gamePrivate()} fallback={<DashboardMarketHandoff target={`${routerPath()}${location.search || ''}`} />}>
    <Show when={!bare()} fallback={route()}>
      <Show when={!(originDown() && !framed)} fallback={<WorkingOnIt />}>
        <Chrome onMessagesUnread={setMessagesUnread}>{route()}</Chrome>
        <CookieBanner />
        <Show when={chatDock.mod()} fallback={<button type="button" class="chat-fab" aria-label={messagesUnread() ? `Open messages, ${messagesUnread()} unread` : 'Open messages'} onClick={() => { openChatList(); chatDock.warm(); }}><svg viewBox="0 0 24 24" width="26" height="26" aria-hidden="true"><path fill="currentColor" d="M12 3C6.48 3 2 6.92 2 11.75c0 2.68 1.35 5.08 3.48 6.74V21l3.2-1.76c1.05.3 2.17.46 3.32.46 5.52 0 10-3.92 10-8.75S17.52 3 12 3z" /></svg><Show when={messagesUnread() > 0}><span class="chat-fab-badge" aria-hidden="true">{messagesUnread() > 9 ? '9+' : messagesUnread()}</span></Show></button>}>
          {(mod) => {
            const Dock = untrack(mod).default;
            return <Dock />;
          }}
        </Show>
      </Show>
    </Show>
    </Show>
  );
}
