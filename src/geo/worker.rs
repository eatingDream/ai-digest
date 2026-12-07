use std::{
    collections::BTreeMap,
    fmt::Write,
    fs, io,
    path::{Path, PathBuf},
};

use anyhow::{bail, ensure, Context, Result};
use serde_json::json;
use sha2::{Digest as _, Sha256};

use super::{feed_sibling, site_origin, API_CATALOG_PATH, WORKER_SLOT};
use crate::{
    assets,
    model::{
        atomic_write_text, escape_json_for_script, files_under, is_protected_security_header,
        parse_header_removal_target, stage_write_text, SiteConfig, WorkerConfig,
    },
};

pub fn build_link_header_for(search: bool, feed: &str, alternate_md: &str) -> String {
    let json_feed = feed_sibling(feed, "feed.json");
    let mut header = format!(
        r#"</llms.txt>; rel="describedby"; type="text/markdown", <{alternate_md}>; rel="alternate"; type="text/markdown", </{API_CATALOG_PATH}>; rel="api-catalog"; type="application/linkset+json", </sitemap.xml>; rel="sitemap"; type="application/xml", <{feed}>; rel="alternate"; type="application/atom+xml", <{json_feed}>; rel="alternate"; type="application/feed+json""#
    );
    if search {
        header.push_str(r#", </.well-known/search>; rel="search"; type="text/markdown""#);
    }
    header
}

pub fn build_link_header(search: bool, feed: &str) -> String {
    build_link_header_for(search, feed, "/index.md")
}

pub fn render_geo_headers(signal: &str, link: &str) -> String {
    render_geo_headers_with_indexnow(signal, link, None)
}

const STATIC_GEO_HEADERS: &[(&str, &str, u32)] = &[
    ("/sitemap.xml", "application/xml; charset=utf-8", 3600),
    ("/feed.xml", "application/atom+xml; charset=utf-8", 1800),
    ("/zh/feed.xml", "application/atom+xml; charset=utf-8", 1800),
    ("/en/feed.xml", "application/atom+xml; charset=utf-8", 1800),
    ("/rss.xml", "application/rss+xml; charset=utf-8", 1800),
    ("/zh/rss.xml", "application/rss+xml; charset=utf-8", 1800),
    ("/en/rss.xml", "application/rss+xml; charset=utf-8", 1800),
    ("/feed.json", "application/feed+json; charset=utf-8", 1800),
    (
        "/zh/feed.json",
        "application/feed+json; charset=utf-8",
        1800,
    ),
    (
        "/en/feed.json",
        "application/feed+json; charset=utf-8",
        1800,
    ),
    ("/llms.txt", "text/plain; charset=utf-8", 1800),
    ("/llms-full.txt", "text/plain; charset=utf-8", 1800),
    (
        "/search-index.json",
        "application/json; charset=utf-8",
        1800,
    ),
    (
        "/.well-known/api-catalog",
        r#"application/linkset+json; profile="https://www.rfc-editor.org/info/rfc9727""#,
        3600,
    ),
    (
        "/.well-known/agent-skills/index.json",
        "application/json; charset=utf-8",
        3600,
    ),
    (
        "/.well-known/agent-skills/ai-digest-reader/SKILL.md",
        "text/markdown; charset=utf-8",
        3600,
    ),
];

pub fn render_geo_headers_with_indexnow(
    signal: &str,
    link: &str,
    indexnow_key: Option<&str>,
) -> String {
    let mut out = format!(
        "/*\n  Content-Signal: {signal}\n  Link: {link}\n  Vary: Accept\n/404.html\n  X-Robots-Tag: noindex, nofollow\n  Cache-Control: no-store\n/robots.txt\n  ! Vary\n  Cache-Control: public, max-age=3600\n"
    );
    for (path, kind, age) in STATIC_GEO_HEADERS {
        writeln!(
            out,
            "{path}\n  ! Vary\n  Content-Type: {kind}\n  Cache-Control: public, max-age={age}"
        )
        .unwrap();
    }
    writeln!(
        out,
        "/og-card.png\n  ! Vary\n  Content-Type: image/png\n  Cache-Control: public, max-age=86400"
    )
    .unwrap();
    if let Some(key) = indexnow_key.filter(|k| !k.is_empty()) {
        writeln!(
            out,
            "/{key}.txt\n  ! Vary\n  Content-Type: text/plain; charset=utf-8\n  Cache-Control: public, max-age=3600"
        )
        .unwrap();
    }
    out
}

pub fn render_pages_routes() -> String {
    render_pages_routes_with_indexnow(None)
}

pub fn render_pages_routes_with_indexnow(indexnow_key: Option<&str>) -> String {
    let mut exclude = vec![
        "/favicon.svg".to_owned(),
        "/assets/*".into(),
        "/og-card.png".into(),
        "/robots.txt".into(),
        "/sitemap.xml".into(),
        "/feed.xml".into(),
        "/zh/feed.xml".into(),
        "/en/feed.xml".into(),
        "/rss.xml".into(),
        "/zh/rss.xml".into(),
        "/en/rss.xml".into(),
        "/feed.json".into(),
        "/zh/feed.json".into(),
        "/en/feed.json".into(),
        "/llms.txt".into(),
        "/llms-full.txt".into(),
        "/search-index.json".into(),
        "/.well-known/api-catalog".into(),
        "/.well-known/agent-skills/*".into(),
    ];
    if let Some(key) = indexnow_key.filter(|k| !k.is_empty()) {
        exclude.push(format!("/{key}.txt"));
    }
    let data = json!({"version": 1, "include": ["/*"], "exclude": exclude});
    format!("{data:#}\n")
}

pub fn parse_headers(text: &str) -> (BTreeMap<String, String>, Vec<(String, String)>) {
    let mut globals = BTreeMap::new();
    let mut cache = Vec::new();
    let mut path = "";
    for line in text.lines() {
        let field = line.trim();
        if field.is_empty() || field.starts_with('#') {
            continue;
        }
        if line == line.trim_start() {
            path = field;
            continue;
        }
        if let Some((key, value)) = field.split_once(':') {
            if key.starts_with('!') {
                continue;
            }
            if path == "/*" {
                globals.insert(key.trim().into(), value.trim().into());
            } else if !path.is_empty() && key.trim().eq_ignore_ascii_case("cache-control") {
                cache.push((path.into(), value.trim().into()));
            }
        }
    }
    (globals, cache)
}

pub fn parse_redirects(text: &str) -> Vec<(String, String, u16)> {
    text.lines()
        .filter_map(|line| {
            let line = line.trim();
            if line.starts_with('#') {
                return None;
            }
            let mut parts = line.split_whitespace();
            let source = parts.next()?;
            let dest = parts.next()?;
            let status: u16 = parts.next().map_or(Some(302), |s| s.parse().ok())?;
            if !source.starts_with('/')
                || source.starts_with("//")
                || !dest.starts_with('/')
                || dest.starts_with("//")
                || dest.contains('\\')
                || !matches!(status, 301 | 302 | 307 | 308)
            {
                return None;
            }
            Some((source.into(), dest.into(), status))
        })
        .collect()
}

pub fn inject_worker_config(worker: &str, cfg: &WorkerConfig) -> Result<String> {
    ensure!(
        worker.matches(WORKER_SLOT).count() == 1,
        "embedded worker must have exactly one configuration placeholder"
    );
    let config = escape_json_for_script(&serde_json::to_string(cfg)?)
        .replace(WORKER_SLOT, "\\u005f_WORKER_CFG_JSON__");
    let out = worker.replacen(WORKER_SLOT, &config, 1);
    ensure!(
        !out.contains(WORKER_SLOT),
        "unreplaced worker configuration placeholder"
    );
    Ok(out)
}

pub fn render_pages_worker(cfg: &WorkerConfig) -> Result<String> {
    inject_worker_config(assets::WORKER_JS, cfg)
}

pub fn worker_enabled(config: &SiteConfig) -> bool {
    !config.encrypt && config.platform.eq_ignore_ascii_case("pages") && config.geo_worker
}

pub fn finalize_public_worker(public: &Path, config: &SiteConfig) -> Result<Option<PathBuf>> {
    finalize_public_worker_impl(public, config, false)
}

pub(crate) fn finalize_public_worker_staged(
    public: &Path,
    config: &SiteConfig,
) -> Result<Option<PathBuf>> {
    finalize_public_worker_impl(public, config, true)
}

fn finalize_public_worker_impl(
    public: &Path,
    config: &SiteConfig,
    staged: bool,
) -> Result<Option<PathBuf>> {
    let worker = public.join("_worker.js");
    let routes = public.join("_routes.json");
    if !worker_enabled(config) {
        remove_if_exists(&worker)?;
        remove_if_exists(&routes)?;
        return Ok(None);
    }
    let src = public_worker_source(public, config)?;
    let routes_src = render_pages_routes_with_indexnow(
        Some(config.indexnow_key.as_str()).filter(|k| !k.is_empty()),
    );
    if staged {
        stage_write_text(&worker, &src)?;
        stage_write_text(&routes, &routes_src)?;
    } else {
        atomic_write_text(&worker, &src)?;
        atomic_write_text(&routes, &routes_src)?;
    }
    Ok(Some(worker))
}

fn remove_if_exists(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

fn validate_worker_csp_headers(
    raw_headers: &str,
    global_headers: &BTreeMap<String, String>,
) -> Result<()> {
    let mut route = "";
    let mut global_csp_count = 0usize;
    for line in raw_headers.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if line == line.trim_start()
            && (line.starts_with('/')
                || line.starts_with("http://")
                || line.starts_with("https://"))
        {
            route = trimmed;
            continue;
        }
        if trimmed.starts_with('!') {
            if route == "/*" {
                bail!("global header removals cannot override finalized security headers");
            }
            let target = parse_header_removal_target(trimmed)
                .context("malformed header removal directive in _headers")?;
            ensure!(
                !is_protected_security_header(target, false),
                "route-level removal of security header is forbidden: {target}"
            );
            continue;
        }
        if let Some((key, _)) = trimmed.split_once(':') {
            let key = key.trim();
            if key.eq_ignore_ascii_case("Content-Security-Policy") {
                if route == "/*" {
                    global_csp_count += 1;
                } else {
                    bail!("route-level Content-Security-Policy overrides are forbidden");
                }
            } else if route != "/*" && is_protected_security_header(key, false) {
                bail!("route-level security header override is forbidden: {key}");
            }
        }
    }
    ensure!(
        global_csp_count == 1,
        "finalized hash-locked Content-Security-Policy is required for the worker"
    );
    let policy = global_headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("Content-Security-Policy"))
        .map(|(_, v)| v.as_str())
        .context("finalized hash-locked Content-Security-Policy is required for the worker")?;
    let mut directives = BTreeMap::<String, Vec<&str>>::new();
    for raw in policy.split(';') {
        let part = raw.trim();
        if part.is_empty() {
            continue;
        }
        let mut tokens = part.split_whitespace();
        let name = tokens
            .next()
            .context("empty CSP directive")?
            .to_ascii_lowercase();
        let values: Vec<&str> = tokens.collect();
        ensure!(
            directives.insert(name.clone(), values).is_none(),
            "duplicate CSP directive in worker headers: {name}"
        );
    }
    ensure!(
        !directives.contains_key("script-src-elem"),
        "unexpected CSP script-src-elem override"
    );
    for (name, want) in [
        ("default-src", &["'none'"][..]),
        ("script-src-attr", &["'none'"][..]),
        ("frame-ancestors", &["'none'"][..]),
        ("base-uri", &["'none'"][..]),
        ("form-action", &["'none'"][..]),
        ("object-src", &["'none'"][..]),
    ] {
        ensure!(
            directives.get(name).map(Vec::as_slice) == Some(want),
            "finalized hash-locked Content-Security-Policy is required for the worker"
        );
    }
    let script_src = directives
        .get("script-src")
        .context("finalized hash-locked Content-Security-Policy is required for the worker")?;
    ensure!(
        !script_src.is_empty()
            && (script_src.as_slice() == ["'none'"]
                || script_src.iter().all(|tok| {
                    tok.starts_with("'sha256-") && tok.ends_with('\'') && tok.len() > 10
                })),
        "finalized hash-locked Content-Security-Policy is required for the worker"
    );
    Ok(())
}

