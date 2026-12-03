import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import {
  BOTTOM_EPSILON_PX,
  computeTocScrollTarget,
  isAtPageBottom,
  resolveActiveSpyIndex,
  type SpyPoint,
} from "../src/ts/reader_spy.ts";

const TESTS_DIR = dirname(fileURLToPath(import.meta.url));
const DIST = join(TESTS_DIR, "..", "dist");

function mulberry32(seed: number): () => number {
  let t = seed >>> 0;
  return () => {
    t = (t + 0x6d2b79f5) >>> 0;
    let x = Math.imul(t ^ (t >>> 15), 1 | t);
    x ^= x + Math.imul(x ^ (x >>> 7), 61 | x);
    return ((x ^ (x >>> 14)) >>> 0) / 4294967296;
  };
}

describe("TOC bottom-of-page scroll-spy regression (Bug 1)", () => {
  const sampleEntries: SpyPoint[] = Array.from({ length: 26 }, (_, i) => ({
    id: `item-${i + 1}`,
    secId: `sec-${Math.floor(i / 5) + 1}`,
    top: 320 + i * 260,
  }));

  it("activates the final visible TOC entry at bottom even when its top exceeds maxScroll + topOffset + 28", () => {
    // Realistic tall viewport where last 3 items sit below probeY at maxScrollY
    const lastTop = sampleEntries[sampleEntries.length - 1].top; // 6820
    const maxScrollY = lastTop - 520; // 6300 -> probeY at bottom = 6300 + 52 + 28 = 6380 < 6820!
    const topOffset = 52;

    // Exact bottom
    expect(resolveActiveSpyIndex(sampleEntries, maxScrollY, topOffset, maxScrollY)).toBe(25);
    // Within DPR subpixel rounding tolerance
    expect(
      resolveActiveSpyIndex(
        sampleEntries,
        maxScrollY - BOTTOM_EPSILON_PX,
        topOffset,
        maxScrollY
      )
    ).toBe(25);
    expect(
      resolveActiveSpyIndex(sampleEntries, maxScrollY - 0.5, topOffset, maxScrollY)
    ).toBe(25);

    // Scrolling back up recovers smoothly and monotonically
    const justAboveBottom = resolveActiveSpyIndex(
      sampleEntries,
      maxScrollY - 120,
      topOffset,
      maxScrollY
    );
    expect(justAboveBottom).toBeLessThan(25);
    expect(justAboveBottom).toBeGreaterThanOrEqual(20);

    // Top of page activates first entry
    expect(resolveActiveSpyIndex(sampleEntries, 0, topOffset, maxScrollY)).toBe(0);
  });

  it("never falsely jumps to the last entry on short non-scrollable pages", () => {
    const shortEntries: SpyPoint[] = [
      { id: "item-1", secId: "sec-1", top: 200 },
      { id: "item-2", secId: "sec-1", top: 420 },
      { id: "item-3", secId: "sec-2", top: 640 },
    ];
    expect(resolveActiveSpyIndex(shortEntries, 0, 52, 0)).toBe(0);
    expect(resolveActiveSpyIndex(shortEntries, 0, 52, -120)).toBe(0);
    expect(resolveActiveSpyIndex(shortEntries, 0, 52, 3)).toBe(0);
    expect(resolveActiveSpyIndex([], 0, 52, 1000)).toBe(-1);
    expect(resolveActiveSpyIndex([shortEntries[0]], 0, 52, 0)).toBe(0);
  });

  it("satisfies monotonicity & bottom-snap invariants across 1,000 randomized page geometries (PBT)", () => {
    const rng = mulberry32(0x2026_1203);
    for (let trial = 0; trial < 1000; trial++) {
      const count = 2 + Math.floor(rng() * 35);
      const entries: SpyPoint[] = [];
      let y = 120 + Math.floor(rng() * 400);
      for (let i = 0; i < count; i++) {
        entries.push({
          id: `item-${i + 1}`,
          secId: `sec-${1 + Math.floor(i / 4)}`,
          top: y,
        });
        y += 80 + Math.floor(rng() * 480);
      }
      const viewportH = 500 + Math.floor(rng() * 900);
      const tailPad = 60 + Math.floor(rng() * 300);
      const scrollHeight = y + tailPad;
      const maxScrollY = Math.max(0, scrollHeight - viewportH);
      const topOffset = 48 + Math.floor(rng() * 44);

      const sampleYs = [
        0,
        Math.floor(maxScrollY * 0.15),
        Math.floor(maxScrollY * 0.4),
        Math.floor(maxScrollY * 0.7),
        Math.max(0, maxScrollY - 40),
        Math.max(0, maxScrollY - BOTTOM_EPSILON_PX - 1),
        Math.max(0, maxScrollY - BOTTOM_EPSILON_PX),
        maxScrollY,
      ].sort((a, b) => a - b);

      let prev = 0;
      for (const sy of sampleYs) {
        const idx = resolveActiveSpyIndex(entries, sy, topOffset, maxScrollY);
        expect(idx).toBeGreaterThanOrEqual(prev);
        expect(idx).toBeLessThan(count);
        prev = idx;
      }

      if (maxScrollY > BOTTOM_EPSILON_PX) {
        expect(resolveActiveSpyIndex(entries, maxScrollY, topOffset, maxScrollY)).toBe(
          count - 1
        );
      } else {
        expect(resolveActiveSpyIndex(entries, 0, topOffset, maxScrollY)).toBe(0);
      }
    }
  });

  it("scrolls .toc-side to keep both bottom and top rows visible beneath sticky header and flushes flush-bottom at page bottom", () => {
    const clientH = 600;
    const stickyTop = 96;
    // Row below visible window -> scrolls down
    const down = computeTocScrollTarget(0, clientH, stickyTop, 920, 956);
    expect(down).toBe(956 - clientH + 16);
    // Row above sticky header -> scrolls up
    const up = computeTocScrollTarget(400, clientH, stickyTop, 220, 256);
    expect(up).toBe(220 - stickyTop - 16);
    // Already visible -> no jitter (null)
    expect(computeTocScrollTarget(200, clientH, stickyTop, 420, 456)).toBeNull();
    // Collapsed / zero-height container -> null
    expect(computeTocScrollTarget(0, 0, stickyTop, 400, 440)).toBeNull();
    // At bottom of page -> flushes TOC all the way to maxScrollTop (0px gap)
    expect(computeTocScrollTarget(486, clientH, stickyTop, 920, 956, 16, true, 622)).toBe(622);
    expect(computeTocScrollTarget(614, clientH, stickyTop, 920, 956, 16, true, 622)).toBe(622);
    expect(computeTocScrollTarget(622, clientH, stickyTop, 920, 956, 16, true, 622)).toBeNull();
    // Short non-scrollable TOC at bottom -> no scroll
    expect(computeTocScrollTarget(0, clientH, stickyTop, 200, 240, 16, true, 0)).toBeNull();
  });

  it("isAtPageBottom handles subpixel/zoom tolerance while guarding non-scrollable pages", () => {
    expect(isAtPageBottom(7335, 7335)).toBe(true);
    expect(isAtPageBottom(7335 - BOTTOM_EPSILON_PX, 7335)).toBe(true);
    expect(isAtPageBottom(7335 - BOTTOM_EPSILON_PX - 1, 7335)).toBe(false);
    expect(isAtPageBottom(0, 0)).toBe(false);
    expect(isAtPageBottom(0, BOTTOM_EPSILON_PX)).toBe(false);
    expect(isAtPageBottom(10, BOTTOM_EPSILON_PX)).toBe(false);
  });
});

