use std::{
    collections::BTreeSet,
    env, fs, io,
    path::{Path, PathBuf},
    sync::LazyLock,
};

use anyhow::{anyhow, ensure, Context, Result};
use html5gum::Token;
use regex::{Regex, RegexBuilder};
use sha2::{Digest as _, Sha256};

use super::{
    check_envelope,
    csp::{attr, control_page, extract_envelope, html_files, normalize_lines},
    render_unlock_template, shell_lang, Envelope, UnlockOptions, ENVELOPE_SLOT,
};
use crate::{
    i18n::{self, Lang},
    model::{
        clean_text, files_under, html_escape as esc, html_tokens, parallel_try_map, validate_slug,
    },
};

pub const PRIVACY_PATTERNS: &[(&str, &str)] = &[
    (r"[\w.+-]+@[\w.-]+\.\w+", "email"),
    (r"我(在)?(X|Twitter).{0,20}(关注|收藏|书签)", "x-circle"),
    (r"(X|Twitter).{0,8}圈子", "x-circle"),
    (r"我关注的人", "x-circle"),
    (r"我的(关注|收藏|书签)", "x-circle"),
    (
        r"\bI (follow|bookmarked|saved)\b.{0,30}\b(on )?(X|Twitter)\b",
        "x-circle",
    ),
    (r"\b(people|accounts) I follow\b", "x-circle"),
    (
        r"\bmy (follows|bookmarks|likes|following list|X circle|Twitter circle)\b",
        "x-circle",
    ),
    (r"\b(your|my) (X|Twitter) (circle|following)\b", "x-circle"),
    (
        r"(?:/[U]sers/|/[h]ome/|C:\\[U]sers\\)[A-Za-z0-9._-]+",
        "local-path",
    ),
    (
        r"\b(?:ghp_[A-Za-z0-9]{20,}|github_pat_[A-Za-z0-9_]{20,}|AIza[0-9A-Za-z_-]{35}|AKIA[0-9A-Z]{16}|sk-(?:(?:proj|ant|live|test|svcacct|admin|org|none|or)-[A-Za-z0-9_-]{20,}|[A-Za-z0-9_]{20,}))\b",
        "token-secret",
    ),
    (r"-----BEGIN [A-Z ]*PRIVATE KEY-----", "private-key"),
];

pub fn iter_plain_files(plain: &Path) -> Result<Vec<PathBuf>> {
    Ok(files_under(plain)?)
}

fn is_scannable_non_html(rel: &Path, path: &Path) -> bool {
    rel.starts_with(".well-known")
        || path
            .extension()
            .is_some_and(|x| ["md", "txt", "xml", "json", "svg"].iter().any(|e| x == *e))
        || matches!(rel.to_str(), Some("_headers" | "_redirects" | "_worker.js"))
}

fn is_envelope_document(html: &str) -> bool {
    has_password_prompt(html) && extract_envelope(html).is_ok()
}

pub fn iter_unencrypted_public(public: &Path) -> Result<Vec<PathBuf>> {
    let mut paths = Vec::new();
    for path in files_under(public)? {
        let rel = path.strip_prefix(public)?;
        if path.extension().is_some_and(|x| x == "html") {
            let page = fs::read_to_string(&path)?;
            if !is_envelope_document(&page) {
                paths.push(path);
            }
        } else if is_scannable_non_html(rel, &path) {
            paths.push(path);
        }
    }
    Ok(paths)
}

fn iter_public_scannable(public: &Path) -> Result<Vec<PathBuf>> {
    let mut paths = Vec::new();
    for path in files_under(public)? {
        let rel = path.strip_prefix(public)?;
        if path
            .extension()
            .is_some_and(|x| x.eq_ignore_ascii_case("html"))
            || is_scannable_non_html(rel, &path)
        {
            paths.push(path);
        }
    }
    Ok(paths)
}

