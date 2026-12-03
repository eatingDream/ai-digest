use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Write,
    fs,
    sync::LazyLock,
};

use anyhow::{Context, Result};
use chrono::{DateTime, Datelike, Days, Duration as Delta, NaiveDate, Utc};
use clap::Args;
use regex::Regex;
use serde_json::Value;

use super::{day_fetch_dirs, rows_if_present};
use crate::fetch::sources::{
    arxiv_id, candidate_key, fmt_label, format_published_short, ledger_status, parse_dt, short,
    str_field, ARXIV_ID,
};
use crate::i18n::{ft, Lang};
use crate::ledger::load_ledger_keys;
use crate::model::{canon_url, clean_text, Cand, DigestPaths};

static BIG_ORG: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)google|deepmind|openai|anthropic|\bmeta\b|fair\b|microsoft|nvidia|apple|amazon|\baws\b|bytedance|\bseed\b|alibaba|qwen|tongyi|tencent|hunyuan|deepseek|moonshot|kimi|zhipu|z\.ai|minimax|xiaomi|baidu|huawei|mistral|allen|\bai2\b|stanford|\bmit\b|massachusetts institute|berkeley|carnegie|princeton|tsinghua|peking|oxford|cambridge|\beth\b|epfl|toronto|mila|inclusionai|ant group|shanghai ai|sakana|cohere|\bxai\b|\bibm\b|samsung|naver|kuaishou|kling|meituan|sensetime|stepfun|skywork|openbmb|longcat|internlm|thinking machines|together ai|hugging ?face|databricks|snowflake|salesforce|adobe|\bintel\b|\bamd\b|qualcomm|\btii\b|\bntu\b|nanyang|national university of singapore|kaist|tokyo|riken"#).unwrap()
});

#[derive(Args, Debug)]
pub struct WeeklyArgs {
    #[arg(long)]
    pub day: Option<NaiveDate>,
    #[arg(long, requires = "end")]
    pub start: Option<NaiveDate>,
    #[arg(long, requires = "start")]
    pub end: Option<NaiveDate>,
    #[arg(long, default_value_t = 0)]
    pub chars: usize,
    #[arg(long, default_value_t = 40)]
    pub max: usize,
    #[arg(long, default_value_t = 15)]
    pub max_np: usize,
    #[arg(long)]
    pub all: bool,
    #[arg(long, global = true)]
    pub lang: Option<String>,
}

struct WeeklyPaper {
    item: Cand,
    first: NaiveDate,
    hf_days: BTreeSet<NaiveDate>,
    other: BTreeSet<String>,
    ledger: &'static str,
    org: String,
}

