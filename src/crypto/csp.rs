use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::{Path, PathBuf},
    sync::LazyLock,
};

use anyhow::{bail, ensure, Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use html5gum::Token;
use sha2::{Digest as _, Sha256};

use super::{
    check_envelope, localize_legacy_template, Envelope, UnlockOptions, EXECUTABLE_ASSETS,
    MAX_INLINE_JS_BYTES,
};
use crate::model::{
    atomic_write_text, files_under, html_tokens, is_protected_security_header,
    parse_header_removal_target, stage_write_text, SPECULATION_RULES_JSON,
};

const DATA_SCRIPT_TYPES: &[&[u8]] = &[
    b"application/json",
    b"application/ld+json",
    b"speculationrules",
];

// Trusted inline script hashes from previous v1.0.0 and v1.0.1 releases so incremental
// `publish --issue` / `--rebuild` upgrades succeed without forcing --rerender-all.
const KNOWN_PREVIOUS_RELEASE_HASHES: &[&str] = &[
    "'sha256-K8AMXq9YtQjRNhY29wqFrBeVSAmso/fUzqfuqELyxS0='",
    "'sha256-za2UDgPTC4kgNKKeVfbNEujaIgnNHJnzdVgff5jcG5o='",
    "'sha256-2d1HlyBoJ0RTWBo1V8cJq5gqndqRo/+j5jGqg+hN+Vk='",
    "'sha256-ULWcGE48zLdDVllI0EYBwq+iTR3kAcDbzv+3QVUarYQ='",
    "'sha256-2Ivlf0XJIcWpuKux6MsYqWgB57xkKsnxmYqoT9r6D4g='",
    "'sha256-aXNfRvBaL19OMemVpb9AUUGmEbb1BwKS6xDxb4Pb5HU='",
    "'sha256-9HqZwpsqf7FMp1SP40jMRJ6HOhL5ezGD/GcJa+n99Qw='",
    "'sha256-bAOgKqYwVOp7VK1g8OY7p0/ZwTM83IkvpUD6b66i2Qw='",
];

const COMPANION_HEADERS: &[(&str, &str)] = &[
    ("X-Content-Type-Options", "nosniff"),
    ("Referrer-Policy", "no-referrer"),
    ("X-Frame-Options", "DENY"),
    (
        "Strict-Transport-Security",
        "max-age=31536000; includeSubDomains",
    ),
    ("Cross-Origin-Opener-Policy", "same-origin"),
    ("Cross-Origin-Resource-Policy", "same-origin"),
    (
        "Permissions-Policy",
        "camera=(), microphone=(), geolocation=(), payment=(), usb=()",
    ),
];

pub(super) fn attr<'a>(tag: &'a html5gum::StartTag, name: &[u8]) -> &'a [u8] {
    tag.attributes
        .get(name)
        .map_or(b"", |value| value.0.as_slice())
}

#[derive(Debug)]
pub(super) struct Script {
    pub body: String,
    pub executable: bool,
    pub speculation_rules: bool,
    pub envelope: bool,
}

pub(super) fn scripts(html: &str) -> Result<Vec<Script>> {
    let mut out = Vec::new();
    let mut active: Option<Script> = None;
    for token in html_tokens(html) {
        match token {
            Token::StartTag(tag) if tag.name.0 == b"script" => {
                ensure!(active.is_none(), "nested script element");
                let kind = String::from_utf8_lossy(attr(&tag, b"type"))
                    .trim()
                    .to_ascii_lowercase();
                let external = tag.attributes.contains_key(b"src".as_slice());
                active = Some(Script {
                    body: String::new(),
                    executable: !external && !DATA_SCRIPT_TYPES.contains(&kind.as_bytes()),
                    speculation_rules: !external && kind == "speculationrules",
                    envelope: !external && kind == "application/json" && attr(&tag, b"id") == b"c",
                });
            }
            Token::String(s) => {
                if let Some(active) = &mut active {
                    active.body.push_str(std::str::from_utf8(&s.0)?);
                }
            }
            Token::EndTag(tag) if tag.name.0 == b"script" => {
                if let Some(script) = active.take() {
                    out.push(script);
                }
            }
            _ => {}
        }
    }
    ensure!(active.is_none(), "unclosed script element");
    Ok(out)
}

