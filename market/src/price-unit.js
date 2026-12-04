// Viewer price-unit preference for the stock-quote tile (PH-C051).
// Two units: 'local' (the viewer's account/display currency) and 'pkn'.
// Default for everyone — signed in or not — is 'local'; a viewer who prefers
// PKN sees PKN replace the local amount in BOTH quote halves. This module is
// framework-free (localStorage + a listener set) so @market/pkn.js stays pure
// and the Solid store (solid/src/stores/price-unit.js) just bridges to it.

const KEY = 'pokoin.priceUnit';

const UNITS = new Set(['local', 'pkn']);
const listeners = new Set();
let current = readStored();

function readStored() {
  try {
    const stored = localStorage.getItem(KEY);
    if (UNITS.has(stored)) {
      return stored;
    }
  } catch {
    /* private mode */
  }
  return 'local';
}

function emit() {
  listeners.forEach((fn) => fn());
}

export function isPriceUnit(unit) {
  return UNITS.has(String(unit || '').toLowerCase());
}

export function getPriceUnit() {
  return current;
}

export function prefersPkn() {
  return current === 'pkn';
}

export function setPriceUnit(unit) {
  const next = isPriceUnit(unit) ? String(unit).toLowerCase() : 'local';
  if (next === current) {
    return current;
  }
  current = next;
  try {
    localStorage.setItem(KEY, next);
  } catch {
    /* private mode */
  }
  emit();
  return current;
}

export function subscribePriceUnit(fn) {
  listeners.add(fn);
  return () => listeners.delete(fn);
}
