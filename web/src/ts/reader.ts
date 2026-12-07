import { initFilter } from "./filter";
import {
  captureVisibleAnchor,
  initMast,
  LANG_ANCHOR_KEY,
  type LangAnchorSnapshot,
  type MastController,
} from "./mast";
import {
  createJumpAnimator,
  isAtPageBottom,
  isAtPageTop,
  resolveActiveSpyIndex,
  type SpyEntry,
} from "./reader_spy";
import { initReaderToc } from "./reader_toc";

const CHECK_SVG =
  '<svg viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M3 8.5l3.2 3.2L13 4.8"/></svg>';

interface PaneController {
  pane: Document | HTMLElement;
  activate(anchorSnap?: LangAnchorSnapshot | null): void;
  deactivate(): void;
  rebuildSpyCache(): void;
  onScroll(): void;
  jumpToElement(el: HTMLElement, updateHash?: boolean): void;
}

function consumeLangAnchor(): LangAnchorSnapshot | null {
  try {
    const raw = sessionStorage.getItem(LANG_ANCHOR_KEY);
    if (!raw) return null;
    sessionStorage.removeItem(LANG_ANCHOR_KEY);
    const parsed = JSON.parse(raw) as Partial<LangAnchorSnapshot>;
    if (
      typeof parsed.anchorId === "string" &&
      typeof parsed.relTop === "number" &&
      typeof parsed.ts === "number" &&
      Date.now() - parsed.ts < 5000
    ) {
      return parsed as LangAnchorSnapshot;
    }
  } catch {
    // Ignore storage/parse errors.
  }
  return null;
}

function findAnchorInScope(
  scope: Document | HTMLElement,
  anchorId: string
): HTMLElement | null {
  if (!anchorId || anchorId === "__top__") return null;
  const escaped = CSS.escape(anchorId);
  return scope.querySelector<HTMLElement>(`#${escaped}, #en-${escaped}`);
}

