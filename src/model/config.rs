use std::{collections::BTreeMap, env, fs, io, path::Path, sync::LazyLock};

use anyhow::{bail, ensure, Context, Result};
use regex::Regex;
use serde::{Deserialize, Serialize};

use super::DigestPaths;
use crate::i18n::{normalize_lang, resolve_lang_with_env, Lang};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LangAlt {
    pub lang: Lang,
    pub base: String,
}

pub const RESERVED_SLUGS: &[&str] = &[
    ".",
    "..",
    "_headers",
    "_redirects",
    "_worker.js",
    "_routes.json",
    "robots.txt",
    "404.html",
    "favicon.svg",
    "sitemap.xml",
    "llms.txt",
    "llms-full.txt",
    "feed.xml",
    "rss.xml",
    "feed.json",
    "og-card.png",
    "search-index.json",
    "zh",
    "en",
    "daily",
    "weekly",
    "latest",
];

#[derive(Clone, Debug)]
pub struct SiteConfig {
    pub platform: String,
    pub project: String,
    pub account_id: String,
    pub zone_id: String,
    pub domain: String,
    pub slug: String,
    pub encrypt: bool,
    pub lang: Lang,
    pub lang_alt: Option<LangAlt>,
    pub root_latest: bool,
    pub geo_ai_train: bool,
    pub content_signal: String,
    pub geo_worker: bool,
    pub geo_search: bool,
    pub indexnow_key: String,
}

impl Default for SiteConfig {
    fn default() -> Self {
        Self {
            platform: "pages".into(),
            project: "ai-digest".into(),
            account_id: String::new(),
            zone_id: String::new(),
            domain: "digest.example.com".into(),
            slug: String::new(),
            encrypt: false,
            lang: Lang::En,
            lang_alt: None,
            root_latest: false,
            geo_ai_train: true,
            content_signal: "ai-train=yes, search=yes, ai-input=yes".into(),
            geo_worker: true,
            geo_search: true,
            indexnow_key: String::new(),
        }
    }
}

impl SiteConfig {
    pub fn load(path: &Path, cli_lang: Option<&str>) -> Result<Self> {
        let input = match fs::read_to_string(path) {
            Ok(input) => input,
            Err(err) if err.kind() == io::ErrorKind::NotFound => String::new(),
            Err(err) => return Err(err.into()),
        };
        if let Some(raw) = env::var_os("DIGEST_ENCRYPT") {
            ensure!(
                raw.to_str().is_some(),
                "invalid DIGEST_ENCRYPT value: must be valid UTF-8"
            );
        }
        Self::parse(&input, cli_lang, |key| env::var(key).ok())
    }

