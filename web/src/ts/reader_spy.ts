export interface SpyPoint {
  readonly id: string;
  readonly secId: string;
  readonly top: number;
}

export interface SpyEntry extends SpyPoint {
  readonly el: HTMLElement;
}

export const LONG_JUMP_PX = 900;
export const TOP_EPSILON_PX = 16;
export const BOTTOM_EPSILON_PX = 16;

/**
 * Returns true when the viewport is at (or within rounding tolerance of) the top of the page.
 */
export function isAtPageTop(scrollY: number): boolean {
  return scrollY <= TOP_EPSILON_PX;
}

/**
 * Returns true when a scrollable page has reached its bottom threshold.
 */
export function isAtPageBottom(scrollY: number, maxScrollY: number): boolean {
  return (
    maxScrollY > BOTTOM_EPSILON_PX &&
    scrollY > 0 &&
    scrollY >= maxScrollY - BOTTOM_EPSILON_PX
  );
}

/**
 * Resolves the active TOC entry index for the current viewport scroll position.
 * Uses binary search on top positions, snapping cleanly to the last visible entry
 * at the bottom and the first visible entry at the top (preserving monotonicity).
 */
export function resolveActiveSpyIndex(
  entries: readonly SpyPoint[],
  scrollY: number,
  topOffset: number,
  maxScrollY: number,
  probeMargin = 28
): number {
  const n = entries.length;
  if (n === 0) return -1;
  if (n === 1) return 0;

  if (isAtPageBottom(scrollY, maxScrollY)) {
    return n - 1;
  }
  if (isAtPageTop(scrollY)) {
    return 0;
  }

  const probeY = scrollY + topOffset + probeMargin;
  let lo = 0;
  let hi = n - 1;
  let best = 0;
  while (lo <= hi) {
    const mid = (lo + hi) >> 1;
    if (entries[mid].top <= probeY) {
      best = mid;
      lo = mid + 1;
    } else {
      hi = mid - 1;
    }
  }
  return best;
}

/**
 * Computes the next scrollTop for `.toc-side` so `[rowTop, rowBottom]` stays
 * inside the visible scroll window beneath `.toc-top`, flushing to `maxScrollTop`
 * at page bottom and to `0` at page top (or when aligning the first entry and it
 * fits cleanly at `scrollTop = 0`). Returns `null` when already aligned.
 */
export function computeTocScrollTarget(
  scrollTop: number,
  clientHeight: number,
  stickyTop: number,
  rowTop: number,
  rowBottom: number,
  pad = 16,
  atBottom = false,
  maxScrollTop?: number,
  atTop = false,
  isFirst = false
): number | null {
  if (clientHeight <= 0) return null;
  if (atBottom && maxScrollTop !== undefined && maxScrollTop > 0) {
    return scrollTop < maxScrollTop ? maxScrollTop : null;
  }
  if (atTop) {
    return scrollTop > 0 ? 0 : null;
  }
  if (isFirst && rowBottom <= clientHeight - pad) {
    return scrollTop > 0 ? 0 : null;
  }
  if (rowTop < scrollTop + stickyTop + pad) {
    return Math.max(0, rowTop - stickyTop - pad);
  }
  if (rowBottom > scrollTop + clientHeight - pad) {
    return Math.max(0, rowBottom - clientHeight + pad);
  }
  return null;
}

export interface JumpAnimatorOptions {
  readonly isReducedMotion: () => boolean;
  readonly shortJumpMaxMs: number;
  readonly arrivedMs: number;
  readonly onUserInterrupt?: () => void;
}

export interface JumpAnimator {
  isSpyLocked(): boolean;
  lockSpy(): void;
  armSpySettle(delayMs: number, onSettled?: () => void): void;
  releaseSpyLock(): void;
  cancelJumpAnim(): void;
  triggerArrived(el: HTMLElement): void;
  clearArrived(): void;
  fastScrollTo(
    destY: number,
    onLanded?: (wasLongJump: boolean) => void,
    onSettled?: () => void
  ): void;
  dispose(): void;
}

