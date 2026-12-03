use std::{borrow::Cow, collections::HashSet, fmt::Write, ops::Range, sync::LazyLock};

use chrono::{Datelike, NaiveDate};
use pulldown_cmark::{html, Alignment, CowStr, Event, LinkType, Options, Parser, Tag, TagEnd};
use regex::Regex;

use crate::{
    i18n,
    math::{math_ranges, render_inline_math},
    model::{html_escape as esc, safe_external_url, safe_internal_url, Digest, Item, Section},
};

pub fn protect_technical_hyphens(text: &str) -> Cow<'_, str> {
    if !text.contains('-') {
        return Cow::Borrowed(text);
    }
    let bytes = text.as_bytes();
    let mut out: Option<String> = None;
    let mut copied = 0;
    for i in 1..bytes.len().saturating_sub(1) {
        if bytes[i] == b'-'
            && bytes[i - 1].is_ascii_alphanumeric()
            && bytes[i + 1].is_ascii_alphanumeric()
        {
            let buf = out.get_or_insert_with(|| String::with_capacity(text.len() + 8));
            buf.push_str(&text[copied..i]);
            buf.push('\u{2011}');
            copied = i + 1;
        }
    }
    match out {
        Some(mut buf) => {
            buf.push_str(&text[copied..]);
            Cow::Owned(buf)
        }
        None => Cow::Borrowed(text),
    }
}

pub fn render_markdown(text: &str, inline: bool) -> String {
    markdown(text, inline, "")
}

pub(super) fn render_look_html(text: &str, prefix: &str) -> String {
    let has_list_or_multi = text.contains("\n\n")
        || text.lines().any(|line| {
            let t = line.trim_start();
            t.starts_with("- ")
                || t.starts_with("* ")
                || t.starts_with("+ ")
                || t.bytes().take_while(|b| b.is_ascii_digit()).count() > 0
                    && t.trim_start_matches(|c: char| c.is_ascii_digit())
                        .starts_with(". ")
        });
    if !has_list_or_multi {
        let clauses = split_top_level_semicolons(text);
        if (2..=4).contains(&clauses.len()) && clauses.iter().all(|c| c.chars().count() >= 12) {
            let mut out = String::from("<ul>");
            for clause in clauses {
                let rendered = markdown(clause, true, prefix);
                write!(out, "<li>{rendered}</li>").unwrap();
            }
            out.push_str("</ul>");
            return out;
        }
    }
    markdown(text, false, prefix)
}

fn split_top_level_semicolons(text: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut start = 0usize;
    let mut paren = 0usize;
    let mut bracket = 0usize;
    let mut in_code = false;
    let mut in_math = false;
    for (idx, ch) in text.char_indices() {
        match ch {
            '`' => in_code = !in_code,
            '$' if !in_code => in_math = !in_math,
            '(' | '（' if !in_code && !in_math => paren += 1,
            ')' | '）' if !in_code && !in_math => paren = paren.saturating_sub(1),
            '[' | '【' if !in_code && !in_math => bracket += 1,
            ']' | '】' if !in_code && !in_math => bracket = bracket.saturating_sub(1),
            '；' if !in_code && !in_math && paren == 0 && bracket == 0 => {
                let seg = text[start..idx].trim();
                if !seg.is_empty() {
                    parts.push(seg);
                }
                start = idx + ch.len_utf8();
            }
            _ => {}
        }
    }
    let tail = text[start..].trim();
    if !tail.is_empty() {
        parts.push(tail);
    }
    parts
}