    pub fn parse(
        input: &str,
        cli_lang: Option<&str>,
        get: impl Fn(&str) -> Option<String>,
    ) -> Result<Self> {
        let mut data: BTreeMap<String, String> = input
            .lines()
            .filter_map(|line| {
                let line = line.trim();
                (!line.starts_with('#'))
                    .then(|| line.split_once('='))
                    .flatten()
            })
            .map(|(key, value)| (key.trim().to_owned(), value.trim().to_owned()))
            .collect();
        for (alias, key) in [
            ("CF_ACCOUNT_ID", "ACCOUNT_ID"),
            ("CF_PROJECT", "PROJECT"),
            ("CF_PAGES_PROJECT", "PROJECT"),
        ] {
            if let Some(value) = data.get(alias).cloned() {
                data.entry(key.into()).or_insert(value);
            }
        }
        for (var, key) in [
            ("SITE_DOMAIN", "DOMAIN"),
            ("SITE_SLUG", "SLUG"),
            ("CF_ACCOUNT_ID", "ACCOUNT_ID"),
            ("CF_ZONE_ID", "ZONE_ID"),
            ("CF_PROJECT", "PROJECT"),
            ("CF_PAGES_PROJECT", "PROJECT"),
            ("DIGEST_LANG_ALT", "LANG_ALT"),
            ("DIGEST_ROOT_LATEST", "ROOT_LATEST"),
            ("DIGEST_ENCRYPT", "ENCRYPT"),
            ("DIGEST_GEO_AI_TRAIN", "GEO_AI_TRAIN"),
            ("DIGEST_CONTENT_SIGNAL", "CONTENT_SIGNAL"),
            ("DIGEST_GEO_WORKER", "GEO_WORKER"),
            ("DIGEST_GEO_SEARCH", "GEO_SEARCH"),
            ("DIGEST_INDEXNOW_KEY", "INDEXNOW_KEY"),
        ] {
            if let Some(value) = get(var) {
                let value = value.trim();
                if !value.is_empty() || matches!(key, "SLUG" | "INDEXNOW_KEY") {
                    data.insert(key.into(), value.into());
                }
            }
        }
        static PLACEHOLDER: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"[<>]|\{\{[^{}]*\}\}").unwrap());
        for (key, value) in &data {
            ensure!(
                !PLACEHOLDER.is_match(value),
                "{key} contains an unreplaced placeholder"
            );
        }
        let val = |key: &str| data.get(key).map(String::as_str).unwrap_or("");
        let lang =
            resolve_lang_with_env(cli_lang, get("DIGEST_LANG").as_deref(), Some(val("LANG")))?;
        validate_slug(val("SLUG"))?;
        validate_indexnow_key(val("INDEXNOW_KEY"))?;
        if !val("SLUG").is_empty() && !val("INDEXNOW_KEY").is_empty() {
            ensure!(
                !val("SLUG").eq_ignore_ascii_case(&format!("{}.txt", val("INDEXNOW_KEY"))),
                "INDEXNOW_KEY file collides with SLUG directory"
            );
        }
        let (content_signal, geo_ai_train) =
            content_signal(val("CONTENT_SIGNAL"), val("GEO_AI_TRAIN"));
        let defaults = Self::default();
        let domain = match data
            .get("DOMAIN")
            .map(String::as_str)
            .filter(|s| !s.is_empty())
        {
            Some(raw) => validate_domain(raw)?,
            None => defaults.domain,
        };
        Ok(Self {
            lang,
            slug: val("SLUG").into(),
            lang_alt: parse_lang_alt(val("LANG_ALT"), lang)?,
            platform: data.get("PLATFORM").cloned().unwrap_or(defaults.platform),
            project: data.get("PROJECT").cloned().unwrap_or(defaults.project),
            domain,
            account_id: val("ACCOUNT_ID").into(),
            zone_id: val("ZONE_ID").into(),
            encrypt: parse_bool_strict(val("ENCRYPT"), "ENCRYPT", false)?,
            root_latest: truthy(val("ROOT_LATEST")),
            geo_worker: !falsy(val("GEO_WORKER")),
            geo_search: !falsy(val("GEO_SEARCH")),
            content_signal,
            geo_ai_train,
            indexnow_key: val("INDEXNOW_KEY").into(),
        })
    }
}

pub fn validate_domain(domain: &str) -> Result<String> {
    let raw = domain.trim();
    ensure!(!raw.is_empty(), "invalid DOMAIN: cannot be empty");
    let stripped = raw
        .strip_prefix("https://")
        .or_else(|| raw.strip_prefix("http://"))
        .unwrap_or(raw)
        .trim_end_matches('/');
    ensure!(
        !stripped.is_empty()
            && !stripped.contains('/')
            && !stripped.contains("..")
            && !stripped.starts_with('.')
            && !stripped.ends_with('.')
            && !stripped.starts_with('-')
            && !stripped.ends_with('-')
            && stripped.is_ascii()
            && stripped
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b".:-".contains(&b)),
        "invalid DOMAIN: expected ASCII hostname"
    );
    let parsed = url::Url::parse(&format!("https://{stripped}"))
        .context("invalid DOMAIN: expected ASCII hostname")?;
    ensure!(
        parsed.has_host()
            && parsed.username().is_empty()
            && parsed.password().is_none()
            && parsed.path() == "/"
            && parsed.query().is_none()
            && parsed.fragment().is_none(),
        "invalid DOMAIN: expected ASCII hostname"
    );
    Ok(stripped.to_ascii_lowercase())
}

pub fn validate_slug(slug: &str) -> Result<()> {
    if !slug.is_empty() {
        ensure!(
            slug.len() >= 8
                && !slug.starts_with('.')
                && slug
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._~-".contains(&b))
                && !RESERVED_SLUGS.contains(&slug.to_ascii_lowercase().as_str()),
            "invalid SLUG: use at least 8 URL-safe characters and avoid reserved names"
        );
    }
    Ok(())
}

pub fn validate_indexnow_key(key: &str) -> Result<()> {
    if !key.is_empty() {
        ensure!(
            (8..=128).contains(&key.len())
                && key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
                && !RESERVED_SLUGS.contains(&format!("{}.txt", key.to_ascii_lowercase()).as_str()),
            "invalid INDEXNOW_KEY: expected 8-128 ASCII alphanumeric or hyphen characters"
        );
    }
    Ok(())
}