export function createJumpAnimator(opts: JumpAnimatorOptions): JumpAnimator {
  let spyLocked = false;
  let spySettleTimer = 0;
  let scrollEndHandler: (() => void) | null = null;
  let jumpRafId = 0;
  let cancelUserInterrupt: (() => void) | null = null;
  let arrivedTimer = 0;
  let lastArrivedEl: HTMLElement | null = null;

  const clearScrollEndHook = (): void => {
    if (spySettleTimer) {
      window.clearTimeout(spySettleTimer);
      spySettleTimer = 0;
    }
    if (scrollEndHandler) {
      window.removeEventListener("scrollend", scrollEndHandler);
      scrollEndHandler = null;
    }
  };

  const clearUserInterrupt = (): void => {
    if (cancelUserInterrupt) {
      cancelUserInterrupt();
      cancelUserInterrupt = null;
    }
  };

  const releaseSpyLock = (): void => {
    clearScrollEndHook();
    clearUserInterrupt();
    spyLocked = false;
  };

  const cancelJumpAnim = (): void => {
    if (jumpRafId) {
      window.cancelAnimationFrame(jumpRafId);
      jumpRafId = 0;
    }
    clearUserInterrupt();
    clearScrollEndHook();
  };

  const armSpySettle = (delayMs: number, onSettled?: () => void): void => {
    clearScrollEndHook();
    const finish = (): void => {
      releaseSpyLock();
      onSettled?.();
    };
    scrollEndHandler = finish;
    window.addEventListener("scrollend", finish, { once: true });
    spySettleTimer = window.setTimeout(finish, delayMs);
  };

  const clearArrived = (): void => {
    if (arrivedTimer) {
      window.clearTimeout(arrivedTimer);
      arrivedTimer = 0;
    }
    if (lastArrivedEl) {
      lastArrivedEl.classList.remove("is-arrived");
      lastArrivedEl = null;
    }
  };

  const triggerArrived = (el: HTMLElement): void => {
    if (opts.isReducedMotion()) return;
    clearArrived();
    void el.offsetWidth;
    el.classList.add("is-arrived");
    lastArrivedEl = el;
    arrivedTimer = window.setTimeout(() => {
      el.classList.remove("is-arrived");
      if (lastArrivedEl === el) lastArrivedEl = null;
      arrivedTimer = 0;
    }, opts.arrivedMs);
  };

  const fastScrollTo = (
    destY: number,
    onLanded?: (wasLongJump: boolean) => void,
    onSettled?: () => void
  ): void => {
    cancelJumpAnim();
    const targetY = Math.max(0, Math.round(destY));
    const startY = window.scrollY;
    const dist = Math.abs(targetY - startY);

    spyLocked = true;

    const onInterrupt = (): void => {
      cancelJumpAnim();
      releaseSpyLock();
      opts.onUserInterrupt?.();
    };
    window.addEventListener("wheel", onInterrupt, { once: true, passive: true });
    window.addEventListener("touchstart", onInterrupt, {
      once: true,
      passive: true,
    });
    window.addEventListener("pointerdown", onInterrupt, {
      once: true,
      passive: true,
    });
    cancelUserInterrupt = () => {
      window.removeEventListener("wheel", onInterrupt);
      window.removeEventListener("touchstart", onInterrupt);
      window.removeEventListener("pointerdown", onInterrupt);
    };

    if (opts.isReducedMotion() || dist > LONG_JUMP_PX || dist < 2) {
      window.scrollTo({
        top: targetY,
        behavior: "instant" as ScrollBehavior,
      });
      onLanded?.(dist > LONG_JUMP_PX && !opts.isReducedMotion());
      armSpySettle(120, onSettled);
      return;
    }

    const duration = Math.min(
      opts.shortJumpMaxMs,
      Math.max(90, Math.round(dist * 0.22))
    );
    const t0 = performance.now();

    const step = (now: number): void => {
      const p = Math.min(1, (now - t0) / duration);
      const ease = 1 - (1 - p) * (1 - p) * (1 - p);
      window.scrollTo(0, Math.round(startY + (targetY - startY) * ease));
      if (p < 1) {
        jumpRafId = window.requestAnimationFrame(step);
      } else {
        jumpRafId = 0;
        window.scrollTo(0, targetY);
        onLanded?.(false);
        armSpySettle(100, onSettled);
      }
    };
    jumpRafId = window.requestAnimationFrame(step);
  };

  return {
    isSpyLocked: () => spyLocked,
    lockSpy: () => {
      spyLocked = true;
    },
    armSpySettle,
    releaseSpyLock,
    cancelJumpAnim,
    triggerArrived,
    clearArrived,
    fastScrollTo,
    dispose() {
      cancelJumpAnim();
      releaseSpyLock();
      clearArrived();
    },
  };
}
