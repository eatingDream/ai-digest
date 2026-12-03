pub mod html;

pub use html::{parse_digest_html, parse_digest_html_with_lang};

use std::{
    collections::{BTreeMap, HashSet},
    sync::LazyLock,
};

use anyhow::{ensure, Context, Result};
use chrono::{Datelike, NaiveDate};
use pulldown_cmark::{Event, Options as MdOptions, Parser as MdParser, Tag, TagEnd};
use regex::Regex;

use crate::{
    i18n::{self, Lang},
    model::{
        Digest, Item, LinkItem, MustItem, Section, SectionEntry, ThemeItem, TocEntry, TocGroup,
    },
};

static ITEM: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^###\s+(🆕\s+)?([0-9]+(?:[–-][0-9]+)?)\.\s+(.*)$").unwrap());
static FIELD: LazyLock<Regex> = LazyLock::new(|| {
    let labels = i18n::LABEL_MAP
        .iter()
        .map(|(k, _)| regex::escape(k))
        .collect::<Vec<_>>()
        .join("|");
    Regex::new(&format!(r"^\*\*({labels})\s*[：:]\*\*\s*(.*)$")).unwrap()
});
static SHORT_DATE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"([0-9]{1,2})/([0-9]{1,2})").unwrap());
static LEAD_EMOJI: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^[\x{1F000}-\x{1FAFF}\u2190-\u21FF\u2300-\u27BF\u2B00-\u2BFF\uFE0F\u200D\s]+")
        .unwrap()
});
static TOC_SPLIT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\u3000+|\s{2,}").unwrap());
static TOC_ENTRY: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(🆕\s*)?([0-9]+(?:[–-][0-9]+)?)\.\s*(.+)$").unwrap());
static LIST: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(?:[0-9]+[.、)]|[-*+])\s+").unwrap());
static MUST_BOLD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?s)^\*\*(.+?)\*\*\s*(?:[（(]([^）)]+)[）)])?\s*[：:]\s*(.*)$").unwrap()
});
static MUST_PLAIN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?s)^(.+?)[：:]\s*(.*)$").unwrap());
static PARENS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[（(][^）)]+[）)]").unwrap());
static ANCHOR_SPLIT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[与：:]|\s+(?:and|&)\s+").unwrap());
static ANCHOR_TOKEN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[A-Za-z][A-Za-z0-9.\-_+]{3,}|[\u4e00-\u9fff]{3,}").unwrap());