pub fn extract_envelope(html: &str) -> Result<Envelope> {
    let mut found = scripts(html)?.into_iter().filter(|script| script.envelope);
    let script = found.next().context("missing encrypted envelope")?;
    ensure!(found.next().is_none(), "duplicate encrypted envelope");
    ensure!(script.body.contains("\"ct\":"), "missing ciphertext");
    let envelope = serde_json::from_str(&script.body)?;
    check_envelope(&envelope)?;
    Ok(envelope)
}

pub(super) fn normalize_lines(s: &str) -> String {
    s.replace("\r\n", "\n").replace('\r', "\n")
}

pub fn script_hash(script: &str) -> String {
    format!(
        "'sha256-{}'",
        STANDARD.encode(Sha256::digest(normalize_lines(script).as_bytes()))
    )
}

pub(crate) fn speculation_rules_hash() -> &'static str {
    static HASH: LazyLock<String> = LazyLock::new(|| script_hash(SPECULATION_RULES_JSON));
    HASH.as_str()
}

#[derive(Clone, Debug)]
pub struct ScriptAllowlist {
    hashes: BTreeSet<String>,
}

impl Default for ScriptAllowlist {
    fn default() -> Self {
        let mut hashes: BTreeSet<String> =
            EXECUTABLE_ASSETS.iter().map(|s| script_hash(s)).collect();
        hashes.extend(
            KNOWN_PREVIOUS_RELEASE_HASHES
                .iter()
                .map(|h| (*h).to_owned()),
        );
        Self { hashes }
    }
}

impl ScriptAllowlist {
    pub fn contains_hash(&self, hash: &str) -> bool {
        self.hashes.contains(hash)
    }

    pub(crate) fn allow_legacy_hash(&mut self, hash: &str) {
        self.hashes.insert(hash.to_owned());
    }

    pub fn allow_legacy_scripts<'a>(&mut self, trusted_scripts: impl IntoIterator<Item = &'a str>) {
        self.hashes
            .extend(trusted_scripts.into_iter().map(script_hash));
    }

    pub fn allow_legacy_template(
        &mut self,
        trusted_template: &str,
        options: UnlockOptions<'_>,
    ) -> Result<()> {
        let localized = localize_legacy_template(trusted_template, options)?;
        let scripts = scripts(&localized)?;
        self.allow_legacy_scripts(
            scripts
                .iter()
                .filter(|s| s.executable)
                .map(|s| s.body.as_str()),
        );
        Ok(())
    }

    pub(crate) fn accepts_cached_hash(&self, hash: &str) -> bool {
        self.hashes.contains(hash) || hash == speculation_rules_hash()
    }
}

fn collect_csp_hashes_impl(
    html: &str,
    allowlist: &ScriptAllowlist,
    include_speculation_rules: bool,
) -> Result<Vec<String>> {
    let mut hashes = Vec::new();
    let mut inline_bytes = 0;
    for script in scripts(html)? {
        if script.executable {
            inline_bytes += script.body.len();
            let hash = script_hash(&script.body);
            ensure!(
                allowlist.hashes.contains(&hash),
                "unexpected executable inline script"
            );
            hashes.push(hash);
        } else if include_speculation_rules && script.speculation_rules {
            ensure!(
                normalize_lines(&script.body) == SPECULATION_RULES_JSON,
                "unexpected inline speculationrules script"
            );
            hashes.push(script_hash(&script.body));
        }
    }
    ensure!(
        inline_bytes <= MAX_INLINE_JS_BYTES,
        "inline JavaScript exceeds the 30 KiB page budget"
    );
    Ok(hashes)
}

pub fn collect_script_hashes(html: &str, allowlist: &ScriptAllowlist) -> Result<Vec<String>> {
    collect_csp_hashes_impl(html, allowlist, false)
}

