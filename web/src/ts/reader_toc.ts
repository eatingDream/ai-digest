import { computeTocScrollTarget, type SpyEntry } from "./reader_spy";

const TOC_ALL_KEY = "digest-toc-all";

export function readExpandAllPref(defaultAll: boolean): boolean {
  try {
    const v = sessionStorage.getItem(TOC_ALL_KEY);
    if (v === "1") return true;
    if (v === "0") return false;
  } catch {
    // Ignore storage restrictions.
  }
  return defaultAll;
}

export interface TocControllerOptions {
  readonly scope: Document | HTMLElement;
  readonly isActive: () => boolean;
  readonly paneIsZh: () => boolean;
}

export interface TocController {
  readonly tocEl: HTMLElement | null;
  readonly dockTopBtn: HTMLButtonElement | null;
  isSheetOpen(): boolean;
  closeSheet(restoreFocus?: boolean): void;
  resetActive(): void;
  setActiveEntry(entry: SpyEntry | null, expandIfClosed?: boolean): void;
  updateDockCountLabel(visibleCount: number): void;
  syncFromPref(): void;
}

export function initReaderToc(opts: TocControllerOptions): TocController {
  const { scope, isActive, paneIsZh } = opts;
  const root = document.documentElement;
  const mainEl = scope.querySelector<HTMLElement>("main.prose-col, main");
  const mastEl = scope.querySelector<HTMLElement>("header.mast");
  const filterDrawerEl = scope.querySelector<HTMLElement>(".filter-drawer");
  const tocEl = scope.querySelector<HTMLElement>("nav.toc-side");
  const dockEl = scope.querySelector<HTMLElement>("nav.dock");
  const dockTocBtn = scope.querySelector<HTMLButtonElement>("[data-sheet-open]");
  const dockNavEl = scope.querySelector<HTMLElement>("[data-dock-nav]");
  const dockTopBtn = scope.querySelector<HTMLButtonElement>("[data-scroll-top]");
  const scrimEl = scope.querySelector<HTMLElement>("[data-sheet-scrim]");
  const tocCloseBtn =
    tocEl?.querySelector<HTMLButtonElement>(".toc-close") ?? null;
  const expandAllBtn =
    tocEl?.querySelector<HTMLButtonElement>(".toc-expand-all") ?? null;
  const tsGroups = tocEl
    ? Array.from(tocEl.querySelectorAll<HTMLElement>(".ts-group"))
    : [];

  // Mirror prev/next links from nav.issue-nav.top into .dock-nav
  const topNav = scope.querySelector<HTMLElement>("nav.issue-nav.top");
  if (topNav && dockNavEl) {
    const prevEl = topNav.querySelector('a[rel="prev"], [data-nav="prev"]');
    const nextEl = topNav.querySelector('a[rel="next"], [data-nav="next"]');
    if (prevEl) dockNavEl.appendChild(prevEl.cloneNode(true));
    if (nextEl) dockNavEl.appendChild(nextEl.cloneNode(true));
  }

  let allExpanded = readExpandAllPref(true);
  let tocHovering = false;
  let sheetOpen = false;
  let activeId = "";
  let activeSecId = "";

  tocEl?.addEventListener("mouseenter", () => {
    tocHovering = true;
  });
  tocEl?.addEventListener("mouseleave", () => {
    tocHovering = false;
  });

  const syncExpandAllLabel = (): void => {
    if (!expandAllBtn) return;
    const anyOpen = tsGroups.some(
      (g) => !g.hidden && g.dataset.open !== "false"
    );
    allExpanded = anyOpen;
    if (paneIsZh()) {
      expandAllBtn.textContent = anyOpen
        ? "\u5168\u90e8\u6536\u8d77"
        : "\u5168\u90e8\u5c55\u5f00";
    } else {
      expandAllBtn.textContent = anyOpen ? "Collapse all" : "Expand all";
    }
    expandAllBtn.setAttribute("aria-pressed", anyOpen ? "true" : "false");
    expandAllBtn.setAttribute("aria-expanded", anyOpen ? "true" : "false");
  };

  const setGroupOpen = (group: HTMLElement, open: boolean): void => {
    const btn = group.querySelector<HTMLButtonElement>(".ts-sec");
    const panel =
      group.querySelector<HTMLElement>(".ts-panel") ??
      group.querySelector<HTMLElement>("ol.ts-items");
    group.dataset.open = open ? "true" : "false";
    if (btn) btn.setAttribute("aria-expanded", open ? "true" : "false");
    if (panel) {
      if (panel.classList.contains("ts-panel")) {
        (panel as HTMLElement & { inert: boolean }).inert = !open;
        panel.setAttribute("aria-hidden", open ? "false" : "true");
      } else {
        panel.hidden = !open;
      }
    }
  };

  const applyAllGroups = (open: boolean): void => {
    for (const grp of tsGroups) {
      setGroupOpen(grp, !grp.hidden && open);
    }
    syncExpandAllLabel();
  };

  applyAllGroups(allExpanded);

  expandAllBtn?.addEventListener("click", () => {
    const next = !allExpanded;
    try {
      sessionStorage.setItem(TOC_ALL_KEY, next ? "1" : "0");
    } catch {
      // Ignore storage restrictions.
    }
    applyAllGroups(next);
  });

  tocEl?.addEventListener("click", (e: MouseEvent) => {
    const secBtn = (e.target as Element | null)?.closest<HTMLButtonElement>(
      ".ts-sec"
    );
    if (!secBtn) return;
    const grp = secBtn.closest<HTMLElement>(".ts-group");
    if (!grp) return;
    const isOpen = secBtn.getAttribute("aria-expanded") === "true";
    setGroupOpen(grp, !isOpen);
    syncExpandAllLabel();
  });

  const setInert = (val: boolean): void => {
    for (const el of [mainEl, mastEl, filterDrawerEl, dockEl]) {
      if (!el) continue;
      if (el === filterDrawerEl && !val && el.hidden) {
        continue;
      }
      (el as HTMLElement & { inert: boolean }).inert = val;
    }
  };

  const closeSheet = (restoreFocus = true): void => {
    if (!sheetOpen || !tocEl) return;
    sheetOpen = false;
    tocEl.classList.remove("is-open");
    if (scrimEl) {
      scrimEl.classList.remove("is-open");
      scrimEl.hidden = true;
    }
    root.classList.remove("is-sheet-open");
    setInert(false);
    dockTocBtn?.setAttribute("aria-expanded", "false");
    if (restoreFocus) dockTocBtn?.focus();
  };

  const openSheet = (): void => {
    if (sheetOpen || !tocEl || !isActive()) return;
    sheetOpen = true;
    if (scrimEl) {
      scrimEl.hidden = false;
      void scrimEl.offsetWidth;
      scrimEl.classList.add("is-open");
    }
    tocEl.classList.add("is-open");
    root.classList.add("is-sheet-open");
    setInert(true);
    dockTocBtn?.setAttribute("aria-expanded", "true");
    const curLink = tocEl.querySelector<HTMLElement>("a.cur");
    const target =
      (curLink && !curLink.closest("[inert]") ? curLink : null) ||
      tocEl.querySelector<HTMLElement>(".ts-sec.cur") ||
      tocEl.querySelector<HTMLElement>(".ts-sec") ||
      tocCloseBtn;
    target?.focus();
  };

  dockTocBtn?.addEventListener("click", openSheet);
  tocCloseBtn?.addEventListener("click", () => closeSheet(true));
  scrimEl?.addEventListener("click", () => closeSheet(true));

  document.addEventListener("keydown", (e: KeyboardEvent) => {
    if (!sheetOpen || !tocEl || !isActive()) return;
    if (e.key === "Escape") {
      e.preventDefault();
      closeSheet(true);
      return;
    }
    if (e.key === "Tab") {
      const focusables = Array.from(
        tocEl.querySelectorAll<HTMLElement>(
          'a[href]:not([hidden]), button:not([disabled]):not([hidden]), [tabindex]:not([tabindex="-1"])'
        )
      ).filter((el) => el.offsetParent !== null && !el.closest("[inert]"));
      if (focusables.length === 0) return;
      const first = focusables[0];
      const last = focusables[focusables.length - 1];
      if (e.shiftKey && document.activeElement === first) {
        e.preventDefault();
        last.focus();
      } else if (!e.shiftKey && document.activeElement === last) {
        e.preventDefault();
        first.focus();
      }
    }
  });

  const keepTocRowVisible = (
    link: HTMLElement | null,
    secBtn: HTMLElement | null
  ): void => {
    if (!tocEl || sheetOpen || tocHovering) return;
    if (window.innerWidth < 1024) return;
    const row = link && !link.closest("[inert]") ? link : secBtn;
    if (!row) return;
    const h = tocEl.clientHeight;
    if (h <= 0) return;
    const stickyTop =
      tocEl.querySelector<HTMLElement>(".toc-top")?.offsetHeight ?? 0;
    const tocRect = tocEl.getBoundingClientRect();
    const rowRect = row.getBoundingClientRect();
    const rowTop = rowRect.top - tocRect.top + tocEl.scrollTop;
    const rowBottom = rowTop + rowRect.height;
    const nextTop = computeTocScrollTarget(
      tocEl.scrollTop,
      h,
      stickyTop,
      rowTop,
      rowBottom
    );
    if (nextTop !== null) {
      tocEl.scrollTop = nextTop;
    }
  };

  const updateDockCountLabel = (visibleCount: number): void => {
    if (!dockTocBtn) return;
    const labelSpan = dockTocBtn.querySelector<HTMLElement>("span");
    if (!labelSpan) return;
    const prefix = paneIsZh() ? "\u76ee\u5f55" : "Contents";
    labelSpan.textContent = `${prefix} \u00b7 ${visibleCount}`;
  };

  const setActiveEntry = (
    entry: SpyEntry | null,
    expandIfClosed = false
  ): void => {
    if (!entry) return;
    if (entry.id === activeId && entry.secId === activeSecId) return;
    activeId = entry.id;
    const secChanged = entry.secId !== activeSecId;
    activeSecId = entry.secId;

    if (!tocEl) return;
    tocEl.querySelector<HTMLElement>("a.cur")?.classList.remove("cur");
    const nextLink = tocEl.querySelector<HTMLElement>(
      `a[href="#${CSS.escape(entry.id)}"]`
    );
    if (nextLink) nextLink.classList.add("cur");

    const grp = activeSecId
      ? tocEl.querySelector<HTMLElement>(
          `.ts-group[data-sec="${CSS.escape(activeSecId)}"]`
        )
      : null;
    const secBtn = grp?.querySelector<HTMLElement>(".ts-sec") ?? null;

    if (secChanged) {
      tocEl.querySelector<HTMLElement>(".ts-sec.cur")?.classList.remove("cur");
      secBtn?.classList.add("cur");
    }
    if (expandIfClosed && grp && grp.dataset.open === "false") {
      setGroupOpen(grp, true);
      syncExpandAllLabel();
    }
    keepTocRowVisible(nextLink, secBtn);
  };

  return {
    tocEl,
    dockTopBtn,
    isSheetOpen: () => sheetOpen,
    closeSheet,
    resetActive() {
      activeId = "";
      activeSecId = "";
    },
    setActiveEntry,
    updateDockCountLabel,
    syncFromPref() {
      allExpanded = readExpandAllPref(true);
      applyAllGroups(allExpanded);
    },
  };
}
