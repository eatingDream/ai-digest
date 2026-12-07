pub mod config;
pub mod ir;
pub mod text;

pub use config::{
    content_signal, is_protected_security_header, parse_header_removal_target, validate_domain,
    validate_indexnow_key, validate_slug, LangAlt, SiteConfig, SiteContext, RESERVED_SLUGS,
};
pub use ir::{
    load_build_state, save_build_state, sha256_file_hex, sha256_hex, CachedMarkdownArtifact,
    CachedPageArtifact, CachedSourceIr, DigestBuildState, IR_SCHEMA_VERSION,
};
pub use text::{
    canon_url, clean_text, escape_json_for_script, full_width_len, html_escape, html_tokens,
    html_unescape, is_safe_url, is_wrapper_or_shortener_url, norm_title, normalized_safe_url,
    safe_external_url, safe_internal_url, strip_marked, strip_tracking_params, xml_escape,
};

pub fn normalize_brand(text: &str) -> String {
    text.replace("AI 精选日报与周报", "AI Digest")
        .replace("AI精选日报与周报", "AI Digest")
        .replace("AI 精选日报", "AI Digest · 日报")
        .replace("AI精选日报", "AI Digest · 日报")
        .replace("AI 精选周报", "AI Digest · 周报")
        .replace("AI精选周报", "AI Digest · 周报")
        .replace("AI 精选", "AI Digest")
        .replace("AI精选", "AI Digest")
}

