mod adapters;
mod arxiv;
mod dom;

pub use adapters::fetch_source;
pub(crate) use dom::Document;
pub use dom::{MAX_DOM_DEPTH, MAX_DOM_NODES};

use std::{
    collections::{BTreeMap, HashSet},
    fs,
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        LazyLock, Mutex,
    },
    time::Duration,
};

use anyhow::{bail, ensure, Context, Result};
use chrono::{
    DateTime, Datelike, Days, Duration as Delta, FixedOffset, NaiveDate, NaiveDateTime, TimeZone,
    Utc,
};
use chrono_tz::Tz;
use html5gum::Token;
use regex::Regex;
use reqwest::{
    header::{HeaderMap, HeaderValue, ACCEPT},
    StatusCode,
};
use serde_json::Value;
use url::Url;

use crate::i18n::{ft, Lang};
use crate::model::{
    canon_url, clean_text as collapse, html_tokens, html_unescape, norm_title, Cand, FetchState,
    InLedger, SourceSpec, SourcesConfig,
};
use crate::net::{read_bytes_limited, read_text_limited, SafeHttpClient, MAX_BODY_BYTES};

pub const TYPES: &[&str] = &[
    "rss",
    "html_links",
    "arxiv",
    "hf_daily",
    "hf_org_models",
    "hf_trending",
    "github_trending",
    "github_releases",
    "github_org_repos",
    "github_search",
    "hn",
    "reddit",
];
pub const CHANNELS: &[&str] = &[
    "lab",
    "model",
    "tooling",
    "repo",
    "research_blog",
    "newsletter",
    "podcast",
    "chips_infra",
    "policy",
    "news",
    "news_zh",
    "community",
    "paper",
];
pub const KINDS: &[&str] = &[
    "lab_post",
    "paper",
    "model",
    "release",
    "repo",
    "policy",
    "essay",
    "podcast",
    "video",
    "news",
    "dataset",
    "discussion",
];
pub static ARXIV_ID: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\b(\d{4}\.\d{4,5})(?:v\d+)?\b").unwrap());
pub(super) const RSS_ACCEPT: &str =
    "application/rss+xml,application/atom+xml,application/xml;q=0.9,*/*;q=0.8";

#[derive(Debug)]
pub struct Settings {
    pub timeout: u64,
    pub workers: usize,
    pub user_agent: String,
    pub summary_chars: usize,
}

