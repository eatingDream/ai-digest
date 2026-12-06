use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::{Path, PathBuf},
    sync::LazyLock,
    time::Duration,
};

use anyhow::{bail, ensure, Context, Result};
use chrono::{Datelike, NaiveDate};
use regex::{Captures, Regex};
use serde_json::Value;
use url::Url;

use crate::{
    assets, crypto,
    i18n::{self, Lang},
    model::{
        atomic_write_text, canon_url, files_under, full_width_len, is_wrapper_or_shortener_url,
        parallel_try_map, safe_external_url, sha256_hex, strip_tracking_params, CachedSourceIr,
        Digest, DigestPaths, ParsedIssue, SectionEntry,
    },
    net::SafeHttpClient,
    parser::{parse_digest_html_with_lang, parse_digest_md},
    render::{self, RenderOptions},
};

pub(super) const LEGACY_BOOT_HASH: &str = "'sha256-84CpxjSoM06t9mCBHfj7MlnH/uxdaToEDTPGW4QpEi8='";
pub(super) const LEGACY_READER_HASH: &str = "'sha256-hBeISf4iRY21t9nbA4l4YULbvvnn36MD3nxoyYRoDr4='";
pub(super) const LEGACY_LANG_HASH: &str = "'sha256-rJiHfTrNehhlqh8VOmATeR9fV0uSC01/Qy1M4jESr+s='";

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(super) struct IssueRef {
    pub kind: String,
    pub label: String,
    pub start: NaiveDate,
    pub end: NaiveDate,
}

impl IssueRef {
    pub fn parse(input: &str) -> Result<Self> {
        let input = input.trim().trim_matches('/');
        let input = input.strip_suffix(".html").unwrap_or(input);
        let (kind, label) = input
            .split_once('/')
            .context("expected daily/YYYY-MM-DD or weekly/YYYY-MM-DD_MM-DD")?;
        let (start, end) = match kind {
            "daily" => {
                let d = parse_daily_label(label)?;
                (d, d)
            }
            "weekly" => parse_weekly_label(label)?,
            _ => bail!("expected daily or weekly issue"),
        };
        Ok(Self {
            kind: kind.into(),
            label: label.into(),
            start,
            end,
        })
    }

    pub fn rel(&self) -> String {
        format!("{}/{}", self.kind, self.label)
    }
    pub fn file(&self) -> String {
        format!("{}.html", self.rel())
    }
    pub fn name(&self) -> String {
        format!("{}-{}", self.kind, self.label)
    }
    pub fn md_name(&self) -> String {
        let prefix = if self.kind == "daily" {
            "digest"
        } else {
            "weekly"
        };
        format!("{prefix}-{}.md", self.label)
    }
}

fn parse_daily_label(label: &str) -> Result<NaiveDate> {
    static DATE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^[0-9]{4}-[0-9]{2}-[0-9]{2}$").unwrap());
    ensure!(DATE.is_match(label), "daily date label must be YYYY-MM-DD");
    Ok(NaiveDate::parse_from_str(label, "%Y-%m-%d")?)
}

pub fn parse_weekly_label(label: &str) -> Result<(NaiveDate, NaiveDate)> {
    static SHORT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[0-9]{2}-[0-9]{2}$").unwrap());
    let (start, end) = label
        .split_once('_')
        .context("weekly date label must be YYYY-MM-DD_MM-DD")?;
    let start = parse_daily_label(start)?;
    let end = if SHORT.is_match(end) {
        let year = start.year() + i32::from(start.format("%m-%d").to_string().as_str() > end);
        parse_daily_label(&format!("{year:04}-{end}"))?
    } else {
        parse_daily_label(end)?
    };
    ensure!(start <= end, "weekly end precedes start");
    Ok((start, end))
}

pub fn discover_english_md(
    md: &Path,
    explicit: Option<&Path>,
    lang: Lang,
) -> Result<Option<PathBuf>> {
    if let Some(path) = explicit {
        ensure!(
            path.is_file(),
            "English markdown not found: {}",
            path.display()
        );
        return Ok(Some(path.to_owned()));
    }
    if lang == Lang::ZhCn {
        if let Some(stem) = md
            .file_stem()
            .and_then(|s| s.to_str())
            .filter(|s| !s.ends_with(".en"))
        {
            let companion = md.with_file_name(format!("{stem}.en.md"));
            if companion.is_file() {
                return Ok(Some(companion));
            }
        }
    }
    Ok(None)
}

