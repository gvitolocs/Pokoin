import { lazy } from 'solid-js';
import { createRouter } from '@solidjs/router';
import { fetchCard, preloadDeskArt, warmupCard } from '@market/api.js';
import { realPublicCardId } from '@market/card-stub.js';
import { stripGamePrefix } from '@market/game.js';
import { afterHero } from '@market/hero-gate.js';
import { setJourneyRoutes } from '@market/ux-journey.js';
import { peekHandoffCard } from './lib/card-handoff.js';
import { localPreload, prefetchAfterDesk } from './lib/local-preload.js';
import Home from './pages/Home.jsx';
import UnknownPath from './pages/UnknownPath.jsx';
import RedirectTo from './pages/RedirectTo.jsx';
import { preloadSearch } from './lib/search-preload.js';
import accountRoutes from './routes/account.js';
import commerceRoutes from './routes/commerce.js';
import browseRoutes from './routes/browse.js';
import toolsRoutes from './routes/tools.js';

const Search = lazy(() => import('./pages/Search.jsx'));

/**
 * Every page of the site (the URLs the React app served, grouped in
 * routes/*.js). Any other URL renders UnknownPath: a numeric short link opens
 * its card, the rest goes to the marketplace. Home stays eager — it is the
 * landing; every other page is its own chunk.
 *
 * Preloading (lib/local-prefetch.js): intent (hover 60 ms / focus / touchstart)
 * warms the route chunk and puts the page's data in the local store before the
 * click; the first visible tiles and a desk's related cards prefetch at idle.
 */
const Card = lazy(() => import('./pages/Card.jsx'));
const Versions = lazy(() => import('./pages/Versions.jsx'));

/**
 * Card desk data: an explicit route preload (intent "preload") warms the page,
 * listings and hero scan; a navigation starts the
 * card-page request while the desk chunk loads, and the desk adopts it
 * (fetchCard dedupes in-flight requests). Once it lands, the desk's related
 * cards and its set prefetch at idle.
 */
function preloadCard({ params, intent }) {
  const id = realPublicCardId(params.cardId);
  if (!id) return;
  const lang = params.lang || 'en';
  if (intent === 'preload') {
    warmupCard(peekHandoffCard(id) || { id }, { lang, listings: true });
    return;
  }
  fetchCard(id, { lang, slug: params.slug || '' }).then((page) => {
    // The hero starts with the card page, not after the desk chunk renders;
    // the desk's related prefetch waits for it.
    preloadDeskArt(page?.card);
    afterHero(() => prefetchAfterDesk(page, { lang }));
  }).catch(() => {});
}

const ROUTES = [
  { path: '/', component: RedirectTo, info: { to: '/marketplace' } },
  { path: '/marketplace', component: Home },
  { path: '/marketplace/search', component: Search, preload: preloadSearch },
  { path: '/marketplace/:lang/cards/:cardId/:slug/versions', component: Versions },
  { path: '/marketplace/:lang/cards/:cardId/versions', component: Versions },
  { path: '/marketplace/:lang/cards/:cardId/:slug?', component: Card, preload: preloadCard },
  ...accountRoutes,
  ...commerceRoutes,
  ...browseRoutes,
  ...toolsRoutes,
  { path: '*404', component: UnknownPath },
];

// Journey steps report the route pattern the app matched, never a pathname
// (market/src/ux-journey.js): this table is the only source of those patterns.
setJourneyRoutes(ROUTES);

export const Router = createRouter({
  // No frozen base: a game slug stays in the real URL (and in location.pathname)
  // but matching and route preloads see it stripped, so /marketplace and
  // /one-piece/marketplace are the same route and the page shell stays mounted.
  transformUrl: stripGamePrefix,
  preloadLinks: localPreload(),
  routes: ROUTES,
});

export const { paths } = Router;