pub(super) fn markdown(text: &str, inline: bool, prefix: &str) -> String {
    let options =
        Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS;
    let mut slot = "\u{e000}formula";
    let mut alternate_slot = String::new();
    if text.contains(slot) {
        alternate_slot.push_str(slot);
        while text.contains(&alternate_slot) {
            alternate_slot.push('\u{e000}');
        }
        slot = &alternate_slot;
    }
    let (prepared, formulas) = protect_math(text, options, slot);
    let mut events = Vec::new();
    let mut links = Vec::new();
    let mut autolinks = Vec::new();
    let mut in_code_block = false;
    let mut table_aligns: Vec<Vec<Alignment>> = Vec::new();
    let mut in_table_head = false;
    let mut cell_idx = 0usize;
    let mut skip = 0usize;
    for event in Parser::new_ext(&prepared, options) {
        if skip != 0 {
            match event {
                Event::Start(Tag::Image { .. } | Tag::Link { .. }) => skip += 1,
                Event::End(TagEnd::Image | TagEnd::Link) => skip -= 1,
                _ => {}
            }
            continue;
        }
        match event {
            Event::Start(
                Tag::Image { .. }
                | Tag::Link {
                    link_type: LinkType::Email,
                    ..
                },
            ) => skip += 1,
            Event::Html(_) | Event::InlineHtml(_) => {}
            Event::Start(Tag::CodeBlock(_)) if inline => {
                in_code_block = true;
            }
            Event::End(TagEnd::CodeBlock) if inline => {
                in_code_block = false;
                events.push(Event::Text(CowStr::Borrowed(" ")));
            }
            Event::Start(Tag::CodeBlock(kind)) => {
                in_code_block = true;
                events.push(Event::Start(Tag::CodeBlock(kind)));
            }
            Event::End(TagEnd::CodeBlock) => {
                in_code_block = false;
                events.push(Event::End(TagEnd::CodeBlock));
            }
            Event::Start(
                Tag::Paragraph
                | Tag::Heading { .. }
                | Tag::BlockQuote(_)
                | Tag::List(_)
                | Tag::Item
                | Tag::Table(_)
                | Tag::TableHead
                | Tag::TableRow
                | Tag::TableCell,
            ) if inline => {}
            Event::End(
                TagEnd::Paragraph
                | TagEnd::Heading(_)
                | TagEnd::BlockQuote(_)
                | TagEnd::List(_)
                | TagEnd::Item
                | TagEnd::Table
                | TagEnd::TableHead
                | TagEnd::TableRow
                | TagEnd::TableCell,
            ) if inline => events.push(Event::Text(CowStr::Borrowed(" "))),
            Event::Start(Tag::Table(aligns)) => {
                table_aligns.push(aligns);
                events.push(Event::Start(Tag::Table(Vec::new())));
            }
            Event::End(TagEnd::Table) => {
                table_aligns.pop();
                events.push(Event::End(TagEnd::Table));
            }
            Event::Start(Tag::TableHead) => {
                in_table_head = true;
                cell_idx = 0;
                events.push(Event::Start(Tag::TableHead));
            }
            Event::End(TagEnd::TableHead) => {
                in_table_head = false;
                events.push(Event::End(TagEnd::TableHead));
            }
            Event::Start(Tag::TableRow) => {
                cell_idx = 0;
                events.push(Event::Start(Tag::TableRow));
            }
            Event::Start(Tag::TableCell) => {
                let tag = if in_table_head { "th" } else { "td" };
                let cls = table_aligns
                    .last()
                    .and_then(|row| row.get(cell_idx))
                    .and_then(|align| match align {
                        Alignment::Left => Some(r#" class="ta-l""#),
                        Alignment::Center => Some(r#" class="ta-c""#),
                        Alignment::Right => Some(r#" class="ta-r""#),
                        Alignment::None => None,
                    })
                    .unwrap_or("");
                cell_idx += 1;
                events.push(Event::InlineHtml(CowStr::from(format!("<{tag}{cls}>"))));
            }
            Event::End(TagEnd::TableCell) => {
                let tag = if in_table_head { "th" } else { "td" };
                events.push(Event::InlineHtml(CowStr::from(format!("</{tag}>"))));
            }
            Event::Rule if inline => events.push(Event::Text(CowStr::Borrowed(" "))),
            Event::TaskListMarker(checked) => {
                events.push(Event::Text(CowStr::Borrowed(if checked {
                    "☑ "
                } else {
                    "☐ "
                })));
            }
            Event::Start(Tag::Link {
                link_type,
                dest_url,
                title,
                ..
            }) => {
                let url = link_markup(&dest_url, &title, prefix, false);
                links.push(url.is_some());
                autolinks.push(matches!(link_type, LinkType::Autolink));
                if let Some(markup) = url {
                    events.push(Event::InlineHtml(CowStr::from(markup)));
                }
            }
            Event::End(TagEnd::Link) => {
                autolinks.pop();
                if links.pop().unwrap_or(false) {
                    events.push(Event::InlineHtml(CowStr::Borrowed("</a>")));
                }
            }
            Event::Text(s) if !formulas.is_empty() && s.contains(slot) => {
                let protect = !in_code_block && !autolinks.last().copied().unwrap_or(false);
                let mut rest = s.as_ref();
                while let Some((before, tail)) = rest.split_once(slot) {
                    let Some((key, after)) = tail.split_once('\u{e001}') else {
                        break;
                    };
                    let Some(html) = key.parse::<usize>().ok().and_then(|idx| formulas.get(idx))
                    else {
                        break;
                    };
                    let before_txt = if protect {
                        protect_technical_hyphens(before).into_owned()
                    } else {
                        before.to_owned()
                    };
                    events.push(Event::Text(CowStr::from(before_txt)));
                    events.push(Event::InlineHtml(CowStr::from(html.as_str())));
                    rest = after;
                }
                let rest_txt = if protect {
                    protect_technical_hyphens(rest).into_owned()
                } else {
                    rest.to_owned()
                };
                events.push(Event::Text(CowStr::from(rest_txt)));
            }
            Event::Text(s) if !in_code_block && !autolinks.last().copied().unwrap_or(false) => {
                match protect_technical_hyphens(&s) {
                    Cow::Borrowed(_) => events.push(Event::Text(s)),
                    Cow::Owned(protected) => events.push(Event::Text(CowStr::from(protected))),
                }
            }
            other => events.push(other),
        }
    }
    let mut rendered = String::new();
    html::push_html(&mut rendered, events.into_iter());
    rendered.trim().into()
}

fn protect_math<'a>(text: &'a str, options: Options, slot: &str) -> (Cow<'a, str>, Vec<String>) {
    let candidates = math_ranges(text);
    if candidates.is_empty() {
        return (Cow::Borrowed(text), Vec::new());
    }
    let mut text_ranges = Vec::new();
    let mut blocked = Vec::new();
    let mut link_ranges = Vec::new();
    let mut inline_html = Vec::new();
    for (event, range) in Parser::new_ext(text, options | Options::ENABLE_MATH).into_offset_iter() {
        match event {
            Event::Text(_) | Event::InlineMath(_) => text_ranges.push(range),
            Event::InlineHtml(_) => inline_html.push(range),
            Event::Code(_)
            | Event::Html(_)
            | Event::DisplayMath(_)
            | Event::Start(
                Tag::CodeBlock(_)
                | Tag::Image { .. }
                | Tag::Link {
                    link_type: LinkType::Autolink | LinkType::Email,
                    ..
                },
            ) => blocked.push(range),
            Event::Start(Tag::Link { .. }) => link_ranges.push(range),
            _ => {}
        }
    }
    let overlaps = |a: &Range<usize>, b: &Range<usize>| a.start < b.end && b.start < a.end;
    let mut formulas = Vec::new();
    let mut out = String::new();
    let mut copied = 0;
    for (range, _) in candidates {
        let open = range.start + usize::from(text[range.clone()].starts_with('\\'));
        let close = range.end - 1;
        if !text_ranges.iter().any(|r| r.contains(&open))
            || !text_ranges.iter().any(|r| r.contains(&close))
            || blocked.iter().any(|r| overlaps(r, &range))
            || inline_html
                .iter()
                .any(|r| overlaps(r, &range) && !(range.start < r.start && r.end < range.end))
            || link_ranges
                .iter()
                .any(|r| overlaps(r, &range) && !(r.start <= range.start && r.end >= range.end))
        {
            continue;
        }
        out.push_str(&text[copied..range.start]);
        write!(out, "{slot}{}\u{e001}", formulas.len()).unwrap();
        formulas.push(render_inline_math(&text[range.clone()]));
        copied = range.end;
    }
    if formulas.is_empty() {
        return (Cow::Borrowed(text), formulas);
    }
    out.push_str(&text[copied..]);
    (Cow::Owned(out), formulas)
}

fn link_markup(url: &str, title: &str, prefix: &str, all_external: bool) -> Option<String> {
    let external = all_external
        || url.trim().to_ascii_lowercase().starts_with("http://")
        || url.trim().to_ascii_lowercase().starts_with("https://");
    let url = if external {
        safe_external_url(url)?
    } else {
        safe_internal_url(url)?
    };
    let url = prefix_fragment(url, prefix);
    let mut out = format!(r#"<a href="{}""#, esc(&url));
    if !title.is_empty() {
        write!(out, r#" title="{}""#, esc(title)).unwrap();
    }
    if external {
        out.push_str(r#" target="_blank" rel="noopener noreferrer nofollow ugc""#);
    }
    out.push('>');
    Some(out)
}

pub(super) fn prefix_fragment(url: String, prefix: &str) -> String {
    match url.strip_prefix('#').filter(|anchor| !anchor.is_empty()) {
        Some(anchor) if !prefix.is_empty() => format!("#{prefix}{anchor}"),
        _ => url,
    }
}

pub(super) fn item_word_units(item: &Item) -> usize {
    static WORD: LazyLock<Regex> = LazyLock::new(|| Regex::new("[A-Za-z0-9]+").unwrap());
    let (mut cjk, mut latin) = (0usize, 0usize);
    for text in [
        &item.title,
        &item.dek,
        &item.look,
        &item.detail,
        &item.followup,
        &item.extra,
    ] {
        cjk += text
            .chars()
            .filter(|ch| ('\u{4e00}'..='\u{9fff}').contains(ch))
            .count();
        latin += WORD.find_iter(text).count();
    }
    cjk + ((latin as f64) * 1.5).round() as usize
}

pub(super) fn read_minutes(digest: &Digest) -> usize {
    let words: usize = digest.items().map(item_word_units).sum();
    ((words as f64 / 400.0).round() as usize).max(1)
}

fn item_importance_score(item: &Item, doc_idx: usize) -> usize {
    let mut score = usize::from(item.is_new) * 6 + usize::from(doc_idx == 0) * 2;
    for tag in &item.tags {
        score += match tag.as_str() {
            "重大" | "Major" => 5,
            "前沿发布" | "Frontier release" => 4,
            "一手" | "Primary source" | "开源权重" | "Open weights" => 3,
            other if i18n::BADGE_ACCENT_TAGS.contains(&other) => 1,
            _ => 0,
        };
    }
    score + usize::from(item.links.len() >= 3)
}

pub(super) fn pick_highlights(digest: &Digest) -> Vec<(&Section, &Item)> {
    let mut all_items: Vec<(usize, &Section, &Item)> = Vec::new();
    for sec in &digest.sections {
        for item in sec.items() {
            all_items.push((all_items.len(), sec, item));
        }
    }
    let target = all_items.len().min(5);
    if target == 0 {
        return Vec::new();
    }

    let mut picked: Vec<(usize, &Section, &Item)> = Vec::new();
    let mut seen_ids = HashSet::<&str>::new();

    for must in &digest.must {
        if picked.len() >= target {
            break;
        }
        let Some(anchor) = must.anchor.strip_prefix('#') else {
            continue;
        };
        if let Some(&(doc_idx, sec, item)) = all_items.iter().find(|(_, _, it)| it.id == anchor) {
            if seen_ids.insert(item.id.as_str()) {
                picked.push((doc_idx, sec, item));
            }
        }
    }

    if picked.len() < target {
        let mut ranked: Vec<(usize, usize, &Section, &Item)> = all_items
            .iter()
            .filter(|(_, _, it)| !seen_ids.contains(it.id.as_str()))
            .map(|&(doc_idx, sec, it)| (item_importance_score(it, doc_idx), doc_idx, sec, it))
            .collect();
        ranked.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        for (_, doc_idx, sec, item) in ranked {
            if picked.len() >= target {
                break;
            }
            if seen_ids.insert(item.id.as_str()) {
                picked.push((doc_idx, sec, item));
            }
        }
    }

    picked.sort_by_key(|(doc_idx, _, _)| *doc_idx);
    picked.into_iter().map(|(_, sec, it)| (sec, it)).collect()
}

const PAPER_HOSTS: &[&str] = &[
    "arxiv.org",
    "openreview.net",
    "aclanthology.org",
    "proceedings.mlr.press",
    "nature.com",
    "science.org",
    "biorxiv.org",
    "medrxiv.org",
    "alphaxiv.org",
];
const CODE_HOSTS: &[&str] = &["github.com", "gitlab.com", "codeberg.org"];
const MODEL_HOSTS: &[&str] = &["huggingface.co", "modelscope.cn", "ollama.com"];
const X_HOSTS: &[&str] = &["x.com", "twitter.com", "mobile.twitter.com"];
const OFFICIAL_HOSTS: &[&str] = &[
    "openai.com",
    "anthropic.com",
    "deepmind.google",
    "blog.google",
    "research.google",
    "ai.meta.com",
    "deepseek.com",
    "qwen.ai",
    "qwenlm.github.io",
    "mistral.ai",
    "x.ai",
    "nvidia.com",
    "blogs.nvidia.com",
    "developer.nvidia.com",
    "microsoft.com",
    "blogs.microsoft.com",
    "apple.com",
    "machinelearning.apple.com",
    "moonshot.cn",
    "zhipuai.cn",
    "z.ai",
    "minimax.io",
    "bytedance.com",
    "seed.bytedance.com",
    "cohere.com",
    "allenai.org",
    "thinkingmachines.ai",
    "cursor.com",
    "vercel.com",
    "cloudflare.com",
    "blog.cloudflare.com",
];

pub(super) fn classify_source(url: &str, label: &str) -> (&'static str, u8, &'static str, String) {
    let parsed = url::Url::parse(url).ok();
    let host = parsed
        .as_ref()
        .and_then(|u| u.host_str())
        .unwrap_or("")
        .trim_end_matches('.')
        .to_ascii_lowercase();
    let host_clean = host.strip_prefix("www.").unwrap_or(&host).to_owned();
    let path = parsed
        .as_ref()
        .map(|u| u.path().to_ascii_lowercase())
        .unwrap_or_default();
    let label_low = label.to_ascii_lowercase();
    let h = host_clean.as_str();

    let is_paper =
        PAPER_HOSTS.contains(&h) || (h == "huggingface.co" && path.starts_with("/papers"));
    let is_code = CODE_HOSTS.contains(&h);
    let is_model = MODEL_HOSTS.contains(&h) && !is_paper;
    let is_x = X_HOSTS.contains(&h);
    let is_wechat = h == "mp.weixin.qq.com";
    let is_official = OFFICIAL_HOSTS.contains(&h)
        || label.contains("官方")
        || label.contains("官网")
        || label_low.contains("official")
        || label_low.contains("blog");

    let (kind, rank, key) = if is_paper {
        ("paper", 0, "src_paper")
    } else if is_official && !is_code && !is_model && !is_x && !is_wechat {
        ("official", 1, "src_official")
    } else if is_code {
        ("code", 2, "src_code")
    } else if is_model {
        ("model", 3, "src_model")
    } else if is_x {
        ("x", 4, "src_x")
    } else if is_wechat {
        ("wechat", 5, "src_wechat")
    } else {
        ("media", 6, "src_media")
    };
    let display = if host_clean.is_empty() {
        label.to_owned()
    } else {
        host_clean
    };
    (kind, rank, key, display)
}

const SOURCE_SUFFIXES: &[&str] = &[
    "论文",
    "官方博客",
    "官方公告",
    "官方",
    "官网",
    "代码仓库",
    "代码",
    "仓库",
    "模型",
    "推文",
    "帖子",
    "X 帖",
    "X帖",
    "报道",
    "Paper",
    "paper",
    "Official Blog",
    "official blog",
    "Official",
    "official",
    "Blog",
    "blog",
    "Code",
    "code",
    "Repo",
    "repo",
    "Model",
    "model",
    "X Post",
    "X post",
    "Post",
    "post",
    "arXiv",
    "GitHub",
    "Hugging Face",
];

pub(super) fn source_link_display(
    host_display: &str,
    orig_label: &str,
    url: &str,
    dup_host: bool,
) -> String {
    if !dup_host {
        return host_display.to_owned();
    }
    let mut trimmed = orig_label.trim().to_owned();
    for suffix in SOURCE_SUFFIXES {
        if let Some(rest) = trimmed.strip_suffix(suffix) {
            trimmed = rest
                .trim_end_matches(|c: char| {
                    c.is_whitespace() || matches!(c, '·' | '-' | ':' | '：' | '/')
                })
                .trim()
                .to_owned();
        }
    }
    let is_generic = trimmed.is_empty()
        || trimmed.eq_ignore_ascii_case(host_display)
        || matches!(
            trimmed.to_ascii_lowercase().as_str(),
            "arxiv" | "github" | "huggingface" | "hf" | "x" | "twitter" | "link" | "source"
        );
    let label = if !is_generic {
        trimmed
    } else if let Some(seg) = url::Url::parse(url)
        .ok()
        .and_then(|u| {
            u.path_segments()
                .and_then(|mut segs| segs.rfind(|s| !s.is_empty()).map(str::to_owned))
        })
        .filter(|s| !s.is_empty())
    {
        seg
    } else if !orig_label.trim().is_empty() {
        orig_label.trim().to_owned()
    } else {
        host_display.to_owned()
    };
    if label.chars().count() > 32 {
        let mut s: String = label.chars().take(31).collect();
        s.push('…');
        s
    } else {
        label
    }
}

pub(super) fn same_short_date(when: &str, date: NaiveDate) -> bool {
    let Some((m, d)) = when.trim().split_once(['.', '/', '-']) else {
        return false;
    };
    m.parse::<u32>().ok() == Some(date.month()) && d.parse::<u32>().ok() == Some(date.day())
}

pub(super) fn resolve_item_iso_date(when: &str, issue_dates: &[NaiveDate]) -> Option<String> {
    let trimmed = when.trim();
    if trimmed.is_empty() {
        return issue_dates.last().map(|d| d.format("%Y-%m-%d").to_string());
    }
    if let Ok(full) = NaiveDate::parse_from_str(trimmed, "%Y-%m-%d") {
        return Some(full.format("%Y-%m-%d").to_string());
    }
    let (m, d) = trimmed.split_once(['.', '/', '-'])?;
    let month: u32 = m.parse().ok()?;
    let day: u32 = d.parse().ok()?;
    if let Some(exact) = issue_dates
        .iter()
        .find(|date| date.month() == month && date.day() == day)
    {
        return Some(exact.format("%Y-%m-%d").to_string());
    }
    let anchor = *issue_dates.last()?;
    let best = [anchor.year() - 1, anchor.year(), anchor.year() + 1]
        .into_iter()
        .filter_map(|year| NaiveDate::from_ymd_opt(year, month, day))
        .min_by_key(|cand| (*cand - anchor).num_days().abs())?;
    Some(best.format("%Y-%m-%d").to_string())
}

pub(super) fn related_links(text: &str, digest: &Digest) -> String {
    static RELATED: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"((?:相关|Related)\s*[：:])((?:\s*[0-9]+(?:\s*[–—-]\s*[0-9]+)?\s*[、,，]?)+)")
            .unwrap()
    });
    static NUMBER: LazyLock<Regex> = LazyLock::new(|| Regex::new("[0-9]+").unwrap());
    RELATED
        .replace_all(text, |m: &regex::Captures<'_>| {
            let links = NUMBER.replace_all(&m[2], |n: &regex::Captures<'_>| {
                digest
                    .items()
                    .find(|it| it.number == n[0])
                    .map_or_else(|| n[0].to_owned(), |it| format!("[{}](#{})", &n[0], it.id))
            });
            format!("{}{links}", &m[1])
        })
        .into_owned()
}