pub fn parse_digest_md(md: &str, lang: Lang, fallback_year: Option<i32>) -> Result<Digest> {
    let input = md.replace("\r\n", "\n").replace('\r', "\n");
    let mut lines = input
        .lines()
        .take_while(|line| !i18n::DROPPED_MARKERS.contains(&line.trim()))
        .skip_while(|line| line.trim().is_empty())
        .peekable();
    let raw_title = lines
        .next()
        .context("empty markdown")?
        .trim()
        .trim_start_matches('#')
        .trim()
        .trim_matches('*')
        .trim();
    let (title, period) = match raw_title.rsplit_once('·') {
        Some((head, tail)) if tail.chars().any(|c| c.is_ascii_digit()) => (head, tail),
        Some((head, tail)) if !i18n::looks_weekly(tail) => (head, tail),
        _ => (raw_title, ""),
    };
    let weekly = i18n::looks_weekly(title);
    let mut digest = Digest {
        lang,
        title: title.trim().into(),
        period: period.trim().into(),
        weekly,
        dates: period_dates(
            period,
            fallback_year.unwrap_or_else(|| chrono::Local::now().year()),
        ),
        ..Digest::default()
    };
    let mut front = BTreeMap::<&str, Vec<&str>>::new();
    let mut current_front = None;
    let mut summary_lines: Vec<String> = Vec::new();
    let mut in_summary = false;
    while let Some(line) = lines.peek() {
        let s = line.trim();
        if ["## ", "### ", "#### "]
            .iter()
            .any(|prefix| s.starts_with(prefix))
        {
            break;
        }
        if current_front.is_none() {
            if let Some(quoted) = s.strip_prefix('>') {
                let q = quoted.trim();
                if let Some(rest) = strip_summary_prefix(q) {
                    in_summary = true;
                    if !rest.is_empty() {
                        summary_lines.push(rest.to_owned());
                    }
                    lines.next();
                    continue;
                } else if in_summary && !q.is_empty() {
                    summary_lines.push(q.to_owned());
                    lines.next();
                    continue;
                }
            } else if !s.is_empty() {
                in_summary = false;
            }
        }
        if !matches!(s, "---" | "") {
            if let Some((_, key)) = i18n::FRONT_BLOCKS
                .iter()
                .find(|(label, _)| *label == s.trim_matches('*').trim())
            {
                in_summary = false;
                current_front = Some(*key);
            } else if let Some(key) = current_front {
                front.entry(key).or_default().push(line);
            }
        }
        lines.next();
    }
    digest.summary = summary_lines.join(" ").trim().to_owned();
    parse_toc(&front.remove("toc").unwrap_or_default(), &mut digest);
    let mut current = None;
    let mut body = Vec::new();
    let mut ids = HashSet::new();
    for raw in lines {
        let line = raw.trim();
        let item = ITEM.captures(line);
        if line == "---" || line.starts_with("## ") || line.starts_with("#### ") || item.is_some() {
            finish_item(&mut digest.sections, current.take(), &mut body);
        }
        if line == "---" {
            continue;
        }
        if let Some(title) = line.strip_prefix("## ") {
            push_section(&mut digest.sections, title.trim(), &mut ids);
        } else if let Some(title) = line.strip_prefix("#### ") {
            if digest.sections.is_empty() {
                push_section(
                    &mut digest.sections,
                    i18n::t(lang, "sec_default_papers"),
                    &mut ids,
                );
            }
            digest
                .sections
                .last_mut()
                .unwrap()
                .entries
                .push(SectionEntry::Subheading(title.trim().into()));
        } else if let Some(m) = item {
            if digest.sections.is_empty() {
                push_section(
                    &mut digest.sections,
                    i18n::t(lang, "sec_default_items"),
                    &mut ids,
                );
            }
            let title = m[3].trim();
            current = Some(Item {
                id: unique_id(item_anchor(&m[2]), &mut ids),
                number: m[2].into(),
                is_new: m.get(1).is_some() || title.starts_with("🆕"),
                title: title.strip_prefix("🆕").unwrap_or(title).trim().into(),
                ..Item::default()
            });
        } else if current.is_some() {
            body.push(raw);
        } else if !line.is_empty() {
            if let Some(sec) = digest.sections.last_mut() {
                if !sec.note.is_empty() {
                    sec.note.push('\n');
                }
                sec.note.push_str(line);
            }
        }
    }
    finish_item(&mut digest.sections, current, &mut body);
    let n = digest.items().count();
    ensure!(
        n > 0 && !digest.sections.is_empty(),
        "malformed digest markdown: parsed {} sections and {n} items (expected section headings and numbered items)",
        digest.sections.len()
    );
    if digest.toc_groups.is_empty() {
        let entries = digest
            .items()
            .map(|it| TocEntry {
                number: it.number.clone(),
                title: it.title.clone(),
                is_new: it.is_new,
            })
            .collect();
        digest.toc_groups.push(TocGroup {
            entries,
            ..TocGroup::default()
        });
    }
    digest.must = split_list(&front.remove("must").unwrap_or_default())
        .into_iter()
        .map(|raw| {
            let (title, when, dek) = if let Some(m) = MUST_BOLD.captures(&raw) {
                (
                    m[1].trim().to_owned(),
                    m.get(2).map_or("", |s| s.as_str().trim()).to_owned(),
                    m[3].trim().to_owned(),
                )
            } else if let Some(m) = MUST_PLAIN.captures(&raw) {
                (
                    m[1].replace("**", "").trim().to_owned(),
                    String::new(),
                    m[2].trim().into(),
                )
            } else {
                (
                    raw.replace("**", "").trim().into(),
                    String::new(),
                    String::new(),
                )
            };
            let anchor = guess_anchor(&title, &digest);
            MustItem {
                title,
                when,
                dek,
                anchor,
            }
        })
        .collect();
    digest.themes = split_list(&front.remove("themes").unwrap_or_default())
        .into_iter()
        .map(|raw| {
            if let Some((title, body)) = raw
                .strip_prefix("**")
                .and_then(|rest| rest.split_once("**"))
            {
                ThemeItem {
                    title: title.trim().into(),
                    body: body.trim().into(),
                }
            } else {
                ThemeItem {
                    body: raw,
                    ..ThemeItem::default()
                }
            }
        })
        .collect();
    Ok(digest)
}