describe("Long-jump arrival highlight visual hygiene (Bug 2)", () => {
  it("uses restrained ::before wash + left hairline with zero perimeter outline or bottom-border blue tint", () => {
    const readerCss = readFileSync(join(DIST, "reader.css"), "utf8");
    const srcCss = readFileSync(join(TESTS_DIR, "..", "src", "css", "reader.css"), "utf8");

    expect(srcCss).toContain("animation:arrived var(--dur-arrived) var(--ease)");
    expect(readerCss).toContain(".is-arrived{position:relative;isolation:isolate}");
    expect(readerCss).toMatch(/\.is-arrived::?before\{[^}]*animation:arrived var\(--[^)]+\) var\(--[^)]+\)/);
    expect(readerCss).toMatch(/\.is-arrived::?before\{[^}]*box-shadow:inset 2px 0/);

    // Extract @keyframes arrived and .is-arrived rules to verify zero harsh box/outline/border-color
    const kfMatch = readerCss.match(/@keyframes arrived\{([^}]*(?:\{[^}]*\}[^}]*)*)\}/);
    expect(kfMatch, "missing @keyframes arrived").not.toBeNull();
    expect(kfMatch?.[1]).not.toContain("outline");
    expect(kfMatch?.[1]).not.toContain("border-color");
    expect(kfMatch?.[1]).toContain("opacity");

    const arrivedRule = readerCss.match(/\.is-arrived\{([^}]*)\}/);
    expect(arrivedRule, "missing .is-arrived rule").not.toBeNull();
    expect(arrivedRule?.[1]).not.toContain("outline");
    expect(arrivedRule?.[1]).not.toContain("border-color");

    // Preserves keyboard focus outline and reduced-motion opt-out
    expect(readerCss).toMatch(/\.kbd-focus\{outline:2px solid var\(--[^)]+\);outline-offset:4px\}/);
    expect(readerCss).toMatch(/@media\(prefers-reduced-motion:reduce\)\{[^}]*(?:\{[^}]*\}[^}]*)*\.is-arrived::?before\{display:none/);
  });
});