pub fn is_protected_security_header(name: &str, encrypted: bool) -> bool {
    let low = name.trim().to_ascii_lowercase();
    matches!(
        low.as_str(),
        "content-security-policy"
            | "x-frame-options"
            | "x-content-type-options"
            | "referrer-policy"
            | "strict-transport-security"
            | "permissions-policy"
    ) || low.starts_with("cross-origin-")
        || (encrypted && low == "x-robots-tag")
}

pub fn parse_header_removal_target(trimmed: &str) -> Option<&str> {
    let rest = trimmed.strip_prefix('!')?.trim();
    let name = rest.split_once(':').map_or(rest, |(k, _)| k).trim();
    let name = name.split_whitespace().next().unwrap_or("");
    (!name.is_empty()).then_some(name)
}

fn parse_bool_strict(s: &str, name: &str, default: bool) -> Result<bool> {
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return Ok(default);
    }
    match trimmed.to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Ok(true),
        "0" | "false" | "no" | "off" => Ok(false),
        _ => bail!("invalid {name} value: expected 0/1/true/false/yes/no/on/off"),
    }
}

fn truthy(s: &str) -> bool {
    matches!(
        s.trim().to_ascii_lowercase().as_str(),
        "1" | "true" | "yes" | "on"
    )
}

fn falsy(s: &str) -> bool {
    matches!(
        s.trim().to_ascii_lowercase().as_str(),
        "0" | "false" | "no" | "off"
    )
}

pub fn content_signal(raw: &str, ai_train: &str) -> (String, bool) {
    let mut values = [true; 3];
    let labels = ["ai-train", "search", "ai-input"];
    for (key, value) in raw.split(',').filter_map(|part| part.split_once('=')) {
        if let Some(i) = labels
            .iter()
            .position(|label| key.trim().eq_ignore_ascii_case(label))
        {
            match value.trim().to_ascii_lowercase().as_str() {
                "yes" => values[i] = true,
                "no" => values[i] = false,
                _ => {}
            }
        }
    }
    if truthy(ai_train) || falsy(ai_train) {
        values[0] = truthy(ai_train);
    }
    let signal = labels
        .into_iter()
        .zip(values)
        .map(|(k, v)| format!("{k}={}", if v { "yes" } else { "no" }))
        .collect::<Vec<_>>()
        .join(", ");
    (signal, values[0])
}

fn parse_lang_alt(raw: &str, current: Lang) -> Result<Option<LangAlt>> {
    if raw.is_empty() {
        return Ok(None);
    }
    ensure!(
        !raw.chars().any(|c| c.is_control() || c == '\\'),
        "invalid LANG_ALT"
    );
    static PREFIX: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^([A-Za-z][A-Za-z_-]{1,9}):(.+)$").unwrap());
    let (lang, base) = if let Some(m) = PREFIX.captures(raw).filter(|m| !m[2].starts_with("//")) {
        (normalize_lang(&m[1])?, m.get(2).unwrap().as_str().trim())
    } else {
        (current.other(), raw)
    };
    ensure!(
        !base.is_empty() && !base.chars().any(char::is_whitespace),
        "invalid LANG_ALT"
    );
    let base = if base.to_ascii_lowercase().starts_with("http://")
        || base.to_ascii_lowercase().starts_with("https://")
    {
        let url = url::Url::parse(base)?;
        ensure!(
            url.has_host() && url.query().is_none() && url.fragment().is_none(),
            "invalid LANG_ALT URL"
        );
        format!("{}/", base.trim_end_matches('/'))
    } else {
        ensure!(
            !base.starts_with("//")
                && !base.split('/').any(|s| s == "..")
                && base
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._~/-".contains(&b)),
            "invalid LANG_ALT path"
        );
        let path = base.trim_matches('/');
        if path.is_empty() {
            "/".into()
        } else {
            format!("/{path}/")
        }
    };
    Ok(Some(LangAlt { lang, base }))
}

#[derive(Clone, Debug)]
pub struct SiteContext {
    pub root: std::path::PathBuf,
    pub config: SiteConfig,
    pub paths: DigestPaths,
    pub lang: Lang,
}

impl SiteContext {
    pub fn new(paths: DigestPaths, config: SiteConfig) -> Self {
        Self {
            root: paths.root.clone(),
            lang: config.lang,
            config,
            paths,
        }
    }
    pub fn load(code_root: &Path, cli_lang: Option<&str>) -> Result<Self> {
        let paths = DigestPaths::from_env(code_root)?;
        let config = SiteConfig::load(&paths.config, cli_lang)?;
        Ok(Self::new(paths, config))
    }
}
