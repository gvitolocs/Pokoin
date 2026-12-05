import assert from 'node:assert/strict';
import test from 'node:test';
import { nextRailScrollLeft, railAtEnd, railAtStart, railWheelAxis } from './rail-scroll.js';

test('back at the start stays put', () => {
  const node = { clientWidth: 1000, scrollWidth: 3000, scrollLeft: 0 };
  assert.equal(nextRailScrollLeft(node, -1), 0);
});

test('next at the end stays put', () => {
  const node = { clientWidth: 1000, scrollWidth: 3000, scrollLeft: 2000 };
  assert.equal(nextRailScrollLeft(node, 1), 2000);
});

test('next from the start pages forward', () => {
  const node = { clientWidth: 1000, scrollWidth: 3000, scrollLeft: 0 };
  assert.equal(nextRailScrollLeft(node, 1), 800);
});

test('prev from the middle pages back', () => {
  const node = { clientWidth: 1000, scrollWidth: 3000, scrollLeft: 800 };
  assert.equal(nextRailScrollLeft(node, -1), 0);
});

test('railAtStart and railAtEnd follow the scroll edges', () => {
  const start = { clientWidth: 1000, scrollWidth: 3000, scrollLeft: 0 };
  const middle = { clientWidth: 1000, scrollWidth: 3000, scrollLeft: 800 };
  const end = { clientWidth: 1000, scrollWidth: 3000, scrollLeft: 2000 };
  const fits = { clientWidth: 1000, scrollWidth: 900, scrollLeft: 0 };
  assert.equal(railAtStart(start), true);
  assert.equal(railAtEnd(start), false);
  assert.equal(railAtStart(middle), false);
  assert.equal(railAtEnd(middle), false);
  assert.equal(railAtStart(end), false);
  assert.equal(railAtEnd(end), true);
  assert.equal(railAtStart(fits), true);
  assert.equal(railAtEnd(fits), true);
});

const FRESH_GESTURE = 400;

test('a pure wheel direction keeps its own axis', () => {
  assert.equal(railWheelAxis(0, 120, null, FRESH_GESTURE), 'y');
  assert.equal(railWheelAxis(0, -120, null, FRESH_GESTURE), 'y');
  assert.equal(railWheelAxis(120, 0, null, FRESH_GESTURE), 'x');
  assert.equal(railWheelAxis(-120, 0, null, FRESH_GESTURE), 'x');
});

test('a small deltaX is vertical, a clearly larger one slides the rail', () => {
  assert.equal(railWheelAxis(20, 120, null, FRESH_GESTURE), 'y');
  assert.equal(railWheelAxis(80, 80, null, FRESH_GESTURE), 'y');
  assert.equal(railWheelAxis(150, 100, null, FRESH_GESTURE), 'y');
  assert.equal(railWheelAxis(200, 100, null, FRESH_GESTURE), 'x');
});

test('the axis decided at the start of a gesture holds through its events', () => {
  assert.equal(railWheelAxis(200, 0, 'y', 16), 'y');
  assert.equal(railWheelAxis(200, 0, 'y', 149), 'y');
  assert.equal(railWheelAxis(0, 200, 'x', 16), 'x');
});

test('a quiet wheel ends the gesture and the next one picks a fresh axis', () => {
  assert.equal(railWheelAxis(200, 0, 'y', 150), 'x');
  assert.equal(railWheelAxis(0, 200, 'x', 600), 'y');
});

test('shift + wheel keeps the native horizontal rail scroll', () => {
  assert.equal(railWheelAxis(0, 120, null, FRESH_GESTURE, true), 'x');
});
