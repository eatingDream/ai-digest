mod page;
mod weekly;

pub use page::{page_text, pages, pages_with_client, PageArgs};
pub use weekly::{weekly_late, WeeklyArgs, WeeklyArguments};

use std::{
    collections::{BTreeMap, HashSet},
    fmt::Write,
    fs,
    path::{Path, PathBuf},
    sync::LazyLock,
};

use anyhow::{Context, Result};
use chrono::{DateTime, NaiveDate};
use clap::Args;
use regex::Regex;
use serde::Serialize;
use serde_json::{Map, Value};

use crate::fetch::sources::{
    array, arxiv_id, fmt_label, format_published_short, load_candidates_jsonl, parse_dt, short,
    status, str_field,
};
use crate::i18n::{ft, Lang, CHECK_CANDS_STRONG_TIER_WORDS};
use crate::ledger::load_ledger_keys;
use crate::model::{atomic_write_text, clean_text, Cand, DigestPaths, InLedger};

#[derive(Args, Debug)]
pub struct CandArgs {
    #[arg(required = true, value_name = "KEY")]
    pub keys: Vec<String>,
    #[arg(long = "dir", value_name = "DIR")]
    pub dirs: Vec<PathBuf>,
    #[arg(long)]
    pub since: Option<NaiveDate>,
    #[arg(long, default_value_t = 500)]
    pub chars: usize,
    #[arg(long, default_value_t = 3)]
    pub max: usize,
    #[arg(long, global = true)]
    pub lang: Option<String>,
}

fn dirs_under(path: &Path) -> Vec<PathBuf> {
    let mut dirs: Vec<_> = fs::read_dir(path)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .map(|e| e.path())
        .collect();
    dirs.sort_unstable();
    dirs
}

pub(super) fn day_fetch_dirs(path: &Path, archives: bool) -> Vec<PathBuf> {
    let mut dirs = vec![path.join("fetch"), path.join("fetch-extra")];
    if archives {
        dirs.extend(dirs_under(path).into_iter().filter(|p| {
            p.file_name()
                .is_some_and(|n| n.to_string_lossy().starts_with("fetch-prev-"))
        }));
    }
    dirs
}

pub(super) fn rows_if_present(path: &Path) -> Result<Vec<Cand>> {
    if path.join("candidates.jsonl").try_exists()? {
        load_candidates_jsonl(path)
    } else {
        Ok(Vec::new())
    }
}

pub fn candidate_lookup(args: &CandArgs, paths: &DigestPaths, lang: Lang) -> Result<String> {
    let mut dirs = args.dirs.clone();
    if dirs.is_empty() || args.since.is_some() {
        let runs = dirs_under(&paths.runs);
        let days: Vec<_> = runs
            .iter()
            .filter_map(|p| {
                let name = p.file_name()?.to_str()?;
                let day = name.parse::<NaiveDate>().ok()?;
                Some((day, p))
            })
            .collect();
        dirs = if let Some(since) = args.since {
            let mut dirs: Vec<_> = days
                .into_iter()
                .filter(|(day, _)| *day >= since)
                .flat_map(|(_, p)| {
                    let mut dirs = day_fetch_dirs(p, true);
                    dirs.rotate_left(2);
                    dirs
                })
                .collect();
            let weekly = runs.iter().rev().find(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .and_then(|n| n.strip_suffix("-weekly"))
                    .is_some_and(|n| n.parse::<NaiveDate>().is_ok())
                    && p.join("fetch").is_dir()
            });
            if let Some(w) = weekly {
                dirs.push(w.join("fetch"));
            }
            dirs
        } else {
            days.last()
                .map(|(_, p)| day_fetch_dirs(p, false))
                .unwrap_or_default()
        };
    }
    let mut data = Vec::new();
    for dir in &dirs {
        match rows_if_present(dir) {
            Ok(rows) => data.extend(rows),
            Err(error) => eprintln!("error: {error:#}"),
        }
    }
    let mut out = String::new();
    for key in &args.keys {
        let k = key.trim_start_matches('#').to_lowercase();
        let mut hits: Vec<_> = data
            .iter()
            .filter(|r| r.id.starts_with(&k) || arxiv_id(r) == Some(k.as_str()))
            .collect();
        if hits.is_empty() {
            hits = data
                .iter()
                .filter(|r| {
                    r.title.to_lowercase().contains(&k) || r.url.to_lowercase().contains(&k)
                })
                .collect();
        }
        if dirs.len() > 2 {
            let mut seen = HashSet::new();
            hits.reverse();
            hits.retain(|r| seen.insert(&r.title));
            hits.reverse();
        }
        if hits.is_empty() {
            writeln!(out, "## {key}: {}", ft(lang, "c_nomatch"))?;
        }
        for r in hits.iter().take(args.max) {
            let mut flags = vec![
                format!("[{}]", r.pref),
                if r.also_in.is_empty() {
                    r.source.clone()
                } else {
                    format!("{}+{}", r.source, r.also_in.join(","))
                },
                format_published_short(r),
            ];
            if status(r) == "pushed" {
                flags.push(ft(lang, "c_pushed").into());
            } else if !status(r).is_empty() || matches!(r.in_ledger, InLedger::Flag(true)) {
                flags.push(ft(lang, "c_seen").into());
            }
            for (field, key) in [
                ("date_unknown", "c_date_unknown"),
                ("discovery_only", "c_discovery"),
            ] {
                if r.extra.get(field).and_then(Value::as_bool) == Some(true) {
                    flags.push(ft(lang, key).into());
                }
            }
            writeln!(
                out,
                "## {}\n   {}\n   {}",
                r.title,
                flags.join(" · "),
                r.url
            )?;
            for key in ["github", "project", "hn"] {
                if let Some(value) = r
                    .extra
                    .get(key)
                    .and_then(Value::as_str)
                    .filter(|v| !v.is_empty())
                {
                    writeln!(out, "   {key}: {value}")?;
                }
            }
            if !r.authors.is_empty() {
                writeln!(
                    out,
                    "{}{}{}",
                    ft(lang, "c_authors"),
                    r.authors[..r.authors.len().min(4)].join(", "),
                    if r.authors.len() > 4 {
                        ft(lang, "c_et_al")
                    } else {
                        ""
                    }
                )?;
            }
            if !r.summary.is_empty() {
                writeln!(
                    out,
                    "   {}",
                    short(&r.summary, args.chars).replace('\n', " ")
                )?;
            }
        }
        if hits.len() > args.max {
            writeln!(
                out,
                "{}",
                fmt_label(
                    lang,
                    "c_more",
                    &[("n", &(hits.len() - args.max).to_string())]
                )
            )?;
        }
    }
    Ok(out)
}