/// Single-pass extraction and validation of BOTH executable inline scripts and
/// `speculationrules` scripts for a single HTML document.
pub(crate) fn collect_page_csp_hashes(
    html: &str,
    allowlist: &ScriptAllowlist,
) -> Result<Vec<String>> {
    collect_csp_hashes_impl(html, allowlist, true)
}

pub(super) fn html_files(root: &Path) -> Result<Vec<PathBuf>> {
    Ok(files_under(root)?
        .into_iter()
        .filter(|p| {
            p.extension()
                .is_some_and(|x| x.eq_ignore_ascii_case("html"))
        })
        .collect())
}

pub(super) fn control_page(relative: &Path) -> bool {
    relative == Path::new("404.html")
}

pub fn expected_security_headers(
    public: &Path,
    plain: &Path,
    public_indexable: bool,
    allowlist: &ScriptAllowlist,
) -> Result<BTreeMap<String, String>> {
    expected_security_headers_with_cache(public, plain, public_indexable, allowlist, None)
}

pub(crate) fn expected_security_headers_with_cache(
    public: &Path,
    plain: &Path,
    public_indexable: bool,
    allowlist: &ScriptAllowlist,
    cached_hashes: Option<&BTreeMap<PathBuf, Vec<String>>>,
) -> Result<BTreeMap<String, String>> {
    let mut hashes = BTreeSet::new();
    let mut seen_cached = BTreeSet::new();
    for (base, path) in html_files(plain)?
        .into_iter()
        .map(|p| (plain, p))
        .chain(html_files(public)?.into_iter().map(|p| (public, p)))
    {
        let rel = path.strip_prefix(base)?;
        if let Some(cache) = cached_hashes {
            if let Some(page_hashes) = cache.get(rel) {
                if page_hashes.iter().all(|h| allowlist.accepts_cached_hash(h)) {
                    if seen_cached.insert(rel.to_owned()) {
                        hashes.extend(page_hashes.iter().cloned());
                    }
                    continue;
                }
            }
        }
        let html = fs::read_to_string(&path)?;
        hashes.extend(collect_page_csp_hashes(&html, allowlist).with_context(|| {
            format!(
                "CSP validation failed for {}",
                path.file_name().unwrap_or_default().to_string_lossy()
            )
        })?);
    }
    let script_src = if hashes.is_empty() {
        "'none'".to_owned()
    } else {
        hashes.into_iter().collect::<Vec<_>>().join(" ")
    };
    let policy = format!(
        "default-src 'none'; script-src {script_src}; script-src-attr 'none'; style-src 'unsafe-inline'; img-src 'self'; font-src 'self'; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'; object-src 'none'; upgrade-insecure-requests"
    );
    let mut expected = BTreeMap::from([("Content-Security-Policy".to_owned(), policy)]);
    expected.extend(
        COMPANION_HEADERS
            .iter()
            .map(|(k, v)| ((*k).into(), (*v).into())),
    );
    if !public_indexable {
        expected.insert("X-Robots-Tag".into(), "noindex, nofollow".into());
    }
    Ok(expected)
}

fn parse_csp_directives(policy: &str) -> Result<BTreeMap<String, Vec<String>>> {
    let mut directives = BTreeMap::new();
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
        let values: Vec<String> = tokens.map(str::to_owned).collect();
        ensure!(
            directives.insert(name.clone(), values).is_none(),
            "duplicate CSP directive: {name}"
        );
    }
    ensure!(!directives.is_empty(), "empty Content-Security-Policy");
    Ok(directives)
}

pub fn assert_csp_policy_matches(actual: &str, expected: &str) -> Result<()> {
    let actual_dirs = parse_csp_directives(actual)?;
    let expected_dirs = parse_csp_directives(expected)?;
    ensure!(
        !actual_dirs.contains_key("script-src-elem"),
        "unexpected CSP script-src-elem override"
    );
    ensure!(
        actual_dirs.get("script-src-attr").map(Vec::as_slice) == Some(&["'none'".to_owned()][..]),
        "CSP must set script-src-attr 'none'"
    );
    ensure!(
        actual_dirs.len() == expected_dirs.len(),
        "CSP directive set does not match expected policy"
    );
    for (name, want) in &expected_dirs {
        let got = actual_dirs
            .get(name)
            .with_context(|| format!("missing CSP directive: {name}"))?;
        if name == "script-src" {
            let got_set: BTreeSet<&str> = got.iter().map(String::as_str).collect();
            let want_set: BTreeSet<&str> = want.iter().map(String::as_str).collect();
            ensure!(
                got.len() == got_set.len() && got_set == want_set,
                "CSP script-src does not match expected trusted hashes"
            );
        } else {
            ensure!(
                got == want,
                "CSP directive {name} does not match expected policy"
            );
        }
    }
    Ok(())
}