fn strip_envelope_script_body(html: &str) -> String {
    let normalized = normalize_lines(html);
    if !is_envelope_document(&normalized) {
        return normalized;
    }
    static CLOSE_SCRIPT: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)</script\s*>").unwrap());
    let bytes = normalized.as_bytes();
    let mut out = String::with_capacity(normalized.len());
    let mut i = 0;
    let mut stripped = false;
    while i < bytes.len() {
        if normalized[i..].starts_with("<!--") {
            if let Some(end) = normalized[i + 4..].find("-->") {
                let next = i + 4 + end + 3;
                out.push_str(&normalized[i..next]);
                i = next;
                continue;
            }
        }
        if !stripped && bytes[i] == b'<' {
            let rest = &normalized[i..];
            if rest
                .as_bytes()
                .get(..7)
                .is_some_and(|b| b.eq_ignore_ascii_case(b"<script"))
                && rest
                    .as_bytes()
                    .get(7)
                    .is_some_and(|b| b.is_ascii_whitespace() || *b == b'>')
            {
                if let Some(tag_end_rel) = rest.find('>') {
                    let open_tag = &rest[..=tag_end_rel];
                    let after_open = i + tag_end_rel + 1;
                    let is_env_tag = html_tokens(open_tag).next().is_some_and(|tok| {
                        if let Token::StartTag(tag) = tok {
                            let kind = String::from_utf8_lossy(attr(&tag, b"type"))
                                .trim()
                                .to_ascii_lowercase();
                            let external = tag.attributes.contains_key(b"src".as_slice());
                            tag.name.0 == b"script"
                                && !external
                                && kind == "application/json"
                                && attr(&tag, b"id") == b"c"
                        } else {
                            false
                        }
                    });
                    if is_env_tag {
                        if let Some(close) = CLOSE_SCRIPT.find(&normalized[after_open..]) {
                            let body = &normalized[after_open..after_open + close.start()];
                            if serde_json::from_str::<Envelope>(body)
                                .ok()
                                .is_some_and(|env| check_envelope(&env).is_ok())
                            {
                                out.push_str(open_tag);
                                out.push_str(
                                    &normalized
                                        [after_open + close.start()..after_open + close.end()],
                                );
                                i = after_open + close.end();
                                stripped = true;
                                continue;
                            }
                        }
                    }
                }
            }
        }
        let ch = normalized[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

static DEFAULT_PRIVACY_REGEXES: LazyLock<Vec<(Regex, &'static str)>> = LazyLock::new(|| {
    PRIVACY_PATTERNS
        .iter()
        .map(|&(p, label)| {
            let re = RegexBuilder::new(p)
                .case_insensitive(true)
                .dot_matches_new_line(true)
                .build()
                .expect("built-in privacy pattern");
            (re, label)
        })
        .collect()
});

pub(crate) struct PrivacyScanner {
    extra: Vec<(Regex, String)>,
    pub patterns_hash: String,
}

impl PrivacyScanner {
    pub fn load(site: &Path, override_file: Option<&Path>) -> Result<Self> {
        let default = site.join("privacy-patterns.txt");
        let path = override_file.unwrap_or(&default);
        let custom = match fs::read_to_string(path) {
            Ok(s) => s,
            Err(e) if e.kind() == io::ErrorKind::NotFound && override_file.is_none() => {
                String::new()
            }
            Err(e) => return Err(e).context("cannot read privacy patterns"),
        };
        let mut hasher = Sha256::new();
        for &(p, label) in PRIVACY_PATTERNS {
            hasher.update(p.as_bytes());
            hasher.update([0]);
            hasher.update(label.as_bytes());
            hasher.update([0]);
        }
        let mut extra = Vec::new();
        for line in custom
            .lines()
            .filter(|line| !line.trim().is_empty() && !line.trim_start().starts_with('#'))
        {
            let (pattern, label) = line.split_once('\t').unwrap_or((line, ""));
            let p = pattern.trim();
            let l = if label.trim().is_empty() {
                "custom"
            } else {
                label.trim()
            };
            hasher.update(p.as_bytes());
            hasher.update([0]);
            hasher.update(l.as_bytes());
            hasher.update([0]);
            let compiled = RegexBuilder::new(p)
                .case_insensitive(true)
                .dot_matches_new_line(true)
                .build()
                .map_err(|_| anyhow!("invalid privacy pattern ({l})"))?;
            extra.push((compiled, l.to_owned()));
        }
        Ok(Self {
            extra,
            patterns_hash: hex::encode(hasher.finalize()),
        })
    }

    pub fn load_from_env(site: &Path) -> Result<Self> {
        let configured = env::var_os("DIGEST_PRIVACY_PATTERNS_FILE")
            .filter(|s| !s.to_string_lossy().trim().is_empty())
            .map(PathBuf::from);
        Self::load(site, configured.as_deref())
    }

    fn check_slice(&self, text: &str) -> Result<()> {
        for (pattern, label) in DEFAULT_PRIVACY_REGEXES.iter() {
            ensure!(!pattern.is_match(text), "privacy scan failed ({label})");
        }
        for (pattern, label) in &self.extra {
            ensure!(!pattern.is_match(text), "privacy scan failed ({label})");
        }
        Ok(())
    }

    pub fn scan_text(&self, scannable: &str) -> Result<()> {
        fn norm(s: &str) -> std::borrow::Cow<'_, str> {
            if s.contains('\u{2011}') {
                std::borrow::Cow::Owned(s.replace('\u{2011}', "-"))
            } else {
                std::borrow::Cow::Borrowed(s)
            }
        }
        let raw_norm = norm(scannable);
        self.check_slice(&raw_norm)?;
        if scannable.contains('<') || scannable.contains('&') {
            let (visible, block_text) = visible_and_block_text(scannable);
            if visible != scannable {
                self.check_slice(&norm(&visible))?;
            }
            if block_text != visible && block_text != scannable {
                self.check_slice(&norm(&block_text))?;
            }
        }
        Ok(())
    }

    pub fn scan_file(&self, path: &Path, is_public: bool) -> Result<()> {
        let raw =
            fs::read_to_string(path).context("privacy scan could not read a UTF-8 output file")?;
        if is_public
            && path
                .extension()
                .is_some_and(|x| x.eq_ignore_ascii_case("html"))
        {
            let stripped = strip_envelope_script_body(&raw);
            self.scan_text(&stripped)
        } else {
            self.scan_text(&raw)
        }
    }

    pub fn scan_trees(
        &self,
        plain: &Path,
        public: &Path,
        skip_plain: Option<&BTreeSet<PathBuf>>,
        skip_public: Option<&BTreeSet<PathBuf>>,
    ) -> Result<()> {
        let mut targets = Vec::new();
        for path in iter_plain_files(plain)? {
            let rel = path.strip_prefix(plain)?;
            if skip_plain.is_none_or(|skip| !skip.contains(rel)) {
                targets.push((path, false));
            }
        }
        for path in iter_public_scannable(public)? {
            let rel = path.strip_prefix(public)?;
            if skip_public.is_none_or(|skip| !skip.contains(rel)) {
                targets.push((path, true));
            }
        }
        let _ = parallel_try_map(&targets, 4, |(path, is_public)| {
            self.scan_file(path, *is_public)
        })?;
        Ok(())
    }
}