pub fn parse_registry(text: &str) -> Result<(Settings, Vec<SourceSpec>)> {
    let config: SourcesConfig = toml::from_str(text)?;
    let integer = |key: &str, default: i64| -> Result<usize> {
        let n = match config.settings.get(key) {
            Some(value) => value
                .as_integer()
                .with_context(|| format!("invalid settings.{key}"))?,
            None => default,
        };
        ensure!(n > 0, "settings.{key} must be positive");
        Ok(usize::try_from(n)?)
    };
    let settings = Settings {
        timeout: integer("timeout", 20)? as u64,
        workers: integer("workers", 24)?,
        summary_chars: integer("summary_chars", 700)?,
        user_agent: config
            .settings
            .get("user_agent")
            .map(|v| v.as_str().context("invalid settings.user_agent"))
            .transpose()?
            .unwrap_or("Mozilla/5.0")
            .into(),
    };
    ensure!(
        settings.workers <= tokio::sync::Semaphore::MAX_PERMITS,
        "settings.workers exceeds semaphore capacity"
    );
    const SOURCE_RULES: &[(&str, &str, bool, bool)] = &[
        ("rss", "", true, false),
        ("html_links", "", true, true),
        ("arxiv", "categories", false, false),
        ("hf_daily", "", true, false),
        ("hf_org_models", "orgs", false, false),
        ("hf_trending", "", true, false),
        ("github_trending", "urls", false, false),
        ("github_releases", "repos", false, false),
        ("github_org_repos", "orgs", false, false),
        ("github_search", "queries", false, false),
        ("hn", "", false, false),
        ("reddit", "", true, false),
    ];
    let mut ids = HashSet::new();
    for s in &config.source {
        ensure!(
            !s.id.trim().is_empty() && !s.name.trim().is_empty() && ids.insert(&s.id),
            "invalid or duplicate source ID: {}",
            s.id
        );
        let rule = SOURCE_RULES
            .iter()
            .find(|(ty, ..)| *ty == s.source_type.as_str());
        ensure!(
            rule.is_some()
                && CHANNELS.contains(&s.channel.as_str())
                && KINDS.contains(&s.kind.as_str()),
            "invalid type, channel, or kind for {}",
            s.id
        );
        let (_, req_list, req_url, req_pattern) = *rule.unwrap();
        for (field, values) in [
            ("urls", &s.urls),
            ("orgs", &s.orgs),
            ("repos", &s.repos),
            ("categories", &s.categories),
            ("queries", &s.queries),
        ] {
            let unique: HashSet<_> = values.iter().collect();
            ensure!(
                (req_list != field || !values.is_empty())
                    && unique.len() == values.len()
                    && values.iter().all(|v| !v.trim().is_empty()),
                "invalid {field} for {}",
                s.id
            );
        }
        ensure!(!req_url || s.url.is_some(), "missing URL for {}", s.id);
        for url in s.url.iter().chain(&s.urls) {
            let url = Url::parse(url).with_context(|| format!("invalid URL for {}", s.id))?;
            ensure!(
                matches!(url.scheme(), "http" | "https")
                    && url.has_host()
                    && url.username().is_empty()
                    && url.password().is_none(),
                "invalid HTTP URL for {}",
                s.id
            );
        }
        ensure!(
            s.filter.as_deref().is_none_or(|v| v == "ai"),
            "invalid filter for {}",
            s.id
        );
        ensure!(
            !req_pattern || s.pattern.is_some(),
            "missing pattern for {}",
            s.id
        );
        for pattern in s.pattern.iter().chain(&s.exclude) {
            Regex::new(pattern).with_context(|| format!("invalid link pattern for {}", s.id))?;
        }
    }
    Ok((settings, config.source))
}

pub fn short(s: &str, n: usize) -> &str {
    s.char_indices().nth(n).map_or(s, |(end, _)| &s[..end])
}

pub fn clean_text(s: &str, limit: usize) -> String {
    let text = if s.contains('<') {
        html_tokens(s)
            .filter_map(|token| match token {
                Token::String(text) => Some(String::from_utf8_lossy(&text).into_owned()),
                _ => None,
            })
            .collect::<String>()
    } else {
        s.to_owned()
    };
    let text = collapse(&html_unescape(&text));
    if limit > 0 && text.chars().count() > limit {
        format!("{}…", short(&text, limit - 1).trim_end())
    } else {
        text
    }
}

static ZONE_SUFFIX: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\s*([+-]\d{2}):?(\d{2})$").unwrap());

fn safe_local_datetime(tz: Tz, local: NaiveDateTime) -> Option<DateTime<FixedOffset>> {
    local.checked_sub_signed(Delta::days(2))?;
    local.checked_add_signed(Delta::days(2))?;
    tz.from_local_datetime(&local)
        .earliest()
        .map(|d| d.fixed_offset())
}

fn checked_with_tz<T: TimeZone>(dt: DateTime<T>, tz: Tz) -> Result<DateTime<Tz>> {
    let utc = dt.naive_utc();
    ensure!(
        utc.checked_sub_signed(Delta::days(2)).is_some()
            && utc.checked_add_signed(Delta::days(2)).is_some(),
        "window date out of representable timezone range"
    );
    Ok(dt.with_timezone(&tz))
}

fn parse_iso(s: &str, tz: Tz) -> Option<DateTime<FixedOffset>> {
    let s = ZONE_SUFFIX.replace(s, "$1:$2");
    let s = s.replacen(' ', "T", 1);
    DateTime::parse_from_rfc3339(&s)
        .ok()
        .or_else(|| DateTime::parse_from_str(&s, "%Y-%m-%dT%H:%M%:z").ok())
        .or_else(|| {
            let local = ["%Y-%m-%dT%H:%M:%S%.f", "%Y-%m-%dT%H:%M"]
                .iter()
                .find_map(|f| NaiveDateTime::parse_from_str(&s, f).ok())
                .or_else(|| {
                    NaiveDate::parse_from_str(&s, "%Y-%m-%d")
                        .ok()?
                        .and_hms_opt(0, 0, 0)
                })?;
            safe_local_datetime(tz, local)
        })
}