fn extract_markdown_external_urls(text: &str) -> Vec<String> {
    use pulldown_cmark::{Event, Options, Parser, Tag};
    let mut urls = Vec::new();
    for event in Parser::new_ext(text, Options::empty()) {
        if let Event::Start(Tag::Link { dest_url, .. }) = event {
            let u = dest_url.trim();
            if u.contains(':') || u.starts_with("//") {
                urls.push(u.to_owned());
            }
        }
    }
    urls
}

fn load_grounded_urls(runs_dir: &Path, issue_label: &str) -> BTreeSet<String> {
    let mut grounded = BTreeSet::new();
    let run_dir = runs_dir.join(issue_label);
    if let Ok(text) = fs::read_to_string(run_dir.join("fetch/candidates.jsonl")) {
        for line in text.lines() {
            let Ok(v) = serde_json::from_str::<Value>(line) else {
                continue;
            };
            if let Some(u) = v.get("url").and_then(Value::as_str) {
                grounded.insert(canon_url(u));
            }
            if let Some(extra) = v.get("extra").and_then(Value::as_object) {
                for key in ["github", "project", "url"] {
                    if let Some(u) = extra.get(key).and_then(Value::as_str) {
                        grounded.insert(canon_url(u));
                    }
                }
            }
        }
    }
    if let Ok(text) = fs::read_to_string(run_dir.join("x-raw.md")) {
        static RAW_URL: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r#"https?://[^\s<>)"'`]+"#).unwrap());
        for m in RAW_URL.find_iter(&text) {
            grounded.insert(canon_url(m.as_str()));
        }
    }
    grounded
}

fn validate_external_url(
    raw: &str,
    item_num: &str,
    kind: &str,
    strict: bool,
) -> Result<Option<String>> {
    let Some(safe) = safe_external_url(raw) else {
        if strict {
            bail!("unsafe or non-HTTP(S) {kind} in item #{item_num}: {raw}");
        }
        return Ok(None);
    };
    if strict && is_wrapper_or_shortener_url(&safe) {
        bail!("redirect-wrapper/shortener {kind} rejected in item #{item_num}: {safe}");
    }
    Ok(Some(strip_tracking_params(&safe)))
}

pub(super) fn sanitize_and_validate_digest(
    digest: &mut Digest,
    lang: Lang,
    runs_dir: Option<&Path>,
    issue_label: Option<&str>,
    strict_urls: bool,
) -> Result<Vec<String>> {
    let mut external_urls = Vec::new();
    let mut seen_urls = BTreeSet::new();
    for section in &mut digest.sections {
        for entry in &mut section.entries {
            let SectionEntry::Item(item) = entry else {
                continue;
            };
            match lang {
                Lang::ZhCn => {
                    let fw = full_width_len(&item.title);
                    if fw > 30.0 {
                        let msg = i18n::t(lang, "warn_title_fw")
                            .replace("{n}", &item.number)
                            .replace("{count}", &format!("{fw:.1}"))
                            .replace("{title}", &item.title);
                        eprintln!("{msg}");
                    }
                }
                Lang::En => {
                    let words = item.title.split_whitespace().count();
                    if words > 16 {
                        let msg = i18n::t(lang, "warn_title_words")
                            .replace("{n}", &item.number)
                            .replace("{count}", &words.to_string())
                            .replace("{title}", &item.title);
                        eprintln!("{msg}");
                    }
                }
            }
            for link in &mut item.links {
                if let Some(cleaned) =
                    validate_external_url(&link.url, &item.number, "URL", strict_urls)?
                {
                    link.url = cleaned.clone();
                    if seen_urls.insert(cleaned.clone()) {
                        external_urls.push(cleaned);
                    }
                }
            }
            for field in [
                &item.dek,
                &item.look,
                &item.detail,
                &item.followup,
                &item.extra,
            ] {
                for raw in extract_markdown_external_urls(field) {
                    if let Some(cleaned) =
                        validate_external_url(&raw, &item.number, "prose URL", strict_urls)?
                    {
                        if seen_urls.insert(cleaned.clone()) {
                            external_urls.push(cleaned);
                        }
                    }
                }
            }
        }
    }
    if let (Some(runs), Some(label)) = (runs_dir, issue_label) {
        let grounded = load_grounded_urls(runs, label);
        if !grounded.is_empty() {
            for u in &external_urls {
                if !grounded.contains(&canon_url(u)) {
                    eprintln!("warn: external URL not found in runs/{label} candidates: {u}");
                }
            }
        }
    }
    Ok(external_urls)
}