function initReaderPane(
  scope: Document | HTMLElement,
  mast: MastController,
  isActive: () => boolean,
  onCrossPaneTarget?: (el: HTMLElement) => void
): PaneController {
  const root = document.documentElement;
  const mainEl = scope.querySelector<HTMLElement>("main.prose-col, main");
  const toTopBtn = scope.querySelector<HTMLButtonElement>("[data-to-top]");
  const liveEl = scope.querySelector<HTMLElement>(
    "[aria-live='polite'].sr-only, #liveAnnounce"
  );
  const readMetaEl = scope.querySelector<HTMLElement>(
    '.issue-meta [data-k="read"]'
  );
  const countMetaEl = scope.querySelector<HTMLElement>(
    '.issue-meta [data-k="count"]'
  );
  const catChips = Array.from(
    scope.querySelectorAll<HTMLButtonElement>(".chip[data-cat]")
  );
  const summarySection = scope.querySelector<HTMLElement>(
    "section.issue-summary"
  );
  const filterBanner = scope.querySelector<HTMLElement>("[data-filter-banner]");
  const fbText =
    filterBanner?.querySelector<HTMLElement>("[data-fb-text]") ?? null;

  const paneIsZh = (): boolean => {
    if (scope instanceof HTMLElement) {
      const lang = scope.getAttribute("lang") || scope.dataset.lang || "";
      if (lang) return lang.toLowerCase().startsWith("zh");
    }
    return mast.isZh();
  };

  const catLabelMap = new Map<string, string>();
  for (const chip of catChips) {
    const cat = chip.dataset.cat || "";
    if (!cat || cat === "all" || catLabelMap.has(cat)) continue;
    const clone = chip.cloneNode(true) as HTMLElement;
    clone.querySelectorAll(".n").forEach((n) => n.remove());
    const lbl = (clone.textContent || "").trim();
    if (lbl) catLabelMap.set(cat, lbl);
  }

  const stories = Array.from(
    scope.querySelectorAll<HTMLElement>("article.story")
  );
  const sections = Array.from(
    scope.querySelectorAll<HTMLElement>("section.sec")
  );
  const validCategories = new Set<string>(
    sections.map((s) => s.dataset.category || s.id).filter(Boolean)
  );

  const toc = initReaderToc({ scope, isActive, paneIsZh });
  const tocEl = toc.tocEl;
  const jump = createJumpAnimator({
    isReducedMotion: () => mast.isReducedMotion(),
    shortJumpMaxMs: __MOTION_SHORT_JUMP_MS__,
    arrivedMs: __MOTION_ARRIVED_MS__,
    onUserInterrupt: () => updateSpy(),
  });

  let spyEntries: SpyEntry[] = [];
  let lastVisibleCount = stories.length;

  const announce = (msg: string): void => {
    if (!liveEl) return;
    liveEl.textContent = "";
    window.requestAnimationFrame(() => {
      liveEl.textContent = msg;
    });
  };

  const scrollToTop = (): void => {
    if (spyEntries.length > 0) {
      toc.setActiveEntry(spyEntries[0], false, {
        atTop: true,
        isFirst: true,
      });
    }
    jump.fastScrollTo(0, undefined, () => updateSpy());
  };
  toc.dockTopBtn?.addEventListener("click", scrollToTop);
  toTopBtn?.addEventListener("click", scrollToTop);

  const rebuildSpyCache = (): void => {
    if (!isActive()) {
      spyEntries = [];
      return;
    }
    const next: SpyEntry[] = [];
    for (const sec of sections) {
      if (sec.hidden) continue;
      const secId = sec.id;
      const secStories = Array.from(
        sec.querySelectorAll<HTMLElement>("article.story")
      ).filter((s) => !s.hidden && s.id);
      if (secStories.length === 0 && secId) {
        next.push({
          id: secId,
          secId,
          el: sec,
          top: sec.getBoundingClientRect().top + window.scrollY,
        });
      } else {
        for (const st of secStories) {
          next.push({
            id: st.id,
            secId,
            el: st,
            top: st.getBoundingClientRect().top + window.scrollY,
          });
        }
      }
    }
    next.sort((a, b) => a.top - b.top);
    spyEntries = next;
  };

  const getMaxScrollY = (): number => {
    const se = document.scrollingElement ?? root;
    const vh = root.clientHeight || window.innerHeight;
    return Math.max(0, se.scrollHeight - vh);
  };

  const updateSpy = (maxScrollY?: number): void => {
    if (!isActive() || jump.isSpyLocked()) return;
    if (spyEntries.length === 0) return;
    const docH = maxScrollY ?? getMaxScrollY();
    const atBottom = isAtPageBottom(window.scrollY, docH);
    const atTop = !atBottom && isAtPageTop(window.scrollY);
    const idx = resolveActiveSpyIndex(
      spyEntries,
      window.scrollY,
      mast.getTopOffset(),
      docH
    );
    if (idx >= 0) {
      toc.setActiveEntry(spyEntries[idx], false, {
        atBottom,
        atTop,
        isFirst: idx === 0,
      });
    }
  };

  const onScroll = (): void => {
    if (!isActive()) return;
    const docH = getMaxScrollY();
    const prog = docH > 0 ? Math.min(1, Math.max(0, window.scrollY / docH)) : 0;
    root.style.setProperty("--read-prog", prog.toFixed(4));
    if (toc.dockTopBtn) toc.dockTopBtn.hidden = window.scrollY <= 600;
    if (toTopBtn) {
      const show = window.scrollY > 420;
      toTopBtn.classList.toggle("is-show", show);
      (toTopBtn as HTMLButtonElement & { inert: boolean }).inert = !show;
      toTopBtn.setAttribute("aria-hidden", show ? "false" : "true");
    }
    updateSpy(docH);
  };

  // Pre-build search cache + per-story metadata
  const normSearch = (s: string): string =>
    s.replace(/\u2011/g, "-").toLowerCase();
  const storyMeta = new Map<
    HTMLElement,
    { text: string; tags: Set<string>; category: string; words: number }
  >();
  for (const st of stories) {
    const rawTags = (st.dataset.tags || "")
      .split("|")
      .map((t) => t.trim())
      .filter(Boolean);
    const category =
      st.dataset.category ||
      st.closest<HTMLElement>("section.sec")?.dataset.category ||
      "";
    const words = Number.parseInt(st.dataset.words || "0", 10) || 0;
    storyMeta.set(st, {
      text: normSearch(`${st.textContent || ""} ${rawTags.join(" ")}`),
      tags: new Set(rawTags),
      category,
      words,
    });
  }

  let hasRunInitialFilter = false;
  const filter = initFilter({
    mast,
    root: scope,
    isActive,
    validCategories,
    onFilter: (query, activeTags, activeCat) => {
      const qLow = normSearch(query);
      const hasAnyFilter =
        qLow.length > 0 || activeTags.size > 0 || activeCat !== "all";
      let matched = 0;
      let totalWords = 0;
      const facetedCounts = new Map<string, number>();
      let facetAll = 0;

      for (const st of stories) {
        const meta = storyMeta.get(st);
        let matchesTagQ = true;
        if (meta) {
          for (const t of activeTags) {
            if (!meta.tags.has(t)) {
              matchesTagQ = false;
              break;
            }
          }
          if (matchesTagQ && qLow && !meta.text.includes(qLow)) {
            matchesTagQ = false;
          }
        }
        if (matchesTagQ && meta) {
          facetAll++;
          facetedCounts.set(
            meta.category,
            (facetedCounts.get(meta.category) || 0) + 1
          );
        }
        const ok =
          matchesTagQ &&
          (activeCat === "all" || (meta?.category ?? "") === activeCat);
        st.hidden = !ok;
        if (ok) {
          matched++;
          totalWords += meta?.words ?? 0;
        }
        if (tocEl && st.id) {
          const tocLink = tocEl.querySelector<HTMLElement>(
            `a[href="#${CSS.escape(st.id)}"]`
          );
          const li = tocLink?.closest("li");
          if (li) li.hidden = !ok;
        }
      }

      for (const sec of sections) {
        const secStories = Array.from(
          sec.querySelectorAll<HTMLElement>("article.story")
        );
        const visCount = secStories.filter((s) => !s.hidden).length;
        sec.hidden = visCount === 0;
        const grp = tocEl?.querySelector<HTMLElement>(
          `.ts-group[data-sec="${CSS.escape(sec.id)}"]`
        );
        if (grp) {
          grp.hidden = visCount === 0;
          const cnt = grp.querySelector<HTMLElement>(".ts-cnt");
          if (cnt) {
            const total = Number(cnt.dataset.total || String(secStories.length));
            cnt.textContent = hasAnyFilter
              ? `${visCount}/${total}`
              : `${total}`;
          }
        }
      }

      for (const chip of catChips) {
        const cat = chip.dataset.cat || "all";
        const n = cat === "all" ? facetAll : facetedCounts.get(cat) || 0;
        chip.setAttribute("aria-pressed", cat === activeCat ? "true" : "false");
        if (n === 0 && cat !== "all") {
          chip.setAttribute("aria-disabled", "true");
        } else {
          chip.removeAttribute("aria-disabled");
        }
        const numEl = chip.querySelector<HTMLElement>(".n");
        if (numEl) numEl.textContent = String(n);
      }

      const mins = matched > 0 ? Math.max(1, Math.round(totalWords / 400)) : 0;
      if (readMetaEl) {
        const tpl = readMetaEl.dataset.readTpl || "{m} min";
        const parts = tpl.split("{m}");
        readMetaEl.textContent = "";
        readMetaEl.append(parts[0] || "");
        const b = document.createElement("b");
        b.textContent = String(mins);
        readMetaEl.append(b, parts[1] || "");
      }
      if (countMetaEl) {
        const total = stories.length;
        const unit = paneIsZh()
          ? " \u6761"
          : matched === 1 && !hasAnyFilter
            ? " item"
            : " items";
        countMetaEl.textContent = "";
        const b = document.createElement("b");
        b.textContent = hasAnyFilter ? `${matched} / ${total}` : `${total}`;
        countMetaEl.append(b, unit);
      }

      if (summarySection) summarySection.hidden = hasAnyFilter;
      if (filterBanner) {
        const showBanner = hasAnyFilter && matched > 0;
        filterBanner.hidden = !showBanner;
        if (showBanner && fbText) {
          const parts: string[] = [];
          if (activeCat !== "all") {
            parts.push(catLabelMap.get(activeCat) || activeCat);
          }
          for (const t of activeTags) parts.push(`#${t}`);
          if (query) parts.push(`\u201c${query}\u201d`);
          const zh = paneIsZh();
          const countPart = zh
            ? `${matched} \u6761`
            : `${matched} ${matched === 1 ? "item" : "items"}`;
          const readPart = zh ? `\u7ea6 ${mins} \u5206\u949f` : `${mins} min`;
          const prefix = zh ? "\u5f53\u524d\u7b5b\u9009\uff1a" : "Filtered: ";
          fbText.textContent = `${prefix}${parts.join(" \u00b7 ")} \u00b7 ${countPart} \u00b7 ${readPart}`;
        }
      }

      lastVisibleCount = matched;
      toc.updateDockCountLabel(matched);
      if (hasRunInitialFilter) {
        announce(
          paneIsZh()
            ? `\u663e\u793a ${matched} \u6761`
            : `Showing ${matched} items`
        );
      }
      hasRunInitialFilter = true;

      rebuildSpyCache();
      updateSpy();
      return { matched, total: stories.length };
    },
    onFirstMatchScroll: () => {
      const first = stories.find((s) => !s.hidden);
      if (first) jumpToElement(first, false);
    },
  });

  for (const chip of catChips) {
    chip.addEventListener("click", () => {
      const cat = chip.dataset.cat || "all";
      const isZero = chip.getAttribute("aria-disabled") === "true";
      filter.setCategory(cat, isZero);
    });
  }

  const jumpToElement = (
    el: HTMLElement,
    updateHash = true,
    flash = false
  ): void => {
    const targetStory =
      el.closest<HTMLElement>("article.story") ??
      (el.matches("article.story") ? el : null);
    if (targetStory && targetStory.hidden && filter.hasActiveFilters()) {
      filter.clear();
    }
    const doScroll = (): void => {
      const targetY = el.getBoundingClientRect().top + window.scrollY;
      const topOffset = mast.getTopOffset();
      const dest = targetY - topOffset - 12;
      if (updateHash && el.id) {
        try {
          window.history.replaceState(
            null,
            "",
            `${window.location.pathname}${window.location.search}#${el.id}`
          );
        } catch {
          // Ignore history restrictions.
        }
      }
      const sec = el.closest<HTMLElement>("section.sec");
      if (el.id) {
        const isFirst = spyEntries.length > 0 && spyEntries[0].id === el.id;
        toc.setActiveEntry(
          { id: el.id, secId: sec?.id || el.id, el, top: targetY },
          true,
          { isFirst }
        );
      }
      jump.fastScrollTo(dest, (wasLongJump) => {
        if (flash || wasLongJump) jump.triggerArrived(el);
      });
    };

    if (toc.isSheetOpen()) {
      toc.closeSheet(false);
      window.requestAnimationFrame(doScroll);
    } else {
      doScroll();
    }
  };

  // Intercept in-page anchor clicks + source expand + copy link
  const clickScope: EventTarget = scope instanceof Element ? scope : document;
  clickScope.addEventListener("click", (e: Event) => {
    if (!isActive()) return;
    const targetNode = e.target as Element | null;
    const srcMore = targetNode?.closest<HTMLButtonElement>("[data-src-more]");
    if (srcMore) {
      const footer = srcMore.closest<HTMLElement>(".story-links");
      if (footer) {
        for (const extra of Array.from(
          footer.querySelectorAll<HTMLElement>("[data-src-extra]")
        )) {
          extra.hidden = false;
        }
      }
      srcMore.hidden = true;
      return;
    }

    const copyBtn = targetNode?.closest<HTMLButtonElement>(
      ".copy-link[data-copy-anchor]"
    );
    if (copyBtn) {
      e.preventDefault();
      const anchor = copyBtn.dataset.copyAnchor || "";
      if (!anchor) return;
      const url = `${window.location.origin}${window.location.pathname}#${anchor}`;
      const finish = (): void => {
        const origHtml = copyBtn.dataset.origSvg || copyBtn.innerHTML;
        if (!copyBtn.dataset.origSvg) copyBtn.dataset.origSvg = origHtml;
        copyBtn.classList.add("is-copied");
        copyBtn.innerHTML = CHECK_SVG;
        announce(paneIsZh() ? "\u5df2\u590d\u5236\u94fe\u63a5" : "Link copied");
        window.setTimeout(() => {
          copyBtn.classList.remove("is-copied");
          copyBtn.innerHTML = origHtml;
        }, __MOTION_COPY_HOLD_MS__);
      };
      if (navigator.clipboard && navigator.clipboard.writeText) {
        navigator.clipboard.writeText(url).then(finish, finish);
      } else {
        finish();
      }
      return;
    }

    const link = targetNode?.closest<HTMLAnchorElement>('a[href^="#"]');
    if (!link || link.classList.contains("skip-link")) return;
    const hash = link.getAttribute("href") || "";
    if (hash.length < 2) return;
    const target = document.getElementById(hash.slice(1));
    if (!target) return;
    e.preventDefault();
    if (
      scope instanceof HTMLElement &&
      !scope.contains(target) &&
      onCrossPaneTarget
    ) {
      onCrossPaneTarget(target);
      return;
    }
    const fromSummary = Boolean(link.closest("section.issue-summary"));
    jumpToElement(target, true, fromSummary);
  });

  // Keyboard shortcuts: j/k (next/prev story), [/] (prev/next issue)
  let kbdIdx = -1;
  document.addEventListener("keydown", (e: KeyboardEvent) => {
    if (!isActive() || toc.isSheetOpen()) return;
    if (
      e.metaKey ||
      e.ctrlKey ||
      e.altKey ||
      mast.isTypingTarget(e.target)
    ) {
      return;
    }

    if (e.key === "j" || e.key === "k") {
      const visible = stories.filter((s) => !s.hidden);
      if (visible.length === 0) return;
      e.preventDefault();
      if (kbdIdx >= 0 && kbdIdx < visible.length) {
        visible[kbdIdx].classList.remove("kbd-focus");
      } else {
        for (const s of stories) s.classList.remove("kbd-focus");
      }
      kbdIdx =
        e.key === "j"
          ? Math.min(visible.length - 1, kbdIdx + 1)
          : kbdIdx <= 0
            ? 0
            : kbdIdx - 1;
      const cur = visible[kbdIdx];
      cur.classList.add("kbd-focus");
      jumpToElement(cur, false);
      return;
    }

    if (e.key === "[" || e.key === "]") {
      const rel = e.key === "[" ? "prev" : "next";
      const navLink = scope.querySelector<HTMLAnchorElement>(
        `nav.issue-nav.top a[rel="${rel}"], nav.issue-nav.top a[data-nav="${rel}"]`
      );
      if (navLink?.href) {
        e.preventDefault();
        window.location.assign(navLink.href);
      }
    }
  });

  if (mainEl && typeof ResizeObserver !== "undefined") {
    const ro = new ResizeObserver(() => {
      if (isActive()) {
        rebuildSpyCache();
        onScroll();
      }
    });
    ro.observe(mainEl);
  }

  return {
    pane: scope,
    activate(anchorSnap?: LangAnchorSnapshot | null) {
      toc.resetActive();
      kbdIdx = -1;
      toc.syncFromPref();
      filter.refreshTags();
      toc.updateDockCountLabel(lastVisibleCount);
      rebuildSpyCache();

      const snap = anchorSnap ?? consumeLangAnchor();
      if (snap) {
        jump.lockSpy();
        let syncOnSettle = false;
        if (snap.anchorId === "__top__") {
          window.scrollTo({ top: 0, behavior: "instant" as ScrollBehavior });
          if (spyEntries.length > 0) {
            toc.setActiveEntry(spyEntries[0], false, {
              atTop: true,
              isFirst: true,
            });
          }
          syncOnSettle = true;
        } else {
          const el = findAnchorInScope(scope, snap.anchorId);
          if (el) {
            const targetY = el.getBoundingClientRect().top + window.scrollY;
            const dest = Math.max(0, Math.round(targetY - snap.relTop));
            window.scrollTo({
              top: dest,
              behavior: "instant" as ScrollBehavior,
            });
            const sec = el.closest<HTMLElement>("section.sec");
            const isFirst =
              spyEntries.length > 0 && spyEntries[0].id === el.id;
            toc.setActiveEntry(
              { id: el.id, secId: sec?.id || el.id, el, top: targetY },
              true,
              { isFirst }
            );
          } else {
            syncOnSettle = true;
          }
        }
        jump.armSpySettle(300, syncOnSettle ? () => updateSpy() : undefined);
      } else if (window.location.hash.length > 1) {
        const target = document.getElementById(window.location.hash.slice(1));
        if (
          target &&
          (scope === document ||
            (scope instanceof HTMLElement && scope.contains(target)))
        ) {
          jumpToElement(target, false, true);
        }
      }

      onScroll();
    },
    deactivate() {
      jump.dispose();
      toc.closeSheet(false);
      if (filter.isOpen()) filter.close(false);
      spyEntries = [];
    },
    rebuildSpyCache,
    onScroll,
    jumpToElement,
  };
}

