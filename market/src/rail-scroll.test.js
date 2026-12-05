import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import test from 'node:test';
import { bindRailControls, nextRailScrollLeft, railAtEnd, railAtStart, railWheelAxis } from './rail-scroll.js';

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

function fakeRail(scrollLeft = 0) {
  const listeners = new Map();
  const classes = new Set();
  const at = (type) => listeners.get(type) || [];
  return {
    scrollLeft,
    scrollWidth: 3000,
    clientWidth: 1000,
    parentElement: { querySelector: () => null },
    classList: {
      add: (name) => classes.add(name),
      remove: (name) => classes.delete(name),
      contains: (name) => classes.has(name),
    },
    addEventListener(type, handler) {
      listeners.set(type, [...at(type), handler]);
    },
    removeEventListener(type, handler) {
      listeners.set(type, at(type).filter((fn) => fn !== handler));
    },
    fire(type, event) {
      for (const handler of at(type)) handler(event);
    },
    count: at,
  };
}

test('a vertical wheel gesture locks the rail sideways and unbind clears it', () => {
  const node = fakeRail(0);
  const cleanup = bindRailControls(node);
  assert.equal(node.count('wheel').length, 1, 'bindRailControls listens for wheel');
  node.fire('wheel', { deltaX: 0, deltaY: 120 });
  assert.equal(node.classList.contains('is-wheel-y'), true, 'a vertical gesture locks the axis');
  assert.equal(node.scrollLeft, 0, 'the page keeps its own scroll position');
  cleanup();
  assert.equal(node.count('wheel').length, 0, 'cleanup removes the wheel listener');
  assert.equal(node.count('scroll').length, 0, 'cleanup removes the scroll listener');
  assert.equal(node.classList.contains('is-wheel-y'), false, 'cleanup drops the lock');
});

test('a vertical gesture rewinds the slide the first wheel event already took', () => {
  const node = fakeRail(0);
  const cleanup = bindRailControls(node);
  node.fire('scroll', {});
  node.scrollLeft = 40; // the compositor slid the rail before the handler ran
  node.fire('wheel', { deltaX: 6, deltaY: 120 });
  assert.equal(node.scrollLeft, 0, 'the stray sideways step is put back');
  cleanup();
});

test('a horizontal wheel gesture leaves the rail free to slide', () => {
  const node = fakeRail(120);
  const cleanup = bindRailControls(node);
  node.fire('wheel', { deltaX: 240, deltaY: 0 });
  assert.equal(node.classList.contains('is-wheel-y'), false, 'a sideways swipe stays unlocked');
  assert.equal(node.scrollLeft, 120, 'the rail keeps the position the gesture gave it');
  cleanup();
});

test('the vertical lock is dropped when the gesture goes quiet', async () => {
  const node = fakeRail();
  const cleanup = bindRailControls(node);
  node.fire('wheel', { deltaX: 4, deltaY: 120 });
  assert.equal(node.classList.contains('is-wheel-y'), true);
  await new Promise((resolve) => setTimeout(resolve, 220));
  assert.equal(node.classList.contains('is-wheel-y'), false, 'the lock ends with the gesture');
  cleanup();
});

test('the lock class is a rail rule that only hides overflow-x', () => {
  const css = readFileSync(join(dirname(fileURLToPath(import.meta.url)), 'styles.css'), 'utf8');
  assert.match(css, /\.rail-scroll\.is-wheel-y \{[^}]*overflow-x:\s*hidden/);
  assert.doesNotMatch(css, /\.rail-scroll\.is-wheel-y \{[^}]*height:/);
  assert.doesNotMatch(css, /\.rail-scroll\.is-wheel-y \{[^}]*overflow-y:/);
});