pub fn privacy_scan(site: &Path, plain: &Path, public: &Path) -> Result<()> {
    let scanner = PrivacyScanner::load_from_env(site)?;
    scanner.scan_trees(plain, public, None, None)
}

pub fn privacy_scan_with_patterns(
    site: &Path,
    plain: &Path,
    public: &Path,
    override_file: Option<&Path>,
) -> Result<()> {
    let scanner = PrivacyScanner::load(site, override_file)?;
    scanner.scan_trees(plain, public, None, None)
}

fn visible_and_block_text(html: &str) -> (String, String) {
    let mut visible = String::with_capacity(html.len() / 2);
    let mut block = String::with_capacity(html.len() / 2);
    let mut skip = None;
    for token in html_tokens(html) {
        match token {
            Token::StartTag(tag)
                if skip.is_none()
                    && [b"script".as_slice(), b"style"].contains(&tag.name.0.as_slice()) =>
            {
                skip = Some(tag.name);
            }
            Token::EndTag(tag) if skip.as_ref() == Some(&tag.name) => skip = None,
            Token::String(s) if skip.is_none() => {
                let text = String::from_utf8_lossy(&s.0);
                visible.push_str(&text);
                block.push_str(&text);
            }
            Token::StartTag(tag)
                if skip.is_none()
                    && matches!(
                        tag.name.0.as_slice(),
                        b"article" | b"div" | b"p" | b"section" | b"li" | b"br"
                    ) =>
            {
                block.push('\n');
            }
            _ => {}
        }
    }
    (visible, block)
}

