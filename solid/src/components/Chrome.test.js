import assert from 'node:assert/strict';
import fs from 'node:fs';
import test from 'node:test';

const read = (rel) => fs.readFileSync(new URL(rel, import.meta.url), 'utf8');
const chrome = read('./Chrome.jsx');
const app = read('../App.jsx');

test('the nav dot is driven by the same /api/chat list seam as the Messages page', () => {
  assert.match(chrome, /listConversations/);
  assert.match(chrome, /unreadMessagesCount/);
  assert.match(chrome, /messages-unread-dot/);
  assert.match(chrome, /MESSAGES_UNREAD_REFRESH_MS/);
});

test('closed ChatDock shows a fixed bottom-right FAB that opens the list', () => {
  const dock = read('./ChatDock.jsx');
  assert.match(dock, /class="chat-fab"/);
  assert.match(dock, /openChatList\(\)/);
  assert.match(dock, /chat-fab-badge/);
});

test('the cookie banner publishes its height so the chat button sits above Accept', () => {
  const banner = read('./CookieBanner.jsx');
  assert.match(banner, /setProperty\('--cookie-banner-h'/);
  assert.match(banner, /removeProperty\('--cookie-banner-h'\)/);
  assert.match(banner, /new ResizeObserver\(sync\)/);
});

test('the footer reopens the cookie banner so a made answer can be changed', () => {
  const banner = read('./CookieBanner.jsx');
  assert.match(chrome, /import \{ openCookieSettings \} from '\.\/CookieBanner\.jsx'/);
  assert.match(chrome, /<button type="button" class="cookie-settings" onClick=\{\(\) => openCookieSettings\(\)\}>Cookie settings<\/button>/);
  const privacy = chrome.indexOf('<AppLink to={APP.privacy}>Privacy</AppLink>');
  assert.ok(privacy > -1 && privacy < chrome.indexOf('class="cookie-settings"'));
  assert.match(banner, /export function openCookieSettings\(\)/);
  assert.match(banner, /const \[settingsOpen, setSettingsOpen\] = createSignal\(false\)/);
  // A first visit is still answered by the shared rule, not by the request.
  assert.match(banner, /const \[answered, setAnswered\] = createSignal\(!shouldShowCookieBanner\(\)\)/);
  assert.match(banner, /requested: settingsOpen\(\)/);
  // Withdrawing "Accept all" takes Google's store badge down with it.
  assert.match(banner, /const withdraws = hasFullCookieConsent\(\);/);
  assert.match(banner, /if \(withdraws\)[\s\S]{0,160}?removeReviewsBadge\(\)/);
});

test('extension side-panel desk clips chrome and skips the origin-down page', () => {
  assert.match(app, /classList\.toggle\('is-extension-desk', framed\)/);
  assert.match(app, /const framed = framedByChromeExtension\(\)/);
  assert.match(app, /<Show when=\{!\(originDown\(\) && !framed\)\} fallback=\{<WorkingOnIt \/>\}>/);
  // Bare pages (test boards, the extension bridge) never show the origin-down page.
  assert.match(app, /<Show when=\{!bare\(\)\} fallback=\{route\(\)\}>/);
});

test('satellite eras and set icons stay off the Pokémon catalogs', () => {
  const era = read('../pages/Era.jsx');
  const sets = read('../pages/Sets.jsx');
  assert.match(era, /SatelliteEras/);
  assert.match(era, /isPokemonGame/);
  assert.match(era, /does not use Pokémon TCG blocks/);
  assert.match(sets, /satelliteGroups/);
  assert.match(sets, /pokemon\s*\?\s*groupExpansions/);
});

test('Dashboard uses the CardGTS arrows; CardGTS remains in the preview, footer and phone menu', () => {
  const menu = read('./MobileMenu.jsx');
  assert.match(chrome, /<BuySellIcon size=\{20\} \/>/);
  assert.doesNotMatch(chrome, /buysell: BUYSELL_ICON/);
  assert.doesNotMatch(chrome, /class="buysell-link"/);
  assert.match(chrome, /<NavHover id="dashboard"[^>]*>\s*<AppLink to=\{DASHBOARD_HOME\} aria-label="Dashboard"><BuySellIcon size=\{20\} \/><\/AppLink>/);
  assert.match(read('./NavPreviews.jsx'), /class="nav-cardgts tile-cta" href="\/cardgts"/);
  assert.match(chrome, /<AppLink to="\/cardgts">CardGTS<\/AppLink>/);
  assert.match(menu, /<Row to="\/cardgts" mark="buysell" label="CardGTS"/);
});

test('Assets nav preview prints the viewer-currency value, not PKN', () => {
  const src = read('./NavPreviews.jsx');
  assert.match(src, /formatAssetsValue\(last\(\), sellerCurrency\(\)\)/);
  assert.doesNotMatch(src, /formatPknNumber/);
  assert.doesNotMatch(src, /\} PKN/);
});

test('Dashboard preview tiles keep icons beside single-line labels', () => {
  const css = read('../../../market/src/styles.css');
  assert.match(css, /\.icon-nav \.nav-preview \.nav-scan,\s*\.icon-nav \.nav-preview \.nav-cardgts \{[^}]*flex-direction: row;[^}]*align-items: center;/);
  assert.match(css, /\.icon-nav \.nav-preview \.nav-scan,\s*\.icon-nav \.nav-preview \.nav-cardgts \{[^}]*white-space: nowrap;/);
});