async fn verify_external_urls_live(urls: &[String]) -> Result<()> {
    let client = SafeHttpClient::new(
        Duration::from_secs(20),
        1,
        "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 Chrome/124 Safari/537.36",
    );
    let headers = reqwest::header::HeaderMap::new();
    for raw in urls {
        let parsed = Url::parse(raw).with_context(|| format!("invalid external URL: {raw}"))?;
        let resp = client
            .get_with_headers(&parsed, None, &headers)
            .await
            .with_context(|| format!("live URL check failed for {raw}"))?;
        ensure!(
            resp.status().is_success(),
            "live URL check returned HTTP {} for {raw}",
            resp.status()
        );
    }
    Ok(())
}

pub(super) fn read_md(path: &Path, lang: Lang, year: i32) -> Result<Digest> {
    let input =
        fs::read_to_string(path).with_context(|| format!("read markdown {}", path.display()))?;
    let mut digest = parse_digest_md(&input, lang, Some(year))
        .with_context(|| format!("parse markdown {}", path.display()))?;
    let _ = sanitize_and_validate_digest(&mut digest, lang, None, None, false)?;
    Ok(digest)
}

pub(super) async fn render_issue_inputs(
    issue: &IssueRef,
    md: &Path,
    english: Option<&Path>,
    lang: Lang,
    runs_dir: &Path,
    verify_urls: bool,
) -> Result<(String, Option<String>, usize)> {
    let input =
        fs::read_to_string(md).with_context(|| format!("read markdown {}", md.display()))?;
    let mut primary = parse_digest_md(&input, lang, Some(issue.start.year()))
        .with_context(|| format!("parse markdown {}", md.display()))?;
    let mut urls =
        sanitize_and_validate_digest(&mut primary, lang, Some(runs_dir), Some(&issue.label), true)?;
    let mut en = english
        .map(|path| -> Result<Digest> {
            let text = fs::read_to_string(path)
                .with_context(|| format!("read markdown {}", path.display()))?;
            let mut doc = parse_digest_md(&text, Lang::En, Some(issue.start.year()))
                .with_context(|| format!("parse markdown {}", path.display()))?;
            urls.extend(sanitize_and_validate_digest(
                &mut doc,
                Lang::En,
                Some(runs_dir),
                Some(&issue.label),
                true,
            )?);
            Ok(doc)
        })
        .transpose()?;
    if verify_urls {
        let unique: Vec<String> = urls
            .into_iter()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        verify_external_urls_live(&unique).await?;
    }
    let count = primary.items().count();
    let opts = RenderOptions::default();
    if lang == Lang::ZhCn {
        Ok((
            render::render_digest_html(&primary, lang, &opts),
            en.take()
                .map(|doc| render::render_digest_html(&doc, Lang::En, &opts)),
            count,
        ))
    } else if let Some(en) = en {
        Ok((
            render::render_bilingual_html(&primary, &en, &opts),
            None,
            count,
        ))
    } else {
        Ok((
            render::render_digest_html(&primary, lang, &opts),
            None,
            count,
        ))
    }
}

pub(super) fn resolve_input(root: &Path, input: &Path) -> PathBuf {
    if input.is_absolute() || input.is_file() {
        input.to_owned()
    } else {
        root.join(input)
    }
}

pub(super) fn legacy_html_path(paths: &DigestPaths, issue: &IssueRef, english: bool) -> PathBuf {
    paths.html.join(format!(
        "{}{}.html",
        issue.name(),
        if english { ".en" } else { "" }
    ))
}

pub(super) fn source_path(paths: &DigestPaths, issue: &IssueRef, english: bool) -> PathBuf {
    if english {
        paths.sources.join("en").join(issue.file())
    } else {
        paths.sources.join(issue.file())
    }
}

pub(super) fn save_source(
    paths: &DigestPaths,
    issue: &IssueRef,
    english: bool,
    html: &str,
) -> Result<()> {
    atomic_write_text(
        &source_path(paths, issue, english),
        &render::strip_injections(html),
    )?;
    Ok(())
}

#[derive(Clone)]
pub(super) struct SourcePage {
    pub issue: IssueRef,
    pub source_file: Option<PathBuf>,
    pub raw_sha256: String,
    pub html: Option<String>,
    pub parsed: ParsedIssue,
}

impl SourcePage {
    pub fn load_html(&self) -> Result<String> {
        if let Some(html) = &self.html {
            return Ok(html.clone());
        }
        let path = self
            .source_file
            .as_ref()
            .context("source page missing backing path")?;
        let raw = fs::read_to_string(path)?;
        Ok(clean_legacy_boot(&render::strip_injections(&raw)))
    }
}