fn month_day(date: NaiveDate) -> String {
    date.format("%m-%d").to_string()
}

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct WeeklyArguments(#[source] anyhow::Error);

pub fn weekly_late(
    args: &WeeklyArgs,
    paths: &DigestPaths,
    lang: Lang,
    now: DateTime<Utc>,
) -> Result<String> {
    let (start, end) = match args.start.zip(args.end) {
        Some(pair) => pair,
        None => {
            let day = match args.day {
                Some(d) => d,
                None => now
                    .with_timezone(&paths.timezone)
                    .date_naive()
                    .checked_sub_days(Days::new(7))
                    .context("weekly date out of range")
                    .map_err(WeeklyArguments)?,
            };
            let m = day
                .checked_sub_days(Days::new(u64::from(day.weekday().num_days_from_monday())))
                .context("weekly start date out of range")
                .map_err(WeeklyArguments)?;
            let s = m
                .checked_add_days(Days::new(6))
                .context("weekly end date out of range")
                .map_err(WeeklyArguments)?;
            (m, s)
        }
    };
    if start > end {
        return Err(WeeklyArguments(anyhow::anyhow!("invalid weekly date range")).into());
    }
    let mut files = Vec::new();
    let mut have = Vec::new();
    let mut missing = Vec::new();
    for date in start.iter_days().take_while(|d| *d <= end) {
        let mut found = false;
        for dir in day_fetch_dirs(&paths.runs.join(date.to_string()), true) {
            if dir.join("candidates.jsonl").is_file() {
                files.push((date, dir));
                found = true;
            }
        }
        if found {
            have.push(date.to_string());
        } else {
            missing.push(date.to_string());
        }
    }
    let gap = paths.runs.join(format!("{end}-weekly")).join("fetch");
    if let Some((lo, hi, day)) = fs::read_to_string(gap.join("report.json"))
        .ok()
        .and_then(|s| {
            let value: Value = serde_json::from_str(&s).ok()?;
            let (s, e) = (
                str_field(&value, "window_start"),
                str_field(&value, "window_end"),
            );
            let span = parse_dt(e)? - parse_dt(s)?;
            (span >= Delta::zero() && span < Delta::days(2)).then_some((
                s.get(5..16)?.to_owned(),
                e.get(5..16)?.to_owned(),
                s.get(..10)?.parse().ok()?,
            ))
        })
    {
        files.push((day, gap));
        have.push(format!(
            "{end}-weekly({})",
            fmt_label(lang, "wl_gap", &[("start", &lo), ("end", &hi)])
        ));
    }
    let ledger = load_ledger_keys(&paths.ledger)?;
    let core = ["lab", "policy", "research_blog"];
    let extra = ["tooling", "newsletter", "podcast"];
    let mut papers = BTreeMap::new();
    let mut nonpapers = BTreeMap::new();
    let mut xref = BTreeMap::<String, Vec<String>>::new();
    for (day, dir) in files {
        for row in rows_if_present(&dir)? {
            let history = ledger_status(&ledger, &row).unwrap_or_default();
            if row.channel != "paper" {
                for hit in
                    ARXIV_ID.captures_iter(&format!("{} {} {}", row.url, row.title, row.summary))
                {
                    xref.entry(hit[1].into()).or_default().push(format!(
                        "{}:{}",
                        row.source,
                        short(&row.title, 40)
                    ));
                }
                if core.contains(&row.channel.as_str()) || extra.contains(&row.channel.as_str()) {
                    nonpapers
                        .entry(canon_url(&row.url))
                        .or_insert((day, row, history));
                }
                continue;
            }
            let it = papers
                .entry(candidate_key(&row))
                .or_insert_with(|| WeeklyPaper {
                    item: row.clone(),
                    first: day,
                    hf_days: BTreeSet::new(),
                    other: BTreeSet::new(),
                    ledger: "",
                    org: String::new(),
                });
            it.first = it.first.min(day);
            it.item.pref = it.item.pref.max(row.pref).max(0);
            if it.item.summary.is_empty() {
                it.item.summary = row.summary;
            }
            for source in row.also_in.iter().chain(std::iter::once(&row.source)) {
                match source.as_str() {
                    "hf_daily" => {
                        it.hf_days.insert(day);
                        if it.org.is_empty() {
                            it.org = row
                                .extra
                                .get("org")
                                .and_then(Value::as_str)
                                .unwrap_or_default()
                                .into();
                        }
                    }
                    "arxiv" => {}
                    _ => {
                        it.other.insert(source.clone());
                    }
                }
            }
            if it.ledger.is_empty() || history == "pushed" {
                it.ledger = history;
            }
        }
    }
    let mut dropped = 0;
    let mut ranked = Vec::new();
    for (key, paper) in papers.into_iter().filter(|(_, p)| p.ledger != "pushed") {
        let hf_late = paper.hf_days.iter().find(|&&day| day > paper.first);
        let big = BIG_ORG.is_match(&paper.org);
        let org = if paper.org.is_empty() {
            String::new()
        } else {
            format!("·{}", short(&paper.org, 22))
        };
        let institution = if big { ft(lang, "wl_big_org") } else { "" };
        let mut signals = Vec::new();
        if let Some(&day) = hf_late {
            if paper.item.pref >= 2 || big || args.all {
                signals.push(format!(
                    "{}{org}{institution}",
                    fmt_label(lang, "wl_late_hf", &[("d", &month_day(day))])
                ));
            } else {
                dropped += 1;
            }
        } else if let Some(&day) = paper.hf_days.first() {
            if ((paper.item.pref >= 3 || big) && paper.ledger.is_empty()) || args.all {
                signals.push(format!(
                    "{}{org}{}{institution}",
                    fmt_label(lang, "wl_hf", &[("d", &month_day(day))]),
                    ft(lang, "wl_no_ledger")
                ));
            } else {
                dropped += 1;
            }
        }
        let late = hf_late.is_some() && !signals.is_empty();
        if !paper.other.is_empty() {
            let sources = paper
                .other
                .iter()
                .take(3)
                .cloned()
                .collect::<Vec<_>>()
                .join(",");
            signals.push(format!("{}{sources}", ft(lang, "sig_multi")));
        }
        let refs = key.strip_prefix("arxiv:").and_then(|id| xref.get(id));
        if let Some(refs) = refs {
            signals.push(format!(
                "{}{}",
                ft(lang, "sig_mentioned"),
                refs[..refs.len().min(2)].join("; ")
            ));
        }
        if !signals.is_empty()
            && (paper.ledger != "seen"
                || hf_late.is_some()
                || !paper.other.is_empty()
                || refs.is_some())
        {
            ranked.push((late, paper, signals.join("; ")));
        }
    }
    ranked.sort_by(|(a, p, _), (b, q, _)| {
        (
            std::cmp::Reverse(*a),
            std::cmp::Reverse(p.item.pref),
            p.first,
            &p.item.title,
        )
            .cmp(&(
                std::cmp::Reverse(*b),
                std::cmp::Reverse(q.item.pref),
                q.first,
                &q.item.title,
            ))
    });
    let all_np = nonpapers
        .values()
        .filter(|(_, _, ledger)| ledger.is_empty())
        .count();
    let mut nonpapers: Vec<_> = nonpapers
        .into_values()
        .filter(|(_, c, ledger)| {
            ledger.is_empty() && (args.all || c.pref >= 3 || core.contains(&c.channel.as_str()))
        })
        .collect();
    nonpapers.sort_by(|(ad, a, _), (bd, b, _)| {
        (&a.channel, ad, &a.title).cmp(&(&b.channel, bd, &b.title))
    });
    let mut out = String::new();
    writeln!(
        out,
        "{}",
        fmt_label(
            lang,
            "wl_title",
            &[("m", &start.to_string()), ("s", &end.to_string())]
        )
    )?;
    write!(out, "{}{}", ft(lang, "wl_sources"), have.join(", "))?;
    if !missing.is_empty() {
        write!(out, "{}{}", ft(lang, "wl_missing"), missing.join(", "))?;
    }
    writeln!(
        out,
        "\n{}\n",
        fmt_label(lang, "wl_hint", &[("m", &start.to_string())])
    )?;
    writeln!(
        out,
        "{}",
        fmt_label(lang, "wl_papers", &[("n", &ranked.len().to_string())])
    )?;
    for (_, paper, signals) in ranked.iter().take(args.max) {
        let c = &paper.item;
        let id = arxiv_id(c).unwrap_or(&c.url);
        let star = if paper.ledger == "seen" { "☆ " } else { "" };
        let weight = fmt_label(lang, "wl_weight", &[("n", &c.pref.to_string())]);
        let first = fmt_label(lang, "wl_first", &[("d", &month_day(paper.first))]);
        writeln!(
            out,
            "- {id} {star}{} {weight} {first}〔{signals}〕",
            short(&c.title, 100)
        )?;
        if args.chars > 0 && !c.summary.is_empty() {
            writeln!(out, "  - {}", short(&clean_text(&c.summary), args.chars))?;
        }
    }
    for (key, count) in [
        ("wl_more", ranked.len().saturating_sub(args.max)),
        ("wl_dropped", dropped),
    ] {
        if count > 0 {
            writeln!(
                out,
                "{}",
                fmt_label(lang, key, &[("n", &count.to_string())])
            )?;
        }
    }
    writeln!(
        out,
        "\n{}",
        fmt_label(
            lang,
            "wl_nonpaper",
            &[
                ("n", &nonpapers.len().to_string()),
                ("total", &all_np.to_string())
            ]
        )
    )?;
    let mut counts = BTreeMap::new();
    let mut cut = 0;
    for (day, c, _) in &nonpapers {
        let count = counts.entry(&c.channel).or_insert(0);
        if *count == 0 {
            writeln!(out, "### {}", c.channel)?;
        }
        *count += 1;
        if *count > args.max_np {
            cut += 1;
            continue;
        }
        let time = format_published_short(c);
        writeln!(
            out,
            "- {} {} | {} | {}",
            if time.is_empty() {
                month_day(*day)
            } else {
                time
            },
            c.source,
            short(&c.title, 90),
            c.url
        )?;
    }
    if cut > 0 {
        writeln!(
            out,
            "{}",
            fmt_label(lang, "wl_more_np", &[("n", &cut.to_string())])
        )?;
    }
    Ok(out)
}