fn visible_text(html: &str) -> String {
    visible_and_block_text(html).0
}

pub fn assert_encrypted_shell(html: &str, lang: Lang) -> Result<()> {
    ensure!(
        !html.contains(ENVELOPE_SLOT),
        "unreplaced password template placeholder"
    );
    let envelope = extract_envelope(html)?;
    ensure!(!envelope.ct.is_empty(), "missing encrypted ciphertext");
    let visible = visible_text(html);
    for key in ["pw_title", "pw_label", "pw_open"] {
        ensure!(
            visible.contains(i18n::t(lang, key)),
            "missing visible password prompt ({key})"
        );
    }
    let mut has = [false; 3];
    for token in html_tokens(html) {
        let Token::StartTag(tag) = token else {
            continue;
        };
        match tag.name.0.as_slice() {
            b"input" => {
                has[0] |= attr(&tag, b"id") == b"pw"
                    && attr(&tag, b"type").eq_ignore_ascii_case(b"password");
                has[1] |= attr(&tag, b"id") == b"rm"
                    && attr(&tag, b"type").eq_ignore_ascii_case(b"checkbox");
            }
            b"meta" if attr(&tag, b"name").eq_ignore_ascii_case(b"robots") => {
                has[2] |= String::from_utf8_lossy(attr(&tag, b"content"))
                    .split(',')
                    .any(|val| val.trim().eq_ignore_ascii_case("noindex"));
            }
            _ => {}
        }
    }
    ensure!(
        has.into_iter().all(|value| value),
        "missing password inputs or noindex directive"
    );
    Ok(())
}

pub fn matches_shell_template(shell: &str, localized_template: &str) -> bool {
    let Some((before, after)) = localized_template.split_once(ENVELOPE_SLOT) else {
        return false;
    };
    if after.contains(ENVELOPE_SLOT) {
        return false;
    }
    let Some(envelope_json) = shell
        .strip_prefix(before)
        .and_then(|s| s.strip_suffix(after))
    else {
        return false;
    };
    serde_json::from_str::<Envelope>(envelope_json)
        .ok()
        .is_some_and(|env| check_envelope(&env).is_ok())
}

pub fn assert_no_plaintext_leak(
    plain: &str,
    wrapped: &str,
    trusted_shell: &str,
    lang: Lang,
) -> Result<()> {
    assert_encrypted_shell(wrapped, lang)?;
    static HEADINGS: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?is)<h[1-6]\b[^>]*>(.*?)</h[1-6]\s*>").unwrap());
    static SNIPPETS: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?is)<(?:p|li)\b[^>]*>(.*?)</(?:p|li)\s*>").unwrap());
    let shell_without_ct = strip_envelope_script_body(wrapped);
    let visible = clean_text(&visible_text(&shell_without_ct));
    let trusted = clean_text(&visible_text(trusted_shell));
    for m in HEADINGS.captures_iter(plain) {
        let snippet = clean_text(&visible_text(&m[1]));
        if snippet.chars().count() >= 8 && !trusted.contains(&snippet) {
            ensure!(
                !visible.contains(&snippet)
                    && !shell_without_ct.contains(&snippet)
                    && !shell_without_ct.contains(&esc(&snippet)),
                "plaintext heading leaked into encrypted shell"
            );
        }
    }
    for m in SNIPPETS.captures_iter(plain) {
        let snippet = clean_text(&visible_text(&m[1]));
        if snippet.chars().count() >= 16 && !trusted.contains(&snippet) {
            ensure!(
                !visible.contains(&snippet)
                    && !shell_without_ct.contains(&snippet)
                    && !shell_without_ct.contains(&esc(&snippet)),
                "plaintext content leaked into encrypted shell"
            );
        }
    }
    Ok(())
}