function bindWindowLifecycle(getActive: () => PaneController | undefined): void {
  let scrollRaf = 0;
  window.addEventListener(
    "scroll",
    () => {
      if (!scrollRaf) {
        scrollRaf = window.requestAnimationFrame(() => {
          scrollRaf = 0;
          getActive()?.onScroll();
        });
      }
    },
    { passive: true }
  );
  const syncLayout = (): void => {
    const active = getActive();
    if (!active) return;
    active.rebuildSpyCache();
    active.onScroll();
  };
  window.addEventListener("resize", syncLayout, {
    passive: true,
  });
  document.fonts?.ready?.then(syncLayout);
}

function initReader(): void {
  const mast = initMast();
  const panes = Array.from(document.querySelectorAll<HTMLElement>(".lang-pane"));

  if (panes.length === 0) {
    const ctrl = initReaderPane(document, mast, () => true);
    bindWindowLifecycle(() => ctrl);
    ctrl.activate();
    return;
  }

  const zhRadio = document.getElementById(
    "language-zh"
  ) as HTMLInputElement | null;
  const enRadio = document.getElementById(
    "en-language"
  ) as HTMLInputElement | null;
  const paneControllers = new Map<HTMLElement, PaneController>();

  const paneForLang = (code: string): HTMLElement | undefined =>
    panes.find(
      (p) =>
        p.dataset.lang === code ||
        p.classList.contains(`lang-${code}`) ||
        (p.getAttribute("lang") || "").toLowerCase().startsWith(code)
    );

  const detectInitialPane = (): HTMLElement => {
    if (enRadio?.checked) return paneForLang("en") || panes[0];
    if (zhRadio?.checked) return paneForLang("zh") || panes[0];
    const hash = window.location.hash;
    if (hash && hash.length > 1) {
      const target = document.getElementById(hash.slice(1));
      const owner = target?.closest<HTMLElement>(".lang-pane");
      if (owner && panes.includes(owner)) return owner;
    }
    const visible = panes.find(
      (p) => !p.hidden && window.getComputedStyle(p).display !== "none"
    );
    return visible || panes[0];
  };

  let activePane = detectInitialPane();
  let syncingPanes = false;

  const syncDomForActivePane = (pane: HTMLElement): void => {
    syncingPanes = true;
    for (const p of panes) p.hidden = p !== pane;
    const isEn =
      pane.dataset.lang === "en" ||
      pane.classList.contains("lang-en") ||
      (pane.getAttribute("lang") || "").toLowerCase().startsWith("en");
    if (zhRadio) zhRadio.checked = !isEn;
    if (enRadio) enRadio.checked = isEn;
    document.documentElement.lang =
      pane.getAttribute("lang") || (isEn ? "en" : "zh-CN");
    if (pane.dataset.title) document.title = pane.dataset.title;
    syncingPanes = false;
  };

  const switchToPane = (nextPane: HTMLElement, targetEl?: HTMLElement): void => {
    if (nextPane !== activePane) {
      const snap = targetEl
        ? null
        : captureVisibleAnchor(activePane, mast.getMastHeight());
      paneControllers.get(activePane)?.deactivate();
      activePane = nextPane;
      syncDomForActivePane(activePane);
      mast.syncLang();
      paneControllers.get(activePane)?.activate(snap);
    }
    if (targetEl) {
      paneControllers.get(activePane)?.jumpToElement(targetEl, true);
    }
  };

  syncDomForActivePane(activePane);
  mast.syncLang();

  for (const pane of panes) {
    const ctrl = initReaderPane(
      pane,
      mast,
      () => pane === activePane,
      (target) => {
        const owner = target.closest<HTMLElement>(".lang-pane");
        if (owner && panes.includes(owner)) switchToPane(owner, target);
      }
    );
    paneControllers.set(pane, ctrl);
  }

  const onRadioChange = (): void => {
    if (syncingPanes) return;
    const next = enRadio?.checked
      ? paneForLang("en")
      : zhRadio?.checked
        ? paneForLang("zh")
        : undefined;
    if (next) switchToPane(next);
  };
  zhRadio?.addEventListener("change", onRadioChange);
  enRadio?.addEventListener("change", onRadioChange);

  document.addEventListener("click", (e: MouseEvent) => {
    const label = (e.target as Element | null)?.closest<HTMLLabelElement>(
      'label[for="language-zh"], label[for="en-language"]'
    );
    if (!label) return;
    const nextPane =
      label.htmlFor === "en-language" ? paneForLang("en") : paneForLang("zh");
    if (!nextPane) return;
    e.preventDefault();
    switchToPane(nextPane);
  });

  window.addEventListener("hashchange", () => {
    const hash = window.location.hash;
    if (!hash || hash.length < 2) return;
    const target = document.getElementById(hash.slice(1));
    const owner = target?.closest<HTMLElement>(".lang-pane");
    if (owner && panes.includes(owner) && owner !== activePane) {
      switchToPane(owner, target || undefined);
    }
  });

  if (typeof MutationObserver !== "undefined") {
    const mo = new MutationObserver(() => {
      if (syncingPanes) return;
      const visible = panes.find((p) => !p.hidden);
      if (visible && visible !== activePane) switchToPane(visible);
    });
    for (const p of panes) {
      mo.observe(p, { attributes: true, attributeFilter: ["hidden"] });
    }
  }

  bindWindowLifecycle(() => paneControllers.get(activePane));
  paneControllers.get(activePane)?.activate();
}

initReader();