pub fn parse_dt(s: &str) -> Option<DateTime<FixedOffset>> {
    let s = s.trim();
    DateTime::parse_from_rfc2822(s)
        .ok()
        .or_else(|| DateTime::parse_from_str(s, "%a, %d %b %Y %H:%M:%S %z").ok())
        .or_else(|| {
            NaiveDateTime::parse_from_str(s, "%a, %d %b %Y %H:%M:%S")
                .ok()
                .map(|dt| dt.and_utc().fixed_offset())
        })
        .or_else(|| parse_iso(s, chrono_tz::UTC))
        .or_else(|| parse_iso(s.get(..10)?, chrono_tz::UTC))
}

static TEXT_DATES: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    [
        r"(20\d\d)[./-](\d{1,2})[./-]?/?(\d{1,2})(?:\D|$)",
        r"(20\d\d)年(\d{1,2})月(\d{1,2})日",
        r"(?i)(jan|feb|mar|apr|may|jun|jul|aug|sep|oct|nov|dec)[a-z]*\.? (\d{1,2}),? (20\d\d)",
        r"(?i)(?:^|\D)(\d{1,2}) (jan|feb|mar|apr|may|jun|jul|aug|sep|oct|nov|dec)[a-z]* (20\d\d)",
        r"/news(\d{2})(\d{2})(\d{2})$",
    ]
    .iter()
    .map(|p| Regex::new(p).unwrap())
    .collect()
});

pub fn date_from_text(text: &str) -> Option<DateTime<FixedOffset>> {
    let (i, m) = TEXT_DATES
        .iter()
        .enumerate()
        .find_map(|(i, rx)| Some((i, rx.captures(text)?)))?;
    let month = |s: &str| {
        [
            "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
        ]
        .iter()
        .position(|v| s.eq_ignore_ascii_case(v))
        .map(|i| i as u32 + 1)
    };
    let day = match i {
        2 => NaiveDate::from_ymd_opt(m[3].parse().ok()?, month(&m[1])?, m[2].parse().ok()?),
        3 => NaiveDate::from_ymd_opt(m[3].parse().ok()?, month(&m[2])?, m[1].parse().ok()?),
        _ => NaiveDate::from_ymd_opt(
            m[1].parse::<i32>().ok()? + if i == 4 { 2000 } else { 0 },
            m[2].parse().ok()?,
            m[3].parse().ok()?,
        ),
    }?;
    Some(day.and_hms_opt(12, 0, 0)?.and_utc().fixed_offset())
}

#[derive(Clone, Debug)]
pub struct Window {
    pub start: DateTime<FixedOffset>,
    pub end: DateTime<FixedOffset>,
    pub label: String,
    pub timezone: Tz,
}

impl Window {
    pub fn contains(&self, dt: DateTime<FixedOffset>) -> bool {
        self.start <= dt && dt < self.end
    }

    pub fn iso<T: TimeZone>(&self, dt: DateTime<T>) -> String {
        dt.with_timezone(&self.timezone)
            .format("%Y-%m-%dT%H:%M%:z")
            .to_string()
    }
}