fn strip_summary_prefix(text: &str) -> Option<&str> {
    const PREFIXES: &[&str] = &[
        "**本期摘要：**",
        "**本期摘要:**",
        "**摘要：**",
        "**摘要:**",
        "**Summary:**",
        "**Summary：**",
        "**summary:**",
        "本期摘要：",
        "本期摘要:",
        "摘要：",
        "摘要:",
        "Summary:",
        "Summary：",
    ];
    for p in PREFIXES {
        if let Some(rest) = text.strip_prefix(p) {
            return Some(rest.trim());
        }
    }
    if text.len() >= 8 && text[..8].eq_ignore_ascii_case("summary:") {
        return Some(text[8..].trim());
    }
    None
}

pub fn item_anchor(number: &str) -> String {
    let parts = number
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>();
    format!("item-{}", parts.join("-"))
}

fn unique_id(base: String, ids: &mut HashSet<String>) -> String {
    if ids.insert(base.clone()) {
        return base;
    }
    for i in 2.. {
        let id = format!("{base}-{i}");
        if ids.insert(id.clone()) {
            return id;
        }
    }
    unreachable!()
}

fn push_section(sections: &mut Vec<Section>, title: &str, ids: &mut HashSet<String>) {
    let low = LEAD_EMOJI.replace(title, "").to_lowercase();
    let base = i18n::SECTION_IDS
        .iter()
        .find(|(words, _)| words.iter().any(|word| low.contains(word)))
        .map(|(_, id)| (*id).to_owned())
        .unwrap_or_else(|| format!("sec-{}", sections.len() + 1));
    sections.push(Section {
        id: unique_id(base, ids),
        title: title.into(),
        ..Section::default()
    });
}

pub fn period_dates(period: &str, fallback_year: i32) -> Vec<NaiveDate> {
    static SLASH: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?:([0-9]{4})[/-])?([0-9]{1,2})/([0-9]{1,2})").unwrap());
    static ISO: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"([0-9]{4})-([0-9]{1,2})-([0-9]{1,2})").unwrap());
    let matches: Vec<_> = if SLASH.is_match(period) {
        SLASH.captures_iter(period).collect()
    } else {
        ISO.captures_iter(period).collect()
    };
    let mut dates: Vec<NaiveDate> = Vec::new();
    for m in matches {
        let (Ok(month), Ok(day)) = (m[2].parse(), m[3].parse()) else {
            continue;
        };
        let mut year = m
            .get(1)
            .and_then(|v| v.as_str().parse().ok())
            .unwrap_or(fallback_year);
        if m.get(1).is_none() {
            if let Some(last) = dates.last() {
                year = last.year() + i32::from((month, day) < (last.month(), last.day()));
            }
        }
        dates.extend(NaiveDate::from_ymd_opt(year, month, day));
    }
    dates
}

fn parse_toc(lines: &[&str], digest: &mut Digest) {
    let mut notes = Vec::new();
    for line in lines
        .iter()
        .map(|line| line.trim())
        .filter(|line| !line.is_empty())
    {
        if line.starts_with(['(', '（']) {
            notes.push(line);
            continue;
        }
        let (label, rest) = line
            .strip_prefix("**")
            .and_then(|s| s.split_once("**"))
            .unwrap_or(("", line));
        let entries: Vec<_> = TOC_SPLIT
            .split(rest.trim())
            .filter_map(|s| TOC_ENTRY.captures(s.trim()))
            .map(|m| TocEntry {
                number: m[2].into(),
                title: m[3].replace("🆕", "").trim().into(),
                is_new: m.get(1).is_some() || m[3].contains("🆕"),
            })
            .collect();
        let note = if entries.is_empty() {
            rest.trim().into()
        } else {
            String::new()
        };
        if !label.is_empty() || !rest.trim().is_empty() {
            digest.toc_groups.push(TocGroup {
                label: label.trim().into(),
                entries,
                note,
            });
        }
    }
    digest.toc_note = notes.join("\n");
}

