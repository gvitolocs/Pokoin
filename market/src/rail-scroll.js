const EDGE = 8;

export function railAtStart(node) {
  return !node || (Number(node.scrollLeft) || 0) <= EDGE;
}

export function railAtEnd(node) {
  if (!node) {
    return true;
  }
  const max = Math.max(0, Number(node.scrollWidth) - Number(node.clientWidth));
  return max <= EDGE || (Number(node.scrollLeft) || 0) >= max - EDGE;
}

export function nextRailScrollLeft(node, direction) {
  if (!node) {
    return 0;
  }
  const page = Math.max(220, Number(node.clientWidth) * 0.8);
  const max = Math.max(0, Number(node.scrollWidth) - Number(node.clientWidth));
  const left = Number(node.scrollLeft) || 0;
  if (max <= 0) {
    return 0;
  }
  return Math.min(max, Math.max(0, left + direction * page));
}

export function stepRail(node, direction) {
  if (!node) {
    return;
  }
  node.scrollTo({ left: nextRailScrollLeft(node, direction), behavior: 'smooth' });
}

export function syncRailControls(track) {
  if (!track) {
    return;
  }
  const wrap = track.parentElement;
  if (!wrap) {
    return;
  }
  const prev = wrap.querySelector('.rail-prev');
  const next = wrap.querySelector('.rail-next');
  const start = railAtStart(track);
  const end = railAtEnd(track);
  if (prev) {
    prev.disabled = start;
    prev.setAttribute('aria-disabled', start ? 'true' : 'false');
  }
  if (next) {
    next.disabled = end;
    next.setAttribute('aria-disabled', end ? 'true' : 'false');
  }
}

// A trackpad scroll carries a small deltaX, so a gesture only counts as
// horizontal when |deltaX| clearly beats |deltaY|; ties lean vertical.
const WHEEL_AXIS_RATIO = 1.5;
// Silence this long ends the gesture and the next wheel picks a fresh axis.
const WHEEL_GESTURE_GAP_MS = 150;
const WHEEL_LOCK_CLASS = 'is-wheel-y';

export function railWheelAxis(deltaX, deltaY, lock, sinceLastWheel, shiftKey) {
  if (lock && sinceLastWheel < WHEEL_GESTURE_GAP_MS) {
    return lock;
  }
  if (shiftKey) {
    return 'x';
  }
  const x = Math.abs(Number(deltaX) || 0);
  const y = Math.abs(Number(deltaY) || 0);
  return x > y * WHEEL_AXIS_RATIO ? 'x' : 'y';
}

export function bindRailControls(node) {
  if (!node) {
    return () => {};
  }
  // The rail's resting position, kept by the scroll listener: a passive wheel
  // handler runs after the compositor may have already slid the rail, so the
  // first vertical event of a gesture has nothing else to rewind to.
  let restLeft = 0;
  let axis = null;
  let lastWheelAt = 0;
  let releaseTimer = 0;
  const update = () => {
    restLeft = Number(node.scrollLeft) || 0;
    syncRailControls(node);
  };
  const observer = typeof ResizeObserver === 'function' ? new ResizeObserver(update) : null;
  // The observer delivers an initial observation after layout, so the synchronous
  // update only forces a layout when there is no observer to do it.
  if (observer) {
    observer.observe(node);
  } else {
    update();
  }
  const release = () => {
    axis = null;
    node.classList?.remove(WHEEL_LOCK_CLASS);
  };
  const onWheel = (event) => {
    const now = performance.now();
    const next = railWheelAxis(event.deltaX, event.deltaY, axis, now - lastWheelAt, event.shiftKey);
    lastWheelAt = now;
    clearTimeout(releaseTimer);
    axis = next;
    if (next === 'x') {
      node.classList?.remove(WHEEL_LOCK_CLASS);
      return;
    }
    node.classList?.add(WHEEL_LOCK_CLASS);
    if ((Number(node.scrollLeft) || 0) !== restLeft) {
      node.scrollLeft = restLeft;
    }
    releaseTimer = setTimeout(release, WHEEL_GESTURE_GAP_MS);
  };
  // Passive: this handler must never block or slow the page's vertical scroll.
  node.addEventListener('wheel', onWheel, { passive: true });
  node.addEventListener('scroll', update, { passive: true });
  return () => {
    node.removeEventListener('scroll', update);
    node.removeEventListener('wheel', onWheel);
    clearTimeout(releaseTimer);
    release();
    observer?.disconnect();
  };
}