pub fn compute_window(
    tz: Tz,
    now: DateTime<Utc>,
    weekly: bool,
    daily: bool,
    day: Option<NaiveDate>,
    start: Option<&str>,
    end: Option<&str>,
) -> Result<Window> {
    let midnight = |day: NaiveDate| {
        let local = day.and_hms_opt(0, 0, 0).context("invalid date")?;
        safe_local_datetime(tz, local).context("local date has no representable midnight")
    };
    let today = checked_with_tz(now, tz)?.date_naive();
    let date = match day {
        Some(d) => d,
        None => today
            .checked_sub_days(Days::new(if weekly { 7 } else { 1 }))
            .context("default window date out of range")?,
    };
    let first = if weekly {
        date.checked_sub_days(Days::new(u64::from(date.weekday().num_days_from_monday())))
            .context("weekly start date out of range")?
    } else {
        date
    };
    let lo = match start {
        Some(s) => parse_iso(s, tz).with_context(|| format!("invalid window date: {s}"))?,
        None => midnight(first)?,
    };
    let hi = match end {
        Some(s) => parse_iso(s, tz).with_context(|| format!("invalid window date: {s}"))?,
        None => {
            let default_end = first
                .checked_add_days(Days::new(if weekly { 7 } else { 1 }))
                .context("window end date out of range")?;
            midnight(default_end)?
        }
    };
    let _ = checked_with_tz(lo, tz)?;
    let _ = checked_with_tz(hi, tz)?;
    ensure!(lo < hi, "bad window {lo} → {hi}");
    let label = if !weekly && !daily && day.is_none() && start.is_some() && end.is_some() {
        let hi_prev = hi
            .checked_sub_signed(Delta::microseconds(1))
            .context("window end date out of range")?;
        checked_with_tz(hi_prev, tz)?.date_naive().to_string()
    } else if weekly {
        let week_end = first
            .checked_add_days(Days::new(6))
            .context("weekly end date out of range")?;
        format!("{week_end}-weekly")
    } else {
        first.to_string()
    };
    Ok(Window {
        start: lo,
        end: hi,
        label,
        timezone: tz,
    })
}

pub fn load_candidates_jsonl(dir: &Path) -> Result<Vec<Cand>> {
    let file = dir.join("candidates.jsonl");
    fs::read_to_string(&file)
        .with_context(|| format!("read {}", file.display()))?
        .lines()
        .enumerate()
        .filter(|(_, line)| !line.trim().is_empty())
        .map(|(i, line)| {
            serde_json::from_str(line).with_context(|| format!("{} line {}", file.display(), i + 1))
        })
        .collect()
}

pub fn load_preferences(path: &Path) -> BTreeMap<String, i32> {
    fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str::<BTreeMap<String, Value>>(&s).ok())
        .and_then(|map| {
            map.into_iter()
                .map(|(k, v)| {
                    Some((
                        k,
                        v.as_i64()
                            .and_then(|n| i32::try_from(n).ok())
                            .or_else(|| v.as_str()?.parse().ok())?,
                    ))
                })
                .collect()
        })
        .unwrap_or_else(|| {
            ["agents", "training", "reasoning", "evals", "inference"]
                .into_iter()
                .map(|s| (s.into(), 1))
                .collect()
        })
}

pub fn status(c: &Cand) -> &str {
    match &c.in_ledger {
        InLedger::Status(s) => s,
        InLedger::Flag(_) => "",
    }
}

pub fn arxiv_id(c: &Cand) -> Option<&str> {
    c.extra
        .get("arxiv_id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
}

pub fn is_hf_daily(c: &Cand) -> bool {
    c.source == "hf_daily" || c.also_in.iter().any(|s| s == "hf_daily")
}

pub fn format_published_short(c: &Cand) -> String {
    c.published
        .as_deref()
        .and_then(|s| s.get(5..16))
        .unwrap_or_default()
        .replace('T', " ")
}

pub fn ledger_status<'a>(ledger: &BTreeMap<String, &'a str>, row: &Cand) -> Option<&'a str> {
    ledger
        .get(&candidate_key(row))
        .or_else(|| ledger.get(&format!("t:{}", norm_title(&row.title))))
        .copied()
}

pub fn candidate_key(c: &Cand) -> String {
    arxiv_id(c).map_or_else(|| canon_url(&c.url), |aid| format!("arxiv:{aid}"))
}

pub fn cross_references(cands: &[Cand]) -> BTreeMap<String, String> {
    let mut refs = BTreeMap::new();
    for c in cands.iter().filter(|c| c.channel != "paper") {
        for hit in ARXIV_ID.captures_iter(&format!("{} {} {}", c.url, c.title, c.summary)) {
            refs.entry(hit[1].to_owned())
                .or_insert_with(|| c.source.clone());
        }
    }
    refs
}

pub fn fmt_label(lang: Lang, key: &str, fields: &[(&str, &str)]) -> String {
    fields
        .iter()
        .fold(ft(lang, key).to_owned(), |label, (key, value)| {
            label.replace(&format!("{{{key}}}"), value)
        })
}