#[derive(Args, Debug)]
pub struct CheckArgs {
    pub path: PathBuf,
    #[arg(long)]
    pub finalize: bool,
    #[arg(long = "dir", value_name = "DIR")]
    pub dirs: Vec<PathBuf>,
    #[arg(long)]
    pub json: bool,
    #[arg(long, global = true)]
    pub lang: Option<String>,
}

#[derive(Debug, Default, Serialize)]
pub struct CheckResult {
    pub ok: bool,
    pub n: usize,
    pub strong: usize,
    pub weak: usize,
    pub pushed: usize,
    pub unknown: Vec<String>,
    pub duplicates: Vec<String>,
    pub malformed: Vec<String>,
    pub problems: Vec<String>,
    pub r#final: Option<PathBuf>,
}

static CHECK_LINE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^- (?:[★☆] )?(\d{4}\.\d{4,5})\b").unwrap());
static DATED_RUN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?:^|/)runs/(\d{4}-\d{2}-\d{2})/").unwrap());

pub fn check_candidates(args: &CheckArgs, paths: &DigestPaths, lang: Lang) -> Result<CheckResult> {
    let path = std::path::absolute(&args.path)?;
    let mut result = CheckResult::default();
    let input = match fs::read_to_string(&path) {
        Ok(input) => input,
        Err(e) if args.json => {
            result.problems.push(format!("{}: {e}", path.display()));
            return Ok(result);
        }
        Err(e) => return Err(e).with_context(|| format!("read {}", path.display())),
    };
    let dirs = if args.dirs.is_empty() {
        DATED_RUN
            .captures(&path.to_string_lossy())
            .map(|m| day_fetch_dirs(&paths.runs.join(&m[1]), false))
            .unwrap_or_default()
    } else {
        args.dirs.clone()
    };
    let mut known = BTreeMap::new();
    let ledger = load_ledger_keys(&paths.ledger).unwrap_or_default();
    for dir in dirs {
        for row in rows_if_present(&dir)? {
            if let Some(aid) = arxiv_id(&row) {
                let pushed = ledger
                    .get(&format!("arxiv:{aid}"))
                    .copied()
                    .map_or_else(|| status(&row) == "pushed", |s| s == "pushed");
                known.insert(aid.to_owned(), pushed);
            }
        }
    }
    let mut strong = false;
    let mut counts = BTreeMap::new();
    for line in input.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty()
            || trimmed.starts_with('#')
            || trimmed.starts_with('>')
            || trimmed == "---"
        {
            if let Some(tier) = line.strip_prefix("## ") {
                let tier = tier.to_lowercase();
                strong = CHECK_CANDS_STRONG_TIER_WORDS
                    .iter()
                    .any(|word| tier.contains(word));
            }
            continue;
        }
        let Some(m) = CHECK_LINE.captures(line) else {
            result.malformed.push(trimmed.to_owned());
            continue;
        };
        let aid = m[1].to_owned();
        result.n += 1;
        if strong {
            result.strong += 1;
        } else {
            result.weak += 1;
        }
        match known.get(&aid) {
            Some(true) => result.pushed += 1,
            Some(false) => {}
            None => result.unknown.push(aid.clone()),
        }
        *counts.entry(aid).or_insert(0) += 1;
    }
    result.duplicates = counts
        .into_iter()
        .filter_map(|(id, n)| (n > 1).then_some(id))
        .collect();
    for (key, ids) in [
        ("cc_bad_unknown", &result.unknown),
        ("cc_bad_dup", &result.duplicates),
    ] {
        if !ids.is_empty() {
            result.problems.push(format!(
                "{}{}",
                ft(lang, key),
                ids[..ids.len().min(10)].join(" ")
            ));
        }
    }
    if !result.malformed.is_empty() {
        result.problems.push(format!(
            "malformed lines ({}): {}",
            result.malformed.len(),
            result.malformed[..result.malformed.len().min(3)].join(" | ")
        ));
    }
    if !(10..=60).contains(&result.n) {
        result.problems.push(fmt_label(
            lang,
            "cc_bad_count",
            &[("n", &result.n.to_string())],
        ));
    }
    result.ok = result.problems.is_empty();
    if result.ok && args.finalize {
        let dest = path
            .to_str()
            .and_then(|s| s.strip_suffix(".tmp"))
            .map_or_else(|| path.clone(), PathBuf::from);
        if dest != path {
            fs::rename(path, &dest)?;
        }
        result.r#final = Some(dest);
    }
    Ok(result)
}

