import { getPriceUnit, subscribePriceUnit } from '@market/price-unit.js';
import { fromExternalStore } from '../lib/external.js';

/** Viewer price unit ('local' | 'pkn') for the stock-quote tile. */
export const priceUnit = fromExternalStore(subscribePriceUnit, getPriceUnit);