pub fn finalize_csp_headers(
    public: &Path,
    plain: &Path,
    public_indexable: bool,
    allowlist: &ScriptAllowlist,
) -> Result<BTreeMap<String, String>> {
    finalize_csp_headers_impl(public, plain, public_indexable, allowlist, None, false)
}

pub(crate) fn finalize_csp_headers_cached(
    public: &Path,
    plain: &Path,
    public_indexable: bool,
    allowlist: &ScriptAllowlist,
    cached_hashes: &BTreeMap<PathBuf, Vec<String>>,
) -> Result<BTreeMap<String, String>> {
    finalize_csp_headers_impl(
        public,
        plain,
        public_indexable,
        allowlist,
        Some(cached_hashes),
        true,
    )
}

pub(crate) fn is_header_route_line(line: &str) -> bool {
    line.trim_start() == line
        && (line.starts_with('/') || line.starts_with("http://") || line.starts_with("https://"))
}

pub(crate) fn validate_header_removal(route: &str, trimmed: &str, private: bool) -> Result<()> {
    if route == "/*" {
        bail!("global header removals cannot override finalized security headers");
    }
    let target = parse_header_removal_target(trimmed)
        .context("malformed header removal directive in _headers")?;
    ensure!(
        !is_protected_security_header(target, private),
        "route-level removal of security header is forbidden: {target}"
    );
    Ok(())
}

fn finalize_csp_headers_impl(
    public: &Path,
    plain: &Path,
    public_indexable: bool,
    allowlist: &ScriptAllowlist,
    cached_hashes: Option<&BTreeMap<PathBuf, Vec<String>>>,
    staged: bool,
) -> Result<BTreeMap<String, String>> {
    let mut new = expected_security_headers_with_cache(
        public,
        plain,
        public_indexable,
        allowlist,
        cached_hashes,
    )?;
    let path = public.join("_headers");
    let old = match fs::read_to_string(&path) {
        Ok(s) => s,
        Err(e) if e.kind() == io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e.into()),
    };
    let mut kept = String::new();
    let mut route = "";
    for line in old.lines() {
        let trimmed = line.trim();
        if is_header_route_line(line) {
            route = trimmed;
        }
        if trimmed == "/*" {
            continue;
        }
        if trimmed.starts_with('!') {
            validate_header_removal(route, trimmed, !public_indexable)?;
        } else if let Some((raw_key, value)) = trimmed.split_once(':') {
            let key = raw_key.trim();
            if route == "/*" {
                let owned = new.keys().any(|k| k.eq_ignore_ascii_case(key))
                    || is_protected_security_header(key, !public_indexable)
                    || key.eq_ignore_ascii_case("X-Robots-Tag");
                if owned {
                    continue;
                }
                new.insert(key.into(), value.trim().into());
                continue;
            }
            ensure!(
                !is_protected_security_header(key, !public_indexable),
                "route-level security header override is forbidden: {key}"
            );
        }
        kept.push_str(line);
        kept.push('\n');
    }
    let mut text = String::from("/*\n");
    for (key, value) in &new {
        text.push_str(&format!("  {key}: {value}\n"));
    }
    if !old.lines().any(|line| line.trim() == "/favicon.svg") {
        text.push_str("/favicon.svg\n  ! Vary\n  Cache-Control: public, max-age=86400\n");
    }
    text.push_str(&kept);
    if staged {
        stage_write_text(&path, &text)?;
    } else {
        atomic_write_text(&path, &text)?;
    }
    Ok(new)
}