impl CheckResult {
    pub fn display(&self, lang: Lang) -> String {
        let mut msg = format!(
            "{} n={} ({} {} / {} {}) {} {} {} {} {} {}",
            if self.ok { "OK" } else { "PROBLEM" },
            self.n,
            ft(lang, "cc_strong"),
            self.strong,
            ft(lang, "cc_weak"),
            self.weak,
            ft(lang, "cc_pushed"),
            self.pushed,
            ft(lang, "cc_unknown"),
            self.unknown.len(),
            ft(lang, "cc_dup"),
            self.duplicates.len()
        );
        if !self.problems.is_empty() {
            msg.push_str(&format!("\n  {}", self.problems.join("\n  ")));
        }
        if let Some(path) = &self.r#final {
            msg.push_str(&format!(" → {}", path.display()));
        }
        msg
    }
}

#[derive(Args, Debug)]
pub struct XparseArgs {
    #[arg(required = true, value_name = "LABEL=PATH")]
    pub inputs: Vec<String>,
    #[arg(long, default_value_t = 200)]
    pub chars: usize,
    #[arg(long)]
    pub out: Option<PathBuf>,
    #[arg(long, global = true)]
    pub lang: Option<String>,
}

pub fn x_json(input: &str) -> Option<Value> {
    static PREFIX: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"\{\s*"(?:data|meta|includes|results|news|errors|error|title)""#).unwrap()
    });
    PREFIX.find_iter(input).find_map(|m| {
        serde_json::Deserializer::from_str(&input[m.start()..])
            .into_iter::<Value>()
            .next()?
            .ok()
    })
}

fn x_load(filename: &str) -> Option<Value> {
    let path = Path::new(filename);
    let open = || {
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let prefix = path.file_name()?.to_str()?;
        let mut options: Vec<_> = fs::read_dir(parent)
            .ok()?
            .filter_map(Result::ok)
            .filter(|e| {
                e.file_name()
                    .to_str()
                    .is_some_and(|s| s.starts_with(prefix))
                    && e.path().is_file()
            })
            .map(|e| e.path())
            .collect();
        options.sort_unstable();
        fs::read(options.first()?).ok()
    };
    let bytes = fs::read(path).ok().or_else(open)?;
    x_json(&String::from_utf8_lossy(&bytes))
}

fn x_value(value: &Value) -> Option<String> {
    value
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| value.is_number().then(|| value.to_string()))
}

fn x_time(value: &Value, timezone: chrono_tz::Tz) -> String {
    let ts = x_value(value).and_then(|s| {
        if let Ok(n) = s.parse::<f64>() {
            if !n.is_finite() || n.abs() >= i64::MAX as f64 {
                return None;
            }
            let n = if n > 1e11 { n / 1000.0 } else { n };
            DateTime::from_timestamp(n.floor() as i64, 0).map(|d| d.fixed_offset())
        } else {
            parse_dt(&s)
        }
    });
    ts.map_or_else(
        || "?".into(),
        |d| d.with_timezone(&timezone).format("%m-%d %H:%M").to_string(),
    )
}