pub(super) fn source_refs(base: &Path) -> Result<Vec<(IssueRef, PathBuf)>> {
    let mut out = Vec::new();
    for kind in ["daily", "weekly"] {
        for path in files_under(&base.join(kind))? {
            let Some(label) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            if path.extension().and_then(|s| s.to_str()) != Some("html")
                || path.parent() != Some(base.join(kind).as_path())
            {
                continue;
            }
            if let Ok(issue) = IssueRef::parse(&format!("{kind}/{label}")) {
                out.push((issue, path));
            }
        }
    }
    out.sort_by_key(|(issue, _)| (issue.end, issue.kind.clone(), issue.start));
    Ok(out)
}

pub(super) fn source_pages_cached(
    base: &Path,
    lang: Lang,
    key_prefix: &str,
    prev_sources: &BTreeMap<String, CachedSourceIr>,
    next_sources: &mut BTreeMap<String, CachedSourceIr>,
) -> Result<Vec<SourcePage>> {
    let refs = source_refs(base)?;
    let loaded = parallel_try_map(&refs, 4, |(issue, path)| {
        let bytes = fs::read(path)?;
        let raw_sha256 = sha256_hex(&bytes);
        let cache_key = format!("{}:{key_prefix}{}", lang.as_str(), issue.file());
        if let Some(cached) = prev_sources
            .get(&cache_key)
            .filter(|c| c.raw_sha256 == raw_sha256)
        {
            let mut parsed = cached.parsed.clone();
            parsed.lang = lang;
            Ok((
                cache_key,
                cached.clone(),
                SourcePage {
                    issue: issue.clone(),
                    source_file: Some(path.clone()),
                    raw_sha256,
                    html: None,
                    parsed,
                },
            ))
        } else {
            let raw = String::from_utf8(bytes)
                .with_context(|| format!("source {} is not valid UTF-8", issue.rel()))?;
            let html = clean_legacy_boot(&render::strip_injections(&raw));
            let parsed = parse_digest_html_with_lang(&html, Some(lang))
                .with_context(|| format!("parse source {}", issue.rel()))?;
            let entry = CachedSourceIr {
                raw_sha256: raw_sha256.clone(),
                parsed: parsed.clone(),
            };
            Ok((
                cache_key,
                entry,
                SourcePage {
                    issue: issue.clone(),
                    source_file: Some(path.clone()),
                    raw_sha256,
                    html: Some(html),
                    parsed,
                },
            ))
        }
    })?;
    let mut out = Vec::with_capacity(loaded.len());
    for (cache_key, entry, page) in loaded {
        next_sources.insert(cache_key, entry);
        out.push(page);
    }
    Ok(out)
}

pub(super) fn clean_legacy_boot(html: &str) -> String {
    static SCRIPT: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?is)<script>(.*?)</script\s*>").unwrap());
    SCRIPT
        .replace_all(html, |m: &Captures<'_>| {
            if crypto::script_hash(&m[1]) == LEGACY_BOOT_HASH {
                format!("<script>{}</script>", assets::BOOT_JS)
            } else {
                m[0].to_owned()
            }
        })
        .into_owned()
}

pub(super) fn clean_template(template: &str) -> String {
    static LEGACY_THEME: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?is)<script>(.*?)</script\s*>").unwrap());
    LEGACY_THEME
        .replacen(template, 1, |m: &Captures<'_>| {
            if m[1].contains("localStorage.getItem(\"digest-theme\")")
                && m[1].contains("theme-color")
            {
                format!("<script>{}</script>", assets::BOOT_JS)
            } else {
                m[0].to_owned()
            }
        })
        .into_owned()
}

pub(super) fn read_if_present(path: &Path) -> Result<Option<String>> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

pub(super) fn read_removed(path: &Path) -> Result<Vec<String>> {
    Ok(read_if_present(path)?
        .unwrap_or_default()
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.starts_with('#'))
        .map(str::to_owned)
        .collect())
}

pub(super) fn update_removed(path: &Path, issue: &IssueRef, remove: bool) -> Result<()> {
    let mut entries = read_removed(path)?;
    entries.retain(|s| IssueRef::parse(s).is_ok_and(|x| x != *issue));
    if remove {
        entries.push(issue.rel());
    }
    atomic_write_text(
        path,
        &entries.iter().map(|s| format!("{s}\n")).collect::<String>(),
    )?;
    Ok(())
}