fn has_password_prompt(html: &str) -> bool {
    html_tokens(html).any(|token| {
        matches!(
            token,
            Token::StartTag(tag) if attr(&tag, b"id") == b"rm" || attr(&tag, b"id") == b"pw"
        )
    })
}

pub fn assert_public_matches_plain(plain: &Path, public: &Path) -> Result<usize> {
    assert_public_matches_plain_subset(plain, public, None)
}

pub(crate) fn assert_public_matches_plain_subset(
    plain: &Path,
    public: &Path,
    only: Option<&BTreeSet<PathBuf>>,
) -> Result<usize> {
    let pages = matching_pages(plain, public)?;
    for (source, dest, rel) in &pages {
        if only.is_some_and(|set| !set.contains(rel)) {
            continue;
        }
        let public_bytes = fs::read(dest)?;
        let html = std::str::from_utf8(&public_bytes)?;
        ensure!(
            !has_password_prompt(html) && !html.contains(ENVELOPE_SLOT),
            "password prompt in public plaintext"
        );
        ensure!(
            public_bytes == fs::read(source)?,
            "published HTML differs from plaintext"
        );
    }
    Ok(pages.len())
}

pub fn assert_public_is_encrypted(
    plain: &Path,
    public: &Path,
    slug: &str,
    lang: Lang,
) -> Result<usize> {
    assert_public_is_encrypted_with(plain, public, slug, |rel| {
        let lang = shell_lang(rel.strip_prefix(slug).unwrap_or(rel), lang);
        Ok(UnlockOptions {
            lang,
            ..UnlockOptions::default()
        })
    })
}

pub fn assert_public_is_encrypted_with<'a>(
    plain: &Path,
    public: &Path,
    slug: &str,
    options_for: impl Fn(&Path) -> Result<UnlockOptions<'a>>,
) -> Result<usize> {
    validate_slug(slug)?;
    let pages = matching_pages(plain, public)?;
    for (source, dest, rel) in &pages {
        let options = options_for(rel)?;
        let html = fs::read_to_string(dest)?;
        let trusted = render_unlock_template(options)?;
        assert_no_plaintext_leak(&fs::read_to_string(source)?, &html, &trusted, options.lang)?;
        ensure!(
            matches_shell_template(&html, &trusted),
            "encrypted shell does not match expected unlock template: {}",
            rel.display()
        );
    }
    Ok(pages.len())
}

pub(crate) fn matching_pages(
    plain: &Path,
    public: &Path,
) -> Result<Vec<(PathBuf, PathBuf, PathBuf)>> {
    let mut pages = Vec::new();
    for dest in html_files(public)? {
        let rel = dest.strip_prefix(public)?.to_owned();
        if control_page(&rel) {
            continue;
        }
        let source = plain.join(&rel);
        ensure!(
            source.is_file(),
            "published page is missing its plaintext source"
        );
        pages.push((source, dest, rel));
    }
    ensure!(!pages.is_empty(), "no published HTML to verify");
    for source in html_files(plain)? {
        let rel = source.strip_prefix(plain)?;
        ensure!(
            control_page(rel) || public.join(rel).is_file(),
            "plaintext source is missing its published page"
        );
    }
    Ok(pages)
}