fn first_object_array(obj: &Map<String, Value>) -> Option<&[Value]> {
    obj.values()
        .map(array)
        .find(|a| a.first().is_some_and(Value::is_object))
}

pub fn xparse(args: &XparseArgs, lang: Lang, timezone: chrono_tz::Tz) -> Result<String> {
    static LINK: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"https?://\S+").unwrap());
    let mut counts = Vec::new();
    let mut seen_id = HashSet::new();
    let mut seen_text = HashSet::new();
    let mut trunc = Vec::new();
    let mut lines = Vec::new();
    for (i, spec) in args.inputs.iter().enumerate() {
        let fallback = format!("F{}", i + 1);
        let (label, path) = spec
            .split_once('=')
            .filter(|(_, p)| !p.is_empty())
            .unwrap_or((&fallback, spec));
        let Some(doc) = x_load(path) else {
            counts.push(format!("{label}={}", ft(lang, "xp_parse_fail")));
            continue;
        };
        let empty = Value::Null;
        let data_val = ["data", "results"]
            .into_iter()
            .filter_map(|k| doc.get(k))
            .find(|v| {
                v.as_array().is_some_and(|a| !a.is_empty())
                    || v.as_object().is_some_and(|m| !m.is_empty())
            })
            .unwrap_or(&empty);
        let mut data = if let Some(object) = data_val.as_object() {
            first_object_array(object).unwrap_or_else(|| std::slice::from_ref(data_val))
        } else {
            array(data_val)
        };
        if data.is_empty() {
            data = doc
                .as_object()
                .and_then(first_object_array)
                .unwrap_or_default();
        }
        let users: BTreeMap<_, _> = array(&doc["includes"]["users"])
            .iter()
            .filter_map(|u| Some((x_value(&u["id"])?, str_field(u, "username"))))
            .collect();
        counts.push(format!("{label}={}", data.len()));
        if let Some(next) = x_value(&doc["meta"]["next_token"]) {
            let oldest = data
                .iter()
                .filter_map(|p| x_value(&p["created_at"]).map(|s| (s, &p["created_at"])))
                .min_by(|a, b| a.0.cmp(&b.0))
                .map_or_else(|| "?".into(), |(_, d)| x_time(d, timezone));
            trunc.push(format!(
                "{label}({}, next_token={next})",
                fmt_label(lang, "xp_oldest", &[("t", &oldest)])
            ));
        }
        for post in data.iter().filter(|p| p.is_object()) {
            let id = ["id", "rest_id", "post_id"]
                .into_iter()
                .find_map(|k| x_value(&post[k]))
                .unwrap_or_default();
            if !id.is_empty() && !seen_id.insert(id.clone()) {
                continue;
            }
            let text = ["text", "title", "summary"]
                .into_iter()
                .map(|k| str_field(post, k))
                .find(|s| !s.is_empty())
                .unwrap_or_default();
            let bare = LINK.replace_all(text, "");
            let bare = bare.trim();
            if bare.chars().count() < 25 || bare.starts_with('@') || bare.starts_with("RT @") {
                continue;
            }
            let norm: String = bare
                .to_lowercase()
                .chars()
                .filter(|c| c.is_alphanumeric() || *c == '_')
                .take(70)
                .collect();
            if !seen_text.insert(norm) {
                continue;
            }
            let time = ["created_at", "last_updated_at_ms"]
                .into_iter()
                .find(|k| x_value(&post[*k]).is_some())
                .map_or_else(|| "?".into(), |k| x_time(&post[k], timezone));
            let mut url = str_field(post, "url").replace("https://x.com/", "x.com/");
            if url.is_empty() && !id.is_empty() {
                let user = x_value(&post["author_id"])
                    .and_then(|author| users.get(&author).copied())
                    .filter(|s| !s.is_empty())
                    .unwrap_or("i");
                url = format!("x.com/{user}/status/{id}");
            }
            lines.push(format!(
                "[{label}] {time} {url} | {}",
                short(&clean_text(bare), args.chars)
            ));
        }
    }
    let counts = counts.join(" ");
    let warning = if trunc.is_empty() {
        String::new()
    } else {
        format!("{}{}\n", ft(lang, "xp_trunc"), trunc.join("; "))
    };
    let out = format!("{counts}\n{warning}{}", lines.join("\n"));
    if let Some(file) = &args.out {
        let report = fmt_label(
            lang,
            "xp_wrote",
            &[
                ("counts", &counts),
                ("out", &file.to_string_lossy()),
                ("n", &lines.len().to_string()),
                ("bytes", &out.len().to_string()),
            ],
        );
        if let Err(error) = atomic_write_text(file, &format!("{out}\n")) {
            eprintln!("error: {error:#}");
            return Ok(format!("{out}\n"));
        }
        Ok(format!("{report}\n{warning}"))
    } else {
        Ok(format!("{out}\n"))
    }
}