pub fn paper_signals(c: &Cand, xref: &BTreeMap<String, String>, lang: Lang) -> Vec<String> {
    let mut tags = Vec::new();
    if is_hf_daily(c) {
        let org = c
            .extra
            .get("org")
            .and_then(Value::as_str)
            .unwrap_or_default();
        tags.push(if org.is_empty() {
            "HF".into()
        } else {
            format!("HF·{}", short(org, 24))
        });
    }
    let others: Vec<_> = c
        .also_in
        .iter()
        .chain(std::iter::once(&c.source))
        .filter(|s| !matches!(s.as_str(), "arxiv" | "hf_daily"))
        .take(3)
        .cloned()
        .collect();
    if !others.is_empty() {
        tags.push(format!("{}{}", ft(lang, "sig_multi"), others.join(",")));
    }
    if let Some(source) = arxiv_id(c).and_then(|aid| xref.get(aid)) {
        tags.push(format!(
            "{}{}",
            ft(lang, "sig_mentioned"),
            short(source, 30)
        ));
    }
    if !status(c).is_empty() || matches!(c.in_ledger, InLedger::Flag(true)) {
        tags.push(ft(lang, "sig_ledger").into());
    }
    let text = format!("{} {}", c.title, c.summary);
    let matches: Vec<_> = PAPER_PATTERNS
        .iter()
        .filter(|(_, re)| re.is_match(&text))
        .take(2)
        .map(|(key, _)| ft(lang, key))
        .collect();
    if !matches.is_empty() {
        tags.push(format!("{}{}", ft(lang, "sig_kw"), matches.join("/")));
    }
    tags
}

pub(super) static AI_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)\b(a\.?i\.?|ai's|artificial intelligence|machine learning|deep learning|neural|llms?|gpt|chatgpt|openai|anthropic|claude|gemini|deepmind|grok|xai|mistral|llama|qwen|deepseek|kimi|moonshot|zhipu|glm|minimax|copilot|cursor|agentic|agents?|transformer|diffusion|inference|gpu|gpus|nvidia|tpu|cuda|h100|h200|b200|b300|gb200|gb300|blackwell|rubin|hbm|datacenter|data center|chatbot|reasoning model|frontier model|foundation model|robot|robotics|humanoid|embodied|hugging ?face|alignment|interpretability|superintelligence|agi|rlhf|fine-?tun\w*|pretrain\w*|token|benchmark|multimodal|text-to-\w+|world model|autonomous)\b|人工智能|大模型|智能体|模型|算力|芯片|机器人|具身|生成式|算法|AI|英伟达|推理|训练|开源|多模态|自动驾驶"#).unwrap()
});

pub(super) static PRERELEASE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?i)(alpha|beta|\brc\.?\d*\b|-rc|\.dev\d+|\bdev\d*\b|nightly|-pre\b|preview\.\d+|canary)"#,
    )
    .unwrap()
});

pub(super) static DERIV_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)(gguf|\bawq\b|gptq|exl[23]|-mlx|mlx-|\d+-?bit\b|nvfp4|mxfp4|-fp[48]\b|-int[48]\b|\bq\d_k|\bq\dk\b|-q\d\b|abliterat|uncensor|heretic|\bmerge|frankenmerge|-lora\b|quantiz)"#).unwrap()
});

pub(super) static SPAM_OWNER_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"^[a-z]+\d{4,}$|^[a-z]+[0-9]{2,}[a-z]+\d{2,}$"#).unwrap());