fn is_worker_cache_input(rel: &str) -> bool {
    matches!(rel, "_headers" | "_redirects") || rel.ends_with(".html") || rel.ends_with(".md")
}

fn compute_cache_version(public: &Path) -> Result<String> {
    let mut hasher = Sha256::new();
    for path in files_under(public)? {
        let rel = path
            .strip_prefix(public)
            .with_context(|| format!("path outside public root: {}", path.display()))?;
        let rel_str = rel.to_string_lossy().replace('\\', "/");
        if !is_worker_cache_input(&rel_str) {
            continue;
        }
        hasher.update(rel_str.as_bytes());
        hasher.update([0u8]);
        hasher.update(fs::read(&path)?);
        hasher.update([0u8]);
    }
    let digest = hasher.finalize();
    Ok(hex::encode(&digest[..8]))
}

pub(crate) fn public_worker_config(public: &Path, config: &SiteConfig) -> Result<WorkerConfig> {
    let header_path = public.join("_headers");
    let headers = fs::read_to_string(header_path)
        .context("finalize response headers before building the worker")?;
    let (global_headers, cache_rules) = parse_headers(&headers);
    validate_worker_csp_headers(&headers, &global_headers)?;
    let mut redirects = match fs::read_to_string(public.join("_redirects")) {
        Ok(s) => parse_redirects(&s),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Vec::new(),
        Err(e) => return Err(e.into()),
    };
    if !redirects.iter().any(|(src, _, _)| src == "/favicon.ico") {
        redirects.push(("/favicon.ico".into(), assets::FAVICON_HREF.clone(), 302));
    }
    let link_header = global_headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("Link"))
        .map(|(_, v)| v.clone())
        .unwrap_or_else(|| build_link_header(config.geo_search, "/feed.xml"));
    let cache_version = compute_cache_version(public)?;
    Ok(WorkerConfig {
        global_headers,
        cache_rules,
        redirects,
        origin: site_origin(&config.domain),
        content_signal: config.content_signal.clone(),
        link_header,
        search_enabled: config.geo_search,
        cache_version,
    })
}