use std::{
    collections::{BTreeMap, VecDeque},
    env, fs,
    io::{self, Write},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use anyhow::{bail, Context, Result};
use chrono::NaiveDate;
use chrono_tz::Tz;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::i18n::Lang;

pub const SPECULATION_RULES_JSON: &str = r#"{"prefetch":[{"where":{"and":[{"href_matches":"/*"},{"not":{"selector_matches":"[target=_blank],[download]"}}]},"eagerness":"moderate"}]}"#;

#[derive(Clone, Debug)]
pub struct DigestPaths {
    pub root: PathBuf,
    pub ledger: PathBuf,
    pub ledger_backup: PathBuf,
    pub timezone: Tz,
    pub state: PathBuf,
    pub runs: PathBuf,
    pub html: PathBuf,
    pub logs: PathBuf,
    pub site: PathBuf,
    pub config: PathBuf,
    pub sources: PathBuf,
    pub plain: PathBuf,
    pub public: PathBuf,
    pub enc_cache: PathBuf,
    pub build_state: PathBuf,
    pub removed_paths: PathBuf,
    pub removed_backup: PathBuf,
    pub publish_lock: PathBuf,
    pub preferences: PathBuf,
    pub registry: PathBuf,
}

impl DigestPaths {
    pub fn from_env(code_root: impl AsRef<Path>) -> Result<Self> {
        Self::with_env(code_root.as_ref(), |key| env::var(key).ok())
    }

    pub fn with_env(code_root: &Path, get: impl Fn(&str) -> Option<String>) -> Result<Self> {
        let var = |key| {
            get(key)
                .map(|v| v.trim().to_owned())
                .filter(|v| !v.is_empty())
        };
        let root_override = var("DIGEST_ROOT");
        let root = root_override
            .as_ref()
            .map_or_else(|| code_root.to_owned(), PathBuf::from);
        let timezone = var("DIGEST_TZ")
            .unwrap_or_else(|| "UTC".into())
            .parse()
            .map_err(|_| anyhow::anyhow!("invalid DIGEST_TZ"))?;
        let mut paths = Self::at(&root, timezone);
        if root_override.is_none() {
            paths.state = code_root.join("fetch/state");
        }
        paths.registry = code_root.join("fetch/sources.toml");
        if let Some(p) = var("DIGEST_PREFERENCES_FILE") {
            paths.preferences = PathBuf::from(p);
        }
        if let Some(p) = var("LEDGER_PATH") {
            paths.ledger = PathBuf::from(p);
            paths.ledger_backup = parent(&paths.ledger).join("logs/ledger-backup");
        }
        Ok(paths)
    }

    pub fn at(root: impl AsRef<Path>, timezone: Tz) -> Self {
        let root = root.as_ref();
        let site = root.join("site");
        Self {
            root: root.into(),
            timezone,
            ledger: root.join("ledger.json"),
            ledger_backup: root.join("logs/ledger-backup"),
            state: root.join("state"),
            runs: root.join("runs"),
            html: root.join("html"),
            logs: root.join("logs"),
            config: site.join("CONFIG"),
            sources: site.join("sources"),
            plain: site.join("plain"),
            public: site.join("public"),
            enc_cache: site.join("enc-cache.json"),
            build_state: site.join(".digest-state.json"),
            removed_paths: site.join("removed-paths.txt"),
            removed_backup: root.join("backfill/removed"),
            publish_lock: root.join(".publish.lock"),
            preferences: root.join("fetch/preferences.json"),
            registry: root.join("fetch/sources.toml"),
            site,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Digest {
    pub lang: Lang,
    pub title: String,
    pub period: String,
    pub weekly: bool,
    pub dates: Vec<NaiveDate>,
    #[serde(default)]
    pub summary: String,
    pub must: Vec<MustItem>,
    pub themes: Vec<ThemeItem>,
    pub toc_groups: Vec<TocGroup>,
    pub toc_note: String,
    pub sections: Vec<Section>,
}

impl Digest {
    pub fn items(&self) -> impl Iterator<Item = &Item> {
        self.sections.iter().flat_map(Section::items)
    }
    pub fn full_title(&self) -> String {
        let title = normalize_brand(&self.title);
        if self.period.is_empty() {
            title
        } else {
            format!("{title} · {}", self.period)
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Section {
    pub id: String,
    pub title: String,
    pub note: String,
    pub entries: Vec<SectionEntry>,
}

impl Section {
    pub fn items(&self) -> impl Iterator<Item = &Item> {
        self.entries.iter().filter_map(|entry| match entry {
            SectionEntry::Item(item) => Some(item.as_ref()),
            SectionEntry::Subheading(_) => None,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SectionEntry {
    Subheading(String),
    Item(Box<Item>),
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Item {
    pub id: String,
    pub number: String,
    pub title: String,
    pub is_new: bool,
    pub meta: String,
    pub source: String,
    pub when: String,
    pub tags: Vec<String>,
    pub dek: String,
    pub look: String,
    pub detail: String,
    pub followup: String,
    pub extra: String,
    pub links: Vec<LinkItem>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MustItem {
    pub title: String,
    pub when: String,
    pub dek: String,
    pub anchor: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThemeItem {
    pub title: String,
    pub body: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TocEntry {
    pub number: String,
    pub title: String,
    pub is_new: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TocGroup {
    pub label: String,
    pub entries: Vec<TocEntry>,
    pub note: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinkItem {
    pub label: String,
    pub url: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParsedIssue {
    #[serde(skip)]
    pub lang: Lang,
    pub title: String,
    pub edition: String,
    pub meta_spans: Vec<String>,
    pub period_line: String,
    pub stats_line: String,
    pub motto: String,
    #[serde(default)]
    pub summary: String,
    pub description: String,
    pub top_tags: Vec<String>,
    pub must: Vec<ParsedMust>,
    pub themes: Vec<ThemeItem>,
    pub sections: Vec<ParsedSection>,
    pub items: Vec<ParsedItem>,
    pub items_count: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParsedMust {
    pub title: String,
    pub dek: String,
    pub anchor: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParsedSection {
    pub id: String,
    pub title: String,
    pub items: Vec<ParsedItem>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParsedItem {
    pub id: String,
    pub number: String,
    pub title: String,
    pub source: String,
    pub when: String,
    pub tags: Vec<String>,
    pub dek: String,
    pub look: String,
    pub detail: String,
    pub extra: String,
    pub links: Vec<(String, String)>,
    pub section: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(untagged)]
pub enum InLedger {
    Status(String),
    Flag(bool),
}

impl Default for InLedger {
    fn default() -> Self {
        Self::Flag(false)
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Cand {
    pub title: String,
    pub url: String,
    pub source: String,
    pub channel: String,
    pub kind: String,
    pub published: Option<String>,
    #[serde(deserialize_with = "nullable_default")]
    pub summary: String,
    #[serde(deserialize_with = "nullable_default")]
    pub authors: Vec<String>,
    #[serde(deserialize_with = "nullable_default")]
    pub extra: Map<String, Value>,
    pub id: String,
    #[serde(deserialize_with = "nullable_default")]
    pub topics: Vec<String>,
    pub pref: i32,
    #[serde(deserialize_with = "nullable_default")]
    pub also_in: Vec<String>,
    #[serde(deserialize_with = "nullable_default")]
    pub in_ledger: InLedger,
}

fn nullable_default<'de, T: Deserialize<'de> + Default, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<T, D::Error> {
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SourceSpec {
    pub id: String,
    pub name: String,
    #[serde(rename = "type")]
    pub source_type: String,
    pub channel: String,
    pub kind: String,
    pub url: Option<String>,
    #[serde(default)]
    pub urls: Vec<String>,
    #[serde(default)]
    pub categories: Vec<String>,
    #[serde(default)]
    pub orgs: Vec<String>,
    #[serde(default)]
    pub repos: Vec<String>,
    #[serde(default)]
    pub queries: Vec<String>,
    pub filter: Option<String>,
    pub pattern: Option<String>,
    pub exclude: Option<String>,
    pub max_age_days: Option<u32>,
    pub min_points: Option<u32>,
    pub user_agent: Option<String>,
    #[serde(default = "enabled")]
    pub enabled: bool,
    #[serde(default = "enabled")]
    pub resolve: bool,
    pub resolve_max: Option<usize>,
    pub first_run_keep: Option<usize>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, toml::Value>,
}

const fn enabled() -> bool {
    true
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct SourcesConfig {
    #[serde(default)]
    pub settings: BTreeMap<String, toml::Value>,
    pub source: Vec<SourceSpec>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct LedgerFile {
    pub items: Vec<Map<String, Value>>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct FetchReport {
    pub window_start: String,
    pub window_end: String,
    pub generated_at: String,
    pub elapsed_sec: f64,
    pub total_raw: usize,
    pub total_dedup: usize,
    pub notes: Vec<String>,
    pub sources: Vec<FetchSourceReport>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct FetchSourceReport {
    pub id: String,
    pub name: String,
    pub channel: String,
    #[serde(rename = "type")]
    pub source_type: String,
    pub n: usize,
    pub sec: f64,
    pub status: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(transparent)]
pub struct FetchState(pub Map<String, Value>);

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchDoc {
    #[serde(rename = "u")]
    pub url: String,
    #[serde(rename = "m")]
    pub markdown: String,
    #[serde(rename = "l")]
    pub lang: Lang,
    #[serde(rename = "k")]
    pub kind: String,
    #[serde(rename = "d")]
    pub date: String,
    #[serde(rename = "it")]
    pub issue_title: String,
    #[serde(rename = "t")]
    pub title: String,
    #[serde(rename = "s")]
    pub source: String,
    #[serde(rename = "g")]
    pub tags: Vec<String>,
    #[serde(rename = "p")]
    pub snippet: String,
    #[serde(rename = "lk")]
    pub links: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkerConfig {
    pub origin: String,
    pub content_signal: String,
    pub link_header: String,
    pub search_enabled: bool,
    pub global_headers: BTreeMap<String, String>,
    pub cache_rules: Vec<(String, String)>,
    pub redirects: Vec<(String, String, u16)>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub cache_version: String,
}

fn parent(path: &Path) -> &Path {
    path.parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}

pub fn atomic_write_bytes(path: &Path, data: &[u8]) -> io::Result<()> {
    let dir = parent(path);
    fs::create_dir_all(dir)?;
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    file.write_all(data)?;
    file.as_file().sync_all()?;
    file.persist(path)?;
    Ok(())
}

pub fn atomic_write_text(path: &Path, text: &str) -> io::Result<()> {
    atomic_write_bytes(path, text.as_bytes())
}

/// Fast non-fsync write for files inside a private staging directory that becomes
/// visible only when the staging directory itself is atomically renamed into place.
/// Always unlinks an existing destination first so hard-linked live files can never be mutated.
pub fn stage_write_bytes(path: &Path, data: &[u8]) -> io::Result<()> {
    fs::create_dir_all(parent(path))?;
    if let Err(err) = fs::remove_file(path) {
        if err.kind() != io::ErrorKind::NotFound {
            return Err(err);
        }
    }
    fs::write(path, data)
}

pub fn stage_write_text(path: &Path, text: &str) -> io::Result<()> {
    stage_write_bytes(path, text.as_bytes())
}

/// Hard-link an already verified unchanged file into the staging directory (preserving
/// inode & mtime with zero disk rewrite); falls back to copy only across filesystems.
pub fn stage_hard_link_or_copy(src: &Path, dst: &Path) -> io::Result<()> {
    let meta = fs::symlink_metadata(src)?;
    if !meta.file_type().is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "refusing to hard-link non-regular file",
        ));
    }
    fs::create_dir_all(parent(dst))?;
    if let Err(err) = fs::remove_file(dst) {
        if err.kind() != io::ErrorKind::NotFound {
            return Err(err);
        }
    }
    match fs::hard_link(src, dst) {
        Ok(()) => Ok(()),
        Err(_) => {
            fs::copy(src, dst)?;
            Ok(())
        }
    }
}

/// Bounded parallel map using scoped std threads (no external runtime needed).
/// Runs sequentially when `items.len() < min_parallel` to avoid thread overhead on tiny deltas.
pub(crate) fn parallel_try_map<T, R, F>(items: &[T], min_parallel: usize, f: F) -> Result<Vec<R>>
where
    T: Sync,
    R: Send,
    F: Fn(&T) -> Result<R> + Sync,
{
    let workers = std::thread::available_parallelism()
        .map_or(4, |n| n.get())
        .min(items.len());
    if workers <= 1 || items.len() < min_parallel {
        return items.iter().map(&f).collect();
    }
    let chunk_size = items.len().div_ceil(workers);
    let mut batches: Vec<Result<Vec<R>>> = Vec::new();
    std::thread::scope(|scope| {
        let f_ref = &f;
        let handles: Vec<_> = items
            .chunks(chunk_size)
            .map(|chunk| scope.spawn(move || chunk.iter().map(f_ref).collect::<Result<Vec<R>>>()))
            .collect();
        for handle in handles {
            batches.push(handle.join().expect("worker thread panicked"));
        }
    });
    let mut out = Vec::with_capacity(items.len());
    for batch in batches {
        out.extend(batch?);
    }
    Ok(out)
}

pub fn files_under(root: &Path) -> io::Result<Vec<PathBuf>> {
    if !root.try_exists()? {
        return Ok(Vec::new());
    }
    let mut queue = VecDeque::from([root.to_path_buf()]);
    let mut files = Vec::new();
    while let Some(dir) = queue.pop_front() {
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let ty = entry.file_type()?;
            if ty.is_dir() {
                queue.push_back(entry.path());
            } else if ty.is_file() && entry.file_name() != ".DS_Store" {
                files.push(entry.path());
            } else if ty.is_symlink() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "unexpected symlink in output tree",
                ));
            }
        }
    }
    files.sort_unstable();
    Ok(files)
}

pub struct FileLock(fs::File);

impl FileLock {
    pub fn acquire(path: &Path) -> Result<Self> {
        Self::with_timeout(path, Duration::from_secs(900), Duration::from_secs(5))
    }

    pub fn with_timeout(path: &Path, timeout: Duration, poll: Duration) -> Result<Self> {
        fs::create_dir_all(parent(path))?;
        let file = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)?;
        let start = Instant::now();
        loop {
            match fs2::FileExt::try_lock_exclusive(&file) {
                Ok(()) => return Ok(Self(file)),
                Err(err) if err.kind() == fs2::lock_contended_error().kind() => {
                    let remaining = timeout.saturating_sub(start.elapsed());
                    if remaining.is_zero() {
                        bail!("timed out acquiring file lock");
                    }
                    std::thread::sleep(remaining.min(poll));
                }
                Err(err) => return Err(err).context("acquire file lock"),
            }
        }
    }
}

impl Drop for FileLock {
    fn drop(&mut self) {
        let _ = fs2::FileExt::unlock(&self.0);
    }
}