static TOPIC_PATTERNS: LazyLock<Vec<(&str, Regex)>> = LazyLock::new(|| {
    [
        ("harness", r#"(?i)harness|scaffold|agent framework|agent runtime|coding agent|computer[- ]use|tool[- ]use|tool calling|mcp\b|model context protocol|claude code|codex|skills?\b|workflow"#),
        ("rsi", r#"(?i)self[- ]improv|self[- ]evolv|recursive|rsi\b|automated (ai )?research|ai scientist|self[- ]play|self[- ]refin|meta[- ]learn|open[- ]ended|auto(mated)? ?ml"#),
        ("training", r#"(?i)reinforcement learning|\brl\b|rlvr|rlhf|grpo|ppo\b|dpo\b|reward|post[- ]training|pre[- ]?training|distill|fine[- ]?tun|sft\b|curriculum|scaling law|optimizer|data mixture|synthetic data|on[- ]policy|mixture[- ]of[- ]experts|\bmoe\b"#),
        ("inference", r#"(?i)inference|serving|speculative|kv[- ]?cache|quantiz|decoding|latency|throughput|vllm|sglang|llama\.cpp|long[- ]context|attention kernel"#),
        ("agents", r#"(?i)\bagents?\b|agentic|multi[- ]agent|planning|memory|browser|web agent|swe-bench|terminal-bench|tau.?bench"#),
        ("reasoning", r#"(?i)reasoning|chain[- ]of[- ]thought|\bcot\b|math|theorem|proof|test[- ]time"#),
        ("multimodal", r#"(?i)vision|image|video|audio|speech|tts\b|asr\b|multimodal|vlm|text-to-|diffusion|3d"#),
        ("robotics", r#"(?i)robot|embodied|humanoid|manipulation|locomotion|vla\b|autonomous driving|self-driving"#),
        ("safety", r#"(?i)safety|alignment|interpretab|mechanistic|jailbreak|red[- ]team|deception|sycophan|misalign|monitor|sabotage|honest|reward hacking|control\b|bio(risk|security)|cyber"#),
        ("evals", r#"(?i)benchmark|evaluation|\beval|leaderboard|arena"#),
        ("data", r#"(?i)dataset|corpus|data curation|data quality|benchmark data|annotation"#),
        ("infra", r#"(?i)gpu|tpu|cluster|datacenter|data center|chip|semiconductor|hbm|nvidia|amd|tsmc|compute|power|energy|interconnect|networking|cuda|kernel|distributed training|colossus|stargate"#),
        ("business", r#"(?i)raises?|funding|series [a-h]\b|valuation|acquir|acquisition|merger|ipo\b|revenue|investment|investor|layoff|deal\b|partnership|pricing"#),
        ("policy", r#"(?i)regulat|policy|law\b|legislat|executive order|congress|senate|eu ai act|ai act|copyright|lawsuit|court|export control|ban\b|government|ministry|网信办|监管|政策|法规"#),
        ("people", r#"(?i)joins|hired|hires|departs|leaves|steps down|appointed|ceo\b|chief scientist|co-?founder|离职|加入|任命"#),
        ("opensource", r#"(?i)open[- ]source|open[- ]weight|apache 2\.0|mit license|weights released|开源"#),
        ("product", r#"(?i)launch|rolls out|now available|release[sd]?\b|introduc|app\b|feature|pricing|plan\b|发布|上线"#),
    ]
    .into_iter()
    .map(|(key, pattern)| (key, Regex::new(pattern).unwrap()))
    .collect()
});

static PAPER_PATTERNS: LazyLock<Vec<(&str, Regex)>> = LazyLock::new(|| {
    [
        ("big_tech_report", r#"(?i)technical report|tech report"#),
        ("big_frontier", r#"(?i)\b(?:gpt-?\d|chatgpt|claude|gemini|llama-?\d|qwen ?\d|deepseek|kimi|glm-?\d|mistral|grok)\b"#),
        ("big_open", r#"(?i)open[- ]weights?|open[- ]source (?:model|llm|foundation model)|model family|we (?:release|open-?source)\b.{0,50}(?:model|weights|checkpoint)"#),
        ("big_scale", r#"(?i)\btrillion\b|scaling laws?"#),
        ("big_bench", r#"(?i)swe-?bench|terminal-?bench|arc-?agi|humanity.s last exam|frontiermath|\bgpqa\b|\bputnam\b|\bimo\b|erd[oő]s|open problem|solves? (?:an )?open"#),
        ("big_safety", r#"(?i)jailbreak|backdoor|alignment[- ]faking|scheming|sabotag|reward hacking|red[- ]team|sleeper agent|prompt injection"#),
    ]
    .into_iter()
    .map(|(key, pattern)| (key, Regex::new(pattern).unwrap()))
    .collect()
});

pub fn score_topics(c: &mut Cand, preferences: &BTreeMap<String, i32>) {
    let text = format!("{} {}", c.title, short(&c.summary, 400));
    let policy_in_title = c.title.to_lowercase().contains("policy");
    c.topics = TOPIC_PATTERNS
        .iter()
        .filter(|(key, rx)| {
            (c.kind != "paper"
                || (!matches!(*key, "product" | "business" | "people")
                    && (*key != "policy" || policy_in_title)))
                && rx.is_match(&text)
        })
        .map(|(key, _)| (*key).into())
        .collect();
    c.pref = c
        .topics
        .iter()
        .map(|key| preferences.get(key).copied().unwrap_or(0))
        .fold(0i32, i32::saturating_add);
}

pub(super) fn ai_ok(c: &Cand) -> bool {
    AI_RE.is_match(&format!("{} {}", c.title, short(&c.summary, 300)))
}

pub fn str_field<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or_default()
}

pub fn array(value: &Value) -> &[Value] {
    value.as_array().map_or(&[], Vec::as_slice)
}

pub struct SourceContext {
    pub window: Window,
    pub now: DateTime<Utc>,
    pub lang: Lang,
    pub use_state: bool,
    pub catchup: bool,
    pub daily_board_state: bool,
    pub wait_arxiv: Duration,
    pub summary_chars: usize,
    pub state: Mutex<FetchState>,
    pub notes: Mutex<Vec<String>>,
    pub http: SafeHttpClient,
    github_origin: Url,
    github_token: Option<String>,
    github_warned: AtomicBool,
    pub(super) reddit: tokio::sync::Mutex<()>,
}

impl SourceContext {
    pub fn new(window: Window, settings: &Settings, lang: Lang, state: FetchState) -> Self {
        Self {
            window,
            now: Utc::now(),
            lang,
            use_state: true,
            catchup: false,
            daily_board_state: true,
            wait_arxiv: Duration::ZERO,
            summary_chars: settings.summary_chars,
            state: Mutex::new(state),
            notes: Mutex::new(Vec::new()),
            http: SafeHttpClient::new(
                Duration::from_secs(settings.timeout),
                2,
                &settings.user_agent,
            ),
            github_origin: Url::parse("https://api.github.com/").unwrap(),
            github_token: ["GITHUB_TOKEN", "GH_TOKEN"]
                .into_iter()
                .filter_map(|k| std::env::var(k).ok())
                .map(|s| s.trim().to_owned())
                .find(|s| !s.is_empty()),
            github_warned: AtomicBool::new(false),
            reddit: tokio::sync::Mutex::new(()),
        }
    }

    pub fn with_github_token(mut self, token: Option<String>) -> Self {
        self.github_token = token.filter(|token| !token.trim().is_empty());
        self
    }

    pub(super) fn note(&self, note: String) {
        self.notes.lock().unwrap().push(note);
    }

    pub(super) fn date(&self, date: Option<DateTime<FixedOffset>>) -> Option<String> {
        date.map(|d| self.window.iso(d))
    }

    pub(super) async fn response(
        &self,
        url: &Url,
        accept: &str,
        user_agent: Option<&str>,
    ) -> Result<reqwest::Response> {
        let mut headers = HeaderMap::new();
        headers.insert(ACCEPT, HeaderValue::from_str(accept)?);
        if let Some(ua) = user_agent {
            headers.insert(reqwest::header::USER_AGENT, HeaderValue::from_str(ua)?);
        }
        for attempt in 0..3 {
            let response = self.http.get_with_headers(url, None, &headers).await?;
            if attempt == 2
                || !(response.status() == StatusCode::TOO_MANY_REQUESTS
                    || response.status().is_server_error())
            {
                return Ok(response);
            }
            tokio::time::sleep(Duration::from_secs(2 + 3 * attempt)).await;
        }
        unreachable!("the last attempt always returns")
    }

    pub(super) async fn json(&self, url: &Url) -> Result<Value> {
        let resp = require_ok(self.response(url, "application/json", None).await?)?;
        let bytes = read_bytes_limited(resp, MAX_BODY_BYTES).await?;
        Ok(serde_json::from_slice(&bytes)?)
    }

    pub(super) async fn html(&self, url: &Url, ua: Option<&str>) -> Result<Document> {
        let response = require_ok(self.response(url, "text/html", ua).await?)?;
        let text = read_text_limited(response, MAX_BODY_BYTES).await?;
        Document::parse_strict(&text)
    }

    pub(super) async fn gh_api(&self, path: &str, params: &[(&str, &str)]) -> Result<Value> {
        let url = endpoint(self.github_origin.join(path)?, params);
        let mut headers = HeaderMap::new();
        headers.insert(
            ACCEPT,
            HeaderValue::from_static("application/vnd.github+json"),
        );
        headers.insert(
            "x-github-api-version",
            HeaderValue::from_static("2022-11-28"),
        );
        let bearer = self
            .github_token
            .as_deref()
            .map(|token| (&self.github_origin, token));
        for attempt in 0..2 {
            let response = self.http.get_with_headers(&url, bearer, &headers).await?;
            let code = response.status();
            if matches!(code.as_u16(), 403 | 429) {
                let remaining = response
                    .headers()
                    .get("x-ratelimit-remaining")
                    .is_some_and(|r| r == "0");
                let body = read_text_limited(response, 64 * 1024)
                    .await
                    .unwrap_or_default();
                let body = short(&body, 300).to_ascii_lowercase();
                let limited = code.as_u16() == 429
                    || remaining
                    || body.contains("rate limit")
                    || body.contains("secondary rate");
                let authenticated = bearer.is_some();
                if !self.github_warned.swap(true, Ordering::Relaxed) {
                    self.note(fmt_label(
                        self.lang,
                        if authenticated {
                            "gh_rate_auth"
                        } else {
                            "gh_rate_unauth"
                        },
                        &[("code", code.as_str())],
                    ));
                }
                let detail = if limited {
                    "rate limit"
                } else {
                    "forbidden/rate limit"
                };
                let hint = if authenticated {
                    "check GITHUB_TOKEN/GH_TOKEN"
                } else {
                    "set GITHUB_TOKEN or GH_TOKEN"
                };
                bail!("HTTP {} ({detail}; {hint})", code.as_u16());
            }
            if attempt == 0 && code.is_server_error() {
                tokio::time::sleep(Duration::from_secs(2)).await;
                continue;
            }
            let bytes = read_bytes_limited(require_ok(response)?, MAX_BODY_BYTES).await?;
            return Ok(serde_json::from_slice(&bytes)?);
        }
        unreachable!("the last attempt always returns")
    }
}

pub(super) fn require_ok(response: reqwest::Response) -> Result<reqwest::Response> {
    ensure!(
        response.status() == StatusCode::OK,
        "HTTP {}",
        response.status().as_u16()
    );
    Ok(response)
}

pub(super) fn endpoint(mut url: Url, params: &[(&str, &str)]) -> Url {
    if !params.is_empty() {
        url.query_pairs_mut().extend_pairs(params);
    }
    url
}

pub(super) fn source_url(source: &SourceSpec) -> Result<Url> {
    Ok(Url::parse(
        source.url.as_deref().context("missing source URL")?,
    )?)
}

pub(super) fn candidate(
    ctx: &SourceContext,
    src: &SourceSpec,
    title: impl Into<String>,
    url: impl Into<String>,
    date: Option<DateTime<FixedOffset>>,
    summary: impl Into<String>,
) -> Cand {
    Cand {
        title: title.into(),
        url: url.into(),
        source: src.id.clone(),
        channel: src.channel.clone(),
        kind: src.kind.clone(),
        published: ctx.date(date),
        summary: summary.into(),
        ..Cand::default()
    }
}

pub(super) fn extra(c: &mut Cand, data: Value) {
    c.extra = data.as_object().expect("candidate metadata object").clone();
}

pub(super) fn first_value<'a>(first: &'a str, second: &'a str) -> &'a str {
    if first.is_empty() {
        second
    } else {
        first
    }
}

pub(super) fn record_errors(ctx: &SourceContext, label: &str, errors: &[String], limit: usize) {
    if !errors.is_empty() {
        ctx.note(format!(
            "{label} errors ({}): {}",
            errors.len(),
            errors[..errors.len().min(limit)].join("; ")
        ));
    }
}
