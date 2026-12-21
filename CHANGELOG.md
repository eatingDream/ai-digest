# Changelog

All notable changes to this project are documented here.
The project uses [Semantic Versioning](https://semver.org/) and updates this file automatically via [Release Please](https://github.com/googleapis/release-please) from Conventional Commits.

## [1.6.5](https://github.com/eatingDream/ai-digest/compare/v1.6.4...v1.6.5) (2026-12-21)


### Documentation

* update open source count from ~155 to 200+ ([#119](https://github.com/eatingDream/ai-digest/issues/119)) ([9c992a3](https://github.com/eatingDream/ai-digest/commit/9c992a3dbeefc58fc143234530f8120804cd4d22))

## [1.6.4](https://github.com/eatingDream/ai-digest/compare/v1.6.3...v1.6.4) (2026-12-15)


### Bug Fixes

* **publish:** wait for pages edge propagation before live verify ([#111](https://github.com/eatingDream/ai-digest/issues/111)) ([43ba9f9](https://github.com/eatingDream/ai-digest/commit/43ba9f9339e4817bf452b4c3ac8517bed76d8685))

## [1.6.3](https://github.com/eatingDream/ai-digest/compare/v1.6.2...v1.6.3) (2026-12-07)


### Bug Fixes

* **edge:** namespace caches.default keys by site content hash ([#107](https://github.com/eatingDream/ai-digest/issues/107)) ([2fa67cd](https://github.com/eatingDream/ai-digest/commit/2fa67cd3b7bb440c3a62f88c3e4e6fdab9eeae28))

## [1.6.2](https://github.com/eatingDream/ai-digest/compare/v1.6.1...v1.6.2) (2026-12-07)


### Bug Fixes

* **geo:** strip Vary Accept from static sitemap, feed, and discovery headers ([#105](https://github.com/eatingDream/ai-digest/issues/105)) ([395df43](https://github.com/eatingDream/ai-digest/commit/395df43b5d523ba8f613775cb23851d146e980cd))

## [1.6.1](https://github.com/eatingDream/ai-digest/compare/v1.6.0...v1.6.1) (2026-12-07)


### Bug Fixes

* **web:** flush TOC to top and sync scroll-spy on scroll-to-top ([#103](https://github.com/eatingDream/ai-digest/issues/103)) ([d4226be](https://github.com/eatingDream/ai-digest/commit/d4226bebab1bcd4d008543ce617dc434f0dc2342))

## [1.6.0](https://github.com/eatingDream/ai-digest/compare/v1.5.4...v1.6.0) (2026-12-07)


### Features

* **fetch:** fix broken/silent sources and expand registry to 204 enabled sources ([#101](https://github.com/eatingDream/ai-digest/issues/101)) ([3a998b8](https://github.com/eatingDream/ai-digest/commit/3a998b8f6975760709cb0fd8f4cb4cc54672065f))

## [1.5.4](https://github.com/eatingDream/ai-digest/compare/v1.5.3...v1.5.4) (2026-12-07)


### Bug Fixes

* **fetch,verify,privacy:** restore arXiv/RSS recall, parallelize live verify, and narrow token regex ([#99](https://github.com/eatingDream/ai-digest/issues/99)) ([4bc8160](https://github.com/eatingDream/ai-digest/commit/4bc8160e7e1d742f1e5741e0685de3c8e295df6a))

## [1.5.3](https://github.com/eatingDream/ai-digest/compare/v1.5.2...v1.5.3) (2026-12-04)


### Documentation

* prune restated repo map and pipeline boilerplate from AGENTS.md ([#97](https://github.com/eatingDream/ai-digest/issues/97)) ([173c5c8](https://github.com/eatingDream/ai-digest/commit/173c5c82d6d9e99ce9db15fcba3103be4ebe1f7f))

## [1.5.2](https://github.com/eatingDream/ai-digest/compare/v1.5.1...v1.5.2) (2026-12-03)


### Bug Fixes

* **web:** flush TOC to bottom and handle hover/zoom scroll-spy edge cases ([#94](https://github.com/eatingDream/ai-digest/issues/94)) ([e8d34b5](https://github.com/eatingDream/ai-digest/commit/e8d34b5d69e335ca1df16229f1cd624644268ecf))

## [1.5.1](https://github.com/eatingDream/ai-digest/compare/v1.5.0...v1.5.1) (2026-12-03)


### Bug Fixes

* **geo:** return 200 noindex on empty GET /.well-known/search and drop SearchAction ([#92](https://github.com/eatingDream/ai-digest/issues/92)) ([755ff36](https://github.com/eatingDream/ai-digest/commit/755ff362835749d92246eef0221ecc4bb082eba9))

## [1.5.0](https://github.com/eatingDream/ai-digest/compare/v1.4.5...v1.5.0) (2026-12-03)


### Features

* **publish:** dependency-aware DigestIR incremental engine and reader UI fixes ([#90](https://github.com/eatingDream/ai-digest/issues/90)) ([c9e82b8](https://github.com/eatingDream/ai-digest/commit/c9e82b8200894e8c50e38f02ae7f7f970c94826e))

## [1.4.5](https://github.com/eatingDream/ai-digest/compare/v1.4.4...v1.4.5) (2026-12-02)


### Documentation

* **agents:** document public Cloudflare Pages deploy verification steps ([#88](https://github.com/eatingDream/ai-digest/issues/88)) ([ef2aec7](https://github.com/eatingDream/ai-digest/commit/ef2aec79031d90e84b07789376aa7ddab7ffa227))

## [1.4.4](https://github.com/eatingDream/ai-digest/compare/v1.4.3...v1.4.4) (2026-11-30)


### Bug Fixes

* **fetch:** update deepseek_news URL from 404 /news/news1 to /updates/ ([#83](https://github.com/eatingDream/ai-digest/issues/83)) ([2597b8f](https://github.com/eatingDream/ai-digest/commit/2597b8f4ace79fe37ee70e825a4c773fd9f1fe79))

## [1.4.3](https://github.com/eatingDream/ai-digest/compare/v1.4.2...v1.4.3) (2026-11-29)


### Bug Fixes

* **seo:** version /favicon.svg href and redirect /favicon.ico to bust browser cache ([#81](https://github.com/eatingDream/ai-digest/issues/81)) ([34bd8a5](https://github.com/eatingDream/ai-digest/commit/34bd8a58c2b3fc6ed2d32ad1ac15cd71566191e4))

## [1.4.2](https://github.com/eatingDream/ai-digest/compare/v1.4.1...v1.4.2) (2026-11-29)


### Bug Fixes

* **security,geo:** redact IndexNow errors/keys, filter all Reddit subdomains, and tune CodeRabbit config ([#79](https://github.com/eatingDream/ai-digest/issues/79)) ([0f0387b](https://github.com/eatingDream/ai-digest/commit/0f0387b53030d2873532736f515ae7758889ce8b))

## [1.4.1](https://github.com/eatingDream/ai-digest/compare/v1.4.0...v1.4.1) (2026-11-28)


### Performance Improvements

* **edge:** cache HTML/Markdown in caches.default and exclude static assets ([#77](https://github.com/eatingDream/ai-digest/issues/77)) ([086f5af](https://github.com/eatingDream/ai-digest/commit/086f5af5fcb542203a56deef292bcd68e4ac610b))

## [1.4.0](https://github.com/eatingDream/ai-digest/compare/v1.3.0...v1.4.0) (2026-11-28)


### Features

* **geo:** overhaul SEO titles, sitemap freshness, IndexNow, and compact nav UI ([#75](https://github.com/eatingDream/ai-digest/issues/75)) ([c6ec6f0](https://github.com/eatingDream/ai-digest/commit/c6ec6f089e88abb528966b3f29cf1f45791fe5f7))

## [1.3.0](https://github.com/eatingDream/ai-digest/compare/v1.2.0...v1.3.0) (2026-11-28)


### Features

* align UI with shared Lucid Indigo ui-theme.json config ([#73](https://github.com/eatingDream/ai-digest/issues/73)) ([bc9cf03](https://github.com/eatingDream/ai-digest/commit/bc9cf033bc8e77b34bba1880f8d8f5ce5eb07544))

## [1.2.0](https://github.com/eatingDream/ai-digest/compare/v1.1.1...v1.2.0) (2026-11-27)


### Features

* add Level 5 GEO, technical SEO, refreshed screenshots, and strict TS build ([#70](https://github.com/eatingDream/ai-digest/issues/70)) ([ba9d8d2](https://github.com/eatingDream/ai-digest/commit/ba9d8d2b63318c0f5eead6c851a05fd0d5441a1a))

## [1.1.1](https://github.com/eatingDream/ai-digest/compare/v1.1.0...v1.1.1) (2026-11-27)


### Bug Fixes

* refine AI Digest broadsheet UX, editorial lead, and 3-tier font scaling ([#68](https://github.com/eatingDream/ai-digest/issues/68)) ([2690c27](https://github.com/eatingDream/ai-digest/commit/2690c274cea4383fe28c39033c92f1f8b93cc145))

## [1.1.0](https://github.com/eatingDream/ai-digest/compare/v1.0.2...v1.1.0) (2026-11-27)


### Features

* upgrade AI Digest UX, multi-source citations, and injection/link-hijack hardening ([#65](https://github.com/eatingDream/ai-digest/issues/65)) ([abb91cd](https://github.com/eatingDream/ai-digest/commit/abb91cd2276b1d05a6f1fb3be9d756e5f2f27100))

## [1.0.2](https://github.com/eatingDream/ai-digest/compare/v1.0.1...v1.0.2) (2026-11-26)


### Bug Fixes

* editorial TOC rail, calm story stream, accessibility, and CI sanitization ([#63](https://github.com/eatingDream/ai-digest/issues/63)) ([21f3abf](https://github.com/eatingDream/ai-digest/commit/21f3abfc0e847b18ce85120b07d8b276bed3e38b))

## [1.0.1](https://github.com/eatingDream/ai-digest/compare/v1.0.0...v1.0.1) (2026-11-26)


### Bug Fixes

* overhaul reader width, unified typography, search bar, always-expanded TOC, and anchor-locked language switching ([#61](https://github.com/eatingDream/ai-digest/issues/61)) ([396b1a3](https://github.com/eatingDream/ai-digest/commit/396b1a3b6d2f8e10feaf9a766d3bc1661962278c))

## [1.0.0](https://github.com/eatingDream/ai-digest/compare/v0.9.0...v1.0.0) (2026-11-26)


### ⚠ BREAKING CHANGES

* Replaces Python + JS scripts with a single self-contained Rust binary (`ai-digest`) and TypeScript/CSS Opus v2 frontend while keeping full CLI, crypto, GEO Level 5/5, and Cloudflare Pages parity.

### Features

* migrate ai-digest to Rust + TypeScript with Opus v2 editorial UI ([#40](https://github.com/eatingDream/ai-digest/issues/40)) ([474b5d5](https://github.com/eatingDream/ai-digest/commit/474b5d5fb25fde10aae5e7e902f6c2310aa8b5e9))

## [0.9.0](https://github.com/eatingDream/ai-digest/compare/v0.8.1...v0.9.0) (2026-11-26)


### Features

* **ai:** add portable Agent Skill, llms.txt, and AI integration guide ([#39](https://github.com/eatingDream/ai-digest/issues/39)) ([fcaff2d](https://github.com/eatingDream/ai-digest/commit/fcaff2d15cc25599fa730ef7adef0883e1d30a05))
* **geo:** add public GEO, Markdown negotiation, and Search for Agents ([#37](https://github.com/eatingDream/ai-digest/issues/37)) ([62065ae](https://github.com/eatingDream/ai-digest/commit/62065ae402e657ab5acb5d04db4fe4245d176090))

## [0.8.1](https://github.com/eatingDream/ai-digest/compare/v0.8.0...v0.8.1) (2026-11-26)


### Bug Fixes

* **arch:** decouple fetch helpers, crypto stage, and demo SiteContext ([#35](https://github.com/eatingDream/ai-digest/issues/35)) ([9cb990b](https://github.com/eatingDream/ai-digest/commit/9cb990be709dcb4141ecc1fe2ad5632dee749718))

## [0.8.0](https://github.com/eatingDream/ai-digest/compare/v0.7.0...v0.8.0) (2026-11-25)


### Features

* collapsible TopBar search, atomic deduplicated tags, refreshed README, and safe X recall guide ([#33](https://github.com/eatingDream/ai-digest/issues/33)) ([89e898c](https://github.com/eatingDream/ai-digest/commit/89e898c60b7532aa6f9d22474a31e2110609a725))

## [0.7.0](https://github.com/eatingDream/ai-digest/compare/v0.6.0...v0.7.0) (2026-11-25)


### Features

* harden public site security (hash-locked CSP, XSS/privacy defenses) and add AI Digest favicon & home brand ([#32](https://github.com/eatingDream/ai-digest/issues/32)) ([540c254](https://github.com/eatingDream/ai-digest/commit/540c254f63fb2f69a04f81bfeccad4a7bd889f34))


### Documentation

* refresh READMEs, architecture diagrams, agent guide, and prompts for public default ([#30](https://github.com/eatingDream/ai-digest/issues/30)) ([0b75d07](https://github.com/eatingDream/ai-digest/commit/0b75d0778e4fb4c7603ef54adbc6540940a22eb5))

## [0.6.0](https://github.com/eatingDream/ai-digest/compare/v0.5.2...v0.6.0) (2026-11-25)


### Features

* warm charcoal/terracotta palette, symmetric /zh/ & /en/ paths, and password-free public default ([#28](https://github.com/eatingDream/ai-digest/issues/28)) ([37f6169](https://github.com/eatingDream/ai-digest/commit/37f6169b044ac6fd43297fb9d66ab73978db6347))

## [0.5.2](https://github.com/eatingDream/ai-digest/compare/v0.5.1...v0.5.2) (2026-11-25)


### Bug Fixes

* **ui:** fix TOC fast-scroll tracking and flicker with live binary search ([#26](https://github.com/eatingDream/ai-digest/issues/26)) ([ebb8919](https://github.com/eatingDream/ai-digest/commit/ebb89193ae1d4690519011e142f76fd34af2cd71))

## [0.5.1](https://github.com/eatingDream/ai-digest/compare/v0.5.0...v0.5.1) (2026-11-25)


### Bug Fixes

* **ui:** make header full-width Zhihu-style, stop TOC squeeze, reveal on scroll-up or 3s idle ([#24](https://github.com/eatingDream/ai-digest/issues/24)) ([d9dea03](https://github.com/eatingDream/ai-digest/commit/d9dea0380eadf09c4211ac28bf2a1deecf859d8c))

## [0.5.0](https://github.com/eatingDream/ai-digest/compare/v0.4.1...v0.5.0) (2026-11-25)


### Features

* **ui:** add sticky auto-hide topbar, spring toggle buttons, and reader perf upgrades ([#22](https://github.com/eatingDream/ai-digest/issues/22)) ([d269f64](https://github.com/eatingDream/ai-digest/commit/d269f64ad45f4a546baa1e12bcccb69d0467cd36))

## [0.4.1](https://github.com/eatingDream/ai-digest/compare/v0.4.0...v0.4.1) (2026-11-25)


### Bug Fixes

* **publish:** serve latest routes as static encrypted pages without 302 redirect ([#20](https://github.com/eatingDream/ai-digest/issues/20)) ([106f039](https://github.com/eatingDream/ai-digest/commit/106f039888bbc9e57e75ec6e070b477ba8e99708))

## [0.4.0](https://github.com/eatingDream/ai-digest/compare/v0.3.0...v0.4.0) (2026-11-24)


### Features

* **publish:** generate static latest redirects for daily and weekly issues ([#16](https://github.com/eatingDream/ai-digest/issues/16)) ([baf6578](https://github.com/eatingDream/ai-digest/commit/baf6578880fd71db90f8192f2fe4e40d36b8e846))


### Documentation

* trim redundant README, sub-README, and contributor documentation ([#19](https://github.com/eatingDream/ai-digest/issues/19)) ([aa5326b](https://github.com/eatingDream/ai-digest/commit/aa5326b385c8290a1231df5cef3c57596af66825))

## [0.3.0](https://github.com/eatingDream/ai-digest/compare/v0.2.0...v0.3.0) (2026-11-24)


### Features

* add single-page bilingual rendering and full sidebar TOC titles ([#14](https://github.com/eatingDream/ai-digest/issues/14)) ([3ac3e09](https://github.com/eatingDream/ai-digest/commit/3ac3e095b758d9dc85ff5f3249677529145ab2b3))

## [0.2.0](https://github.com/eatingDream/ai-digest/compare/v0.1.1...v0.2.0) (2026-11-24)


### Features

* harden first-run config/ledger flows, reader UX, and bilingual site support ([#13](https://github.com/eatingDream/ai-digest/issues/13)) ([35f3951](https://github.com/eatingDream/ai-digest/commit/35f39518b9647b649c565b508892ad14c06bb7a8))


### Bug Fixes

* **security:** harden HTML/URL sanitization, CSP headers, SSRF guard, and CI pinning ([#11](https://github.com/eatingDream/ai-digest/issues/11)) ([c15f559](https://github.com/eatingDream/ai-digest/commit/c15f55924c3bf88c49dcf577358ce9d65000c7d7))

## [0.1.1](https://github.com/eatingDream/ai-digest/compare/v0.1.0...v0.1.1) (2026-11-22)


### Bug Fixes

* **fetch:** harden helper CLIs (atomic ledger, weekly_late --chars, in-process page.py, i18n) ([#7](https://github.com/eatingDream/ai-digest/issues/7)) ([b33144e](https://github.com/eatingDream/ai-digest/commit/b33144ee013155a3c38748bd4b18b3eb4b30a245))
* **fetch:** replace undefined L() with tr() in paper_signals ([#3](https://github.com/eatingDream/ai-digest/issues/3)) ([16cc1e3](https://github.com/eatingDream/ai-digest/commit/16cc1e3e56fd047fde1dd6e856043d8aabfc9b2b))
* **render:** infer digest year dynamically, handle cross-year weeklies, drop dead code ([#5](https://github.com/eatingDream/ai-digest/issues/5)) ([2bff7d0](https://github.com/eatingDream/ai-digest/commit/2bff7d084e4a88ccd95708d5f3d5005d695f7803))
* restore Python 3.11 compatibility and add 3.11 CI check ([#2](https://github.com/eatingDream/ai-digest/issues/2)) ([12383ba](https://github.com/eatingDream/ai-digest/commit/12383ba6efa23ef390b64b044ae2b5e9b9b38a31))


### Performance Improvements

* **fetch:** thread-safe sessions and state, UTF-8 I/O, reuse --json, and source dedup ([#6](https://github.com/eatingDream/ai-digest/issues/6)) ([00782d2](https://github.com/eatingDream/ai-digest/commit/00782d29f42580d8671b3fd53a146f2f1bbd8c54))


### Code Refactoring

* **i18n:** fix cross-year zh-CN date range, add fetch keys, drop dead regex ([#4](https://github.com/eatingDream/ai-digest/issues/4)) ([158d619](https://github.com/eatingDream/ai-digest/commit/158d6192c8e30d94b1e55cc4f67fc08795328d29))
* **publish:** harden encryption cache, timezone, state restoration, dry-run --issue, and verify_decrypt ([#8](https://github.com/eatingDream/ai-digest/issues/8)) ([abe47aa](https://github.com/eatingDream/ai-digest/commit/abe47aa5d2d4dd86b1284887e48bb9ead7472578))


### Documentation

* formalize PR-based development and release workflow ([#1](https://github.com/eatingDream/ai-digest/issues/1)) ([f248423](https://github.com/eatingDream/ai-digest/commit/f2484237c546581825d5c419b70eda9aacc34af9))

## [0.1.0] - 2026-11-20

Initial release.

### Added
- Recall layer (`fetch/`): parallel fetch of ~150 sources, de-duplication, tagging, compact triage lists, a ledger of what was already pushed or seen, and helpers for the curation agent.
- Agent prompts for the papers prefilter, the daily and the weekly issue, each with a "Run contract" (inputs, outputs, done condition).
- `render_html.py`: Markdown to a self-contained HTML page with sidebar TOC, light/dark themes and a wide-screen layout.
- `publish.py`: navigation and index pages, privacy scan, client-side AES-256-GCM encryption (PBKDF2-SHA256, 600k iterations), incremental deploy to Cloudflare Pages, decrypt verification, password rotation.
- English and Simplified Chinese everywhere (`DIGEST_LANG=en|zh-CN`, `--lang`, `LANG` in `site/CONFIG`): prompts, fetch labels, page UI, dates, samples, docs and READMEs. English is the default.
- Bilingual demo site: `publish.py --demo` builds English (`/en/`) and Chinese (`/zh-CN/`) into one deploy, sharing a salt, with a language switch on the password page, the index and every issue. Demo builds show the public demo password on the unlock page (live pipeline unchanged).
- Agent-friendly tooling: `AGENTS.md` (and `CLAUDE.md`), `--help` with examples on every CLI, `--json` output on `render_html.py`, `fetch/fetch.py`, `fetch/ledger.py` and `fetch/check_cands.py`, `--version` on every CLI, clear exit codes.
- Community files: `CONTRIBUTING.md` (and a Chinese twin), `SECURITY.md` (private reporting via GitHub security advisories), issue templates and a pull request template.
- CI (tests, secret scan, sanitization guard), tagged releases and a demo-site workflow with optional Cloudflare Pages deploy.