pub(crate) fn public_worker_source(public: &Path, config: &SiteConfig) -> Result<String> {
    render_pages_worker(&public_worker_config(public, config)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_version_is_deterministic_ignores_worker_files_and_tracks_content() {
        let dir = tempfile::tempdir().unwrap();
        let public = dir.path();
        let headers = "/*\n  Content-Security-Policy: default-src 'none'; script-src 'none'; script-src-attr 'none'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'; object-src 'none'\n";
        fs::write(public.join("_headers"), headers).unwrap();
        fs::write(public.join("index.html"), "<html>v1</html>").unwrap();

        let cfg = SiteConfig::default();
        let v1 = public_worker_config(public, &cfg).unwrap().cache_version;
        assert_eq!(v1.len(), 16);
        assert!(v1.bytes().all(|b| b.is_ascii_hexdigit()));

        // Writing _worker.js and _routes.json must not perturb cache_version
        fs::write(public.join("_worker.js"), "// worker").unwrap();
        fs::write(public.join("_routes.json"), "{}").unwrap();
        let v1_after_worker = public_worker_config(public, &cfg).unwrap().cache_version;
        assert_eq!(v1, v1_after_worker);

        // Mutating published HTML must change cache_version
        fs::write(public.join("index.html"), "<html>v2</html>").unwrap();
        let v2 = public_worker_config(public, &cfg).unwrap().cache_version;
        assert_ne!(v1, v2);
    }
}
