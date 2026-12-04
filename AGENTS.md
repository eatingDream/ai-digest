# AGENTS.md

Guidance for AI coding agents working in `ai-digest` (Rust binary + `web/` TS/CSS editorial frontend; humans: [README.md](README.md), runtime/config reference: [docs/ai-guide.md](docs/ai-guide.md), agent skill: [skills/ai-digest/SKILL.md](skills/ai-digest/SKILL.md)).

## Setup, Test & Lint Gates (run before every PR)

```sh
# Frontend (Node 24+) — always commit rebuilt web/dist/ when editing web/src/
npm --prefix web ci
npm --prefix web run typecheck
npm --prefix web run build && git diff --exit-code web/dist/
npm --prefix web test

# Rust (1.88+)
AI_DIGEST_REQUIRE_WEB_DIST=1 cargo fmt --check
AI_DIGEST_REQUIRE_WEB_DIST=1 cargo clippy --all-targets -- -D warnings
AI_DIGEST_REQUIRE_WEB_DIST=1 cargo test --locked

# Release hygiene & sanitization guard
RUSTFLAGS="--remap-path-prefix=$HOME=/build --remap-path-prefix=$PWD=/src" \
  AI_DIGEST_REQUIRE_WEB_DIST=1 cargo build --release --locked
scripts/check_sanitized.sh
```

Local offline demo build: `./target/release/ai-digest publish --demo --out dist/` (set `DIGEST_DEMO_PASSWORD=demo` for encrypted mode).

## Conventions & Non-Obvious Invariants

- **Time & naming**: Natural-day windows are half-open `[P 00:00, P+1 00:00)` in `DIGEST_TZ` (default UTC). Files: `digest-YYYY-MM-DD.md`, `weekly-YYYY-MM-DD_MM-DD.md`; issue IDs: `daily/YYYY-MM-DD`, `weekly/YYYY-MM-DD_MM-DD`. Follow `prompts/<en|zh-CN>/{papers,daily,weekly}.md` and `examples/sample-digest.en.md` for curation/Markdown contracts; use CLI helpers (`ai-digest ledger`, `cand`, `page`) instead of loading `ledger.json`, `candidates.jsonl`, or full web pages into context.
- **i18n & CLI**: Route all user-facing strings through `src/i18n.rs` (`en` + `zh-CN`), keep `.zh-CN.md` doc twins idiomatic, keep `--help` pure English, non-interactive by default, stderr + exit `1`/`2` on errors, `--json` for summaries.
- **Releases**: Release Please manages `Cargo.toml`, `Cargo.lock`, `web/package*.json`, and `CHANGELOG.md` from Conventional Commit PR titles — do not edit versions in normal PRs.
- **Secrets & live deploys**: Never commit secrets, tokens, passwords, salts, personal URLs/handles, `site/CONFIG`, `ledger.json`, `/dist/`, `site/public/*`, or `runs/`. Use synthetic data (`example.com`) in examples/tests. Run live `ai-digest publish` deploys, `--rotate-password`, or `--remove` only when explicitly requested (`--demo` and `--prepare-only` are always safe). X/Twitter access is strictly read-only.
- **Public GEO vs. Encrypted mode**: Public deploys (`ENCRYPT=0`) must verify HTTP `200`, HTML + `.md` mirrors (`Accept: text/markdown`) on `/` (and `/zh/` when companion `*.en.md` exists), `x-edge-cache: HIT`, and IndexNow when configured. Keep separate single-lang pages under `/zh/` and `/en/` for companion `*.en.md` files (`ai-digest render --md-en` for standalone bilingual HTML). When `ENCRYPT=1`, never emit public GEO artifacts or alter `PBKDF2-SHA256` (600,000 iters) / `AES-256-GCM` / gzip `v:2` parameters or unlock DOM IDs (`pw`, `rm`, `c`) without updating both `src/crypto/`/`src/verify.rs` and `web/src/ts/{unlock,verify_decrypt}.ts` + tests.