fn parse_markdown_links(line: &str) -> Vec<LinkItem> {
    let mut links = Vec::new();
    let mut active_url: Option<String> = None;
    let mut active_label = String::new();
    for event in MdParser::new_ext(line, MdOptions::empty()) {
        match event {
            Event::Start(Tag::Link { dest_url, .. }) => {
                active_url = Some(dest_url.into_string());
                active_label.clear();
            }
            Event::Text(text) | Event::Code(text) if active_url.is_some() => {
                active_label.push_str(&text);
            }
            Event::End(TagEnd::Link) => {
                if let Some(url) = active_url.take() {
                    let label = active_label.trim();
                    let url = url.trim();
                    if !label.is_empty() && !url.is_empty() {
                        links.push(LinkItem {
                            label: label.into(),
                            url: url.into(),
                        });
                    }
                }
                active_label.clear();
            }
            _ => {}
        }
    }
    links
}

fn finish_item(sections: &mut [Section], current: Option<Item>, body: &mut Vec<&str>) {
    let Some(mut it) = current else {
        return;
    };
    let lines = std::mem::take(body);
    let mut lines = lines
        .into_iter()
        .skip_while(|l| l.trim().is_empty())
        .peekable();
    if let Some(meta) = lines
        .peek()
        .map(|l| l.trim())
        .filter(|s| s.starts_with('`') && s.ends_with('`') && s.matches('`').count() == 2)
    {
        it.meta = meta.trim_matches('`').trim().into();
        let mut parts = it.meta.split('·').map(str::trim).filter(|s| !s.is_empty());
        it.source = parts.next().unwrap_or("").into();
        for part in parts {
            if SHORT_DATE.find(part).is_some_and(|m| m.start() == 0) {
                it.when = SHORT_DATE.replace_all(part, "$1.$2").into_owned();
            } else {
                for tag in part
                    .split(['/', '／', '、', '｜', '|'])
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    if !it.tags.iter().any(|existing| existing == tag) {
                        it.tags.push(tag.into());
                    }
                }
            }
        }
        lines.next();
    }
    let mut pending = "";
    let mut fields = BTreeMap::<&str, Vec<String>>::new();
    for line in lines {
        let s = line.trim();
        if s.starts_with("🔗") {
            it.links.extend(parse_markdown_links(s));
        } else if let Some(m) = FIELD.captures(s) {
            pending = i18n::LABEL_MAP
                .iter()
                .find(|(label, _)| *label == &m[1])
                .unwrap()
                .1;
            fields.entry(pending).or_default().push(m[2].into());
        } else {
            fields.entry(pending).or_default().push(if s.is_empty() {
                String::new()
            } else {
                line.into()
            });
        }
    }
    for (key, dst) in [
        ("", &mut it.extra),
        ("dek", &mut it.dek),
        ("look", &mut it.look),
        ("detail", &mut it.detail),
        ("followup", &mut it.followup),
    ] {
        *dst = fields
            .remove(key)
            .unwrap_or_default()
            .join("\n")
            .trim()
            .into();
    }
    sections
        .last_mut()
        .expect("item has a section")
        .entries
        .push(SectionEntry::Item(Box::new(it)));
}

fn split_list(lines: &[&str]) -> Vec<String> {
    let mut parts = Vec::new();
    let mut current = Vec::new();
    for s in lines.iter().map(|s| s.trim()) {
        if let Some(m) = LIST.find(s) {
            if !current.is_empty() {
                parts.push(current.join("\n").trim().into());
                current.clear();
            }
            current.push(&s[m.end()..]);
        } else if !s.is_empty() || !current.is_empty() {
            current.push(s);
        }
    }
    if !current.is_empty() {
        parts.push(current.join("\n").trim().into());
    }
    parts
}

fn guess_anchor(title: &str, digest: &Digest) -> String {
    let plain = PARENS.replace_all(title, "");
    let key = ANCHOR_SPLIT.split(&plain).next().unwrap_or("").trim();
    if key.is_empty() {
        return String::new();
    }
    digest
        .items()
        .find(|it| it.title.contains(key) || title.contains(&it.title) || key.contains(&it.title))
        .or_else(|| {
            digest.items().find(|it| {
                ANCHOR_TOKEN
                    .find_iter(key)
                    .any(|token| it.title.contains(token.as_str()))
            })
        })
        .map_or_else(String::new, |it| format!("#{}", it.id))
}
