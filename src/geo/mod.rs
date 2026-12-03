pub mod bundle;
pub mod feeds;
pub mod head;
pub mod markdown;
pub mod worker;

pub use bundle::{clean_stale_geo_files, write_private_robots, write_public_geo_bundle};
pub use feeds::{
    canonical_urls, render_api_catalog, render_atom_feed, render_json_feed, render_robots_txt,
    render_rss_feed, render_sitemap_xml,
};
pub use head::{
    build_geo_head_tags, build_index_json_ld, build_issue_json_ld, decorate_public_html,
    inject_geo_head,
};
pub use markdown::{
    build_search_index, render_agent_skill_files, render_index_markdown, render_issue_markdown,
    render_llms_full_txt, render_llms_txt,
};
pub use worker::{
    build_link_header, build_link_header_for, finalize_public_worker, inject_worker_config,
    parse_headers, parse_redirects, render_geo_headers, render_geo_headers_with_indexnow,
    render_pages_routes, render_pages_routes_with_indexnow, render_pages_worker, worker_enabled,
};

pub(crate) use bundle::{write_private_robots_staged, write_public_geo_bundle_incremental};
pub(crate) use head::decorate_public_html_with_ir;
pub(crate) use worker::{finalize_public_worker_staged, public_worker_config};

use std::{collections::BTreeMap, sync::LazyLock};

use anyhow::{ensure, Result};
use regex::Regex;

use crate::{
    i18n::Lang,
    model::{clean_text, full_width_len, ParsedIssue},
    parser::parse_digest_html_with_lang,
};

pub const CONTENT_SIGNAL_DEFAULT: &str = "ai-train=yes, search=yes, ai-input=yes";
pub const SEARCH_DOCS_URL: &str =
    "https://developers.cloudflare.com/ai-search/how-to/search-for-agents/";
pub const SEARCH_INSTRUCTIONS: &str = "Use this search API to find relevant content across this site with keywords or natural-language queries, instead of crawling individual pages. Results are returned in Markdown.";
pub const AGENT_SKILLS_SCHEMA: &str = "https://schemas.agentskills.io/discovery/0.2.0/schema.json";
pub const PUBLISHER_NAME: &str = "AI Digest";
pub const AUTHOR_NAME: &str = "eatingDream";
pub const HUB_URL: &str = "https://eatingdream.dev";
pub const AUTHOR_URL: &str = "https://github.com/eatingDream";
pub const REPO_URL: &str = "https://github.com/eatingDream/ai-digest";
pub const API_CATALOG_PATH: &str = ".well-known/api-catalog";
pub const OG_CARD_PATH: &str = "og-card.png";
pub const SEARCH_BOTS: &[&str] = &["Googlebot", "Bingbot", "Applebot", "DuckDuckBot"];
pub const AI_SEARCH_BOTS: &[&str] = &[
    "OAI-SearchBot",
    "ChatGPT-User",
    "Claude-SearchBot",
    "Claude-User",
    "PerplexityBot",
    "Perplexity-User",
];
pub const AI_TRAIN_BOTS: &[&str] = &[
    "GPTBot",
    "ClaudeBot",
    "Google-Extended",
    "Applebot-Extended",
    "CCBot",
    "Bytespider",
    "Amazonbot",
];
pub const GEO_ROOT_FILES: &[&str] = &[
    "sitemap.xml",
    "llms.txt",
    "llms-full.txt",
    "feed.xml",
    "rss.xml",
    "feed.json",
    "og-card.png",
    "search-index.json",
    "_worker.js",
    "_routes.json",
];
pub const SKILL_PATH: &str = ".well-known/agent-skills/ai-digest-reader/SKILL.md";
pub const SKILL_INDEX: &str = ".well-known/agent-skills/index.json";
pub const LLMS_FULL_BUDGET: usize = 512 * 1024;
pub(super) const WORKER_SLOT: &str = "__WORKER_CFG_JSON__";
pub(super) const DISALLOW_ALL: &str = "User-agent: *\nDisallow: /\n";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PageType {
    #[default]
    Issue,
    Index,
}

#[derive(Clone, Debug)]
pub struct GeoPage {
    pub rel_html: String,
    pub url_path: String,
    pub canonical_path: String,
    pub rel_md: String,
    pub lang: Lang,
    pub page_type: PageType,
    pub kind: String,
    pub label: String,
    pub date_iso: String,
    pub is_canonical: bool,
    pub alternates: BTreeMap<String, String>,
    pub feed_path: String,
    pub parsed: Option<ParsedIssue>,
}

impl Default for GeoPage {
    fn default() -> Self {
        Self {
            rel_html: String::new(),
            url_path: "/".into(),
            canonical_path: "/".into(),
            rel_md: String::new(),
            lang: Lang::En,
            page_type: PageType::Issue,
            kind: String::new(),
            label: String::new(),
            date_iso: String::new(),
            is_canonical: true,
            alternates: BTreeMap::new(),
            feed_path: "/feed.xml".into(),
            parsed: None,
        }
    }
}

impl GeoPage {
    pub fn parse_html(&mut self, html: &str) -> Result<()> {
        if self.page_type == PageType::Issue {
            let parsed = parse_digest_html_with_lang(html, Some(self.lang))?;
            ensure!(
                !parsed.items.is_empty(),
                "public issue HTML contains no stories"
            );
            self.parsed = Some(parsed);
        }
        Ok(())
    }
}

pub fn site_origin(domain: &str) -> String {
    static DOMAIN: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^[A-Za-z0-9.-]+(?::[0-9]{1,5})?$").unwrap());
    let raw = domain.trim();
    let raw = raw
        .strip_prefix("https://")
        .or_else(|| raw.strip_prefix("http://"))
        .unwrap_or(raw)
        .split('/')
        .next()
        .unwrap_or("")
        .trim()
        .trim_end_matches('.');
    let raw = if DOMAIN.is_match(raw) {
        raw
    } else {
        "digest.example.com"
    };
    format!("https://{raw}")
}

pub(super) fn abs(origin: &str, path: &str) -> String {
    if path.starts_with("https://") || path.starts_with("http://") {
        return path.to_owned();
    }
    format!(
        "{}/{}",
        origin.trim_end_matches('/'),
        path.trim_start_matches('/')
    )
}

pub(super) fn md_path(page: &GeoPage) -> String {
    format!("/{}", page.rel_md.trim_start_matches('/'))
}

pub(super) fn item_url(canonical: &str, id: &str) -> String {
    if id.is_empty() {
        canonical.into()
    } else {
        let id: String =
            percent_encoding::utf8_percent_encode(id, percent_encoding::CONTROLS).collect();
        format!("{canonical}#{id}")
    }
}

pub(super) fn trunc(text: &str, limit: usize) -> String {
    let text = clean_text(text);
    if text.chars().count() <= limit {
        return text;
    }
    let head: String = text.chars().take(limit - 1).collect();
    format!(
        "{}…",
        head.trim_end_matches([' ', ',', '，', '、', ';', '；', '。', '.'])
    )
}

pub(super) fn plain_math(text: &str) -> String {
    if !text.contains('$') {
        return text.to_owned();
    }
    static FORMULA: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\$([^\s$](?:[^$\r\n]*[^\s$])?)\$").unwrap());
    let mut result = String::new();
    let mut pos = 0;
    for captures in FORMULA.captures_iter(text) {
        let formula = captures.get(0).unwrap();
        let embedded_currency = text
            .as_bytes()
            .get(formula.end())
            .is_some_and(u8::is_ascii_digit);
        let escaped = text[..formula.start()]
            .bytes()
            .rev()
            .take_while(|&b| b == b'\\')
            .count()
            % 2
            == 1;
        if embedded_currency || escaped {
            continue;
        }
        result.push_str(&text[pos..formula.start()]);
        result.push_str(&captures[1]);
        pos = formula.end();
    }
    result.push_str(&text[pos..]);
    result
}

pub(super) fn clean_meta(text: &str) -> String {
    plain_math(&text.replace('\u{2011}', "-"))
}

fn origin_domain(origin: &str) -> &str {
    let raw = origin.trim();
    raw.strip_prefix("https://")
        .or_else(|| raw.strip_prefix("http://"))
        .unwrap_or(raw)
        .split('/')
        .next()
        .unwrap_or("")
        .trim()
        .trim_end_matches('.')
}

pub(super) fn custom_domain(origin: &str) -> Option<&str> {
    let domain = origin_domain(origin);
    let host = domain.split(':').next().unwrap_or(domain);
    (!host.is_empty()
        && !host.eq_ignore_ascii_case("digest.example.com")
        && !host.to_ascii_lowercase().ends_with(".pages.dev"))
    .then_some(host)
}

pub(super) fn site_alternate_names(origin: &str) -> Vec<String> {
    let mut names = Vec::new();
    if let Some(domain) = custom_domain(origin) {
        names.push(format!("AI Digest ({domain})"));
        names.push(domain.to_owned());
    }
    names.push("AI 每日简报".into());
    names.push("Daily AI Briefing".into());
    names
}

fn trunc_headline(text: &str, max_chars: usize, max_fw: f32, lang: Lang) -> String {
    let cleaned = clean_text(&clean_meta(text));
    if cleaned.chars().count() <= max_chars && full_width_len(&cleaned) <= max_fw {
        return cleaned;
    }
    let mut cut = String::new();
    let mut fw = 0.0f32;
    for (count, ch) in cleaned.chars().enumerate() {
        let w = if ch.is_ascii() { 0.5 } else { 1.0 };
        if count + 1 > max_chars.saturating_sub(1) || fw + w > (max_fw - 1.0).max(1.0) {
            break;
        }
        cut.push(ch);
        fw += w;
    }
    if lang == Lang::En {
        let cut_chars = cut.chars().count();
        let next_char = cleaned.chars().nth(cut_chars);
        if next_char.is_some_and(char::is_alphanumeric) {
            if let Some(space) = cut.rfind(' ') {
                if space >= cut.len() * 65 / 100 {
                    cut.truncate(space);
                }
            }
        }
    }
    let trimmed = cut.trim_end_matches([
        ' ', ',', ';', ':', '·', '|', '—', '-', '(', '（', '，', '；', '：', '、', '。', '.',
    ]);
    format!("{trimmed}…")
}

pub(super) fn seo_index_title(lang: Lang, origin: &str) -> String {
    match custom_domain(origin) {
        Some(domain) => {
            let domain = trunc(domain, 48);
            match lang {
                Lang::ZhCn => {
                    format!("AI Digest ({domain}) — 每日与每周前沿 AI 简报 | 模型·论文·开源工程")
                }
                Lang::En => {
                    format!("AI Digest ({domain}) — Curated Daily & Weekly Frontier AI Briefings")
                }
            }
        }
        None => lang
            .choose(
                "AI Digest — Curated Daily & Weekly Frontier AI Briefings",
                "AI Digest — 每日与每周前沿 AI 简报 | 模型·论文·开源工程",
            )
            .to_owned(),
    }
}

pub fn seo_page_title(page: &GeoPage, origin: &str, fallback_title: &str) -> String {
    if page.page_type == PageType::Index {
        return seo_index_title(page.lang, origin);
    }
    let raw_headline = page.parsed.as_ref().and_then(|parsed| {
        parsed
            .must
            .iter()
            .map(|m| m.title.as_str())
            .find(|s| !s.trim().is_empty())
            .or_else(|| {
                parsed
                    .items
                    .iter()
                    .map(|it| it.title.as_str())
                    .find(|s| !s.trim().is_empty())
            })
    });
    let suffix = if page.kind == "weekly" {
        let stamp = if !page.label.is_empty() {
            page.label.as_str()
        } else {
            page.date_iso.as_str()
        };
        match (page.lang, stamp.is_empty()) {
            (Lang::ZhCn, true) => " — AI Digest 周报".to_owned(),
            (Lang::ZhCn, false) => format!(" — AI Digest 周报 ({stamp})"),
            (Lang::En, true) => " — AI Digest Weekly".to_owned(),
            (Lang::En, false) => format!(" — AI Digest Weekly ({stamp})"),
        }
    } else {
        let stamp = if !page.date_iso.is_empty() {
            page.date_iso.as_str()
        } else {
            page.label.as_str()
        };
        match (page.lang, stamp.is_empty()) {
            (Lang::ZhCn, true) => " — AI Digest 日报".to_owned(),
            (Lang::ZhCn, false) => format!(" — AI Digest 日报 ({stamp})"),
            (Lang::En, true) => " — AI Digest Daily".to_owned(),
            (Lang::En, false) => format!(" — AI Digest Daily ({stamp})"),
        }
    };
    if let Some(raw) = raw_headline {
        let (max_chars, max_fw) = match page.lang {
            Lang::En => (70usize.saturating_sub(suffix.chars().count()).max(26), 40.0),
            Lang::ZhCn => (42, (42.0 - full_width_len(&suffix)).max(18.0)),
        };
        return format!(
            "{}{suffix}",
            trunc_headline(raw, max_chars, max_fw, page.lang)
        );
    }
    let raw_fallback = page
        .parsed
        .as_ref()
        .map(|p| p.title.as_str())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(fallback_title);
    let cleaned = clean_text(&clean_meta(raw_fallback));
    if cleaned.is_empty() {
        "AI Digest".into()
    } else if !cleaned.contains("AI Digest") {
        let head = trunc_headline(
            &cleaned,
            page.lang.choose(54, 34),
            page.lang.choose(30.0, 34.0),
            page.lang,
        );
        format!("{head} — AI Digest")
    } else {
        trunc_headline(
            &cleaned,
            page.lang.choose(68, 42),
            page.lang.choose(36.0, 42.0),
            page.lang,
        )
    }
}

pub(super) fn is_primary_citation_url(url: &str) -> bool {
    let Some(host) = url::Url::parse(url).ok().and_then(|u| {
        u.host_str()
            .map(|h| h.trim_end_matches('.').to_ascii_lowercase())
    }) else {
        return false;
    };
    let host = host.strip_prefix("www.").unwrap_or(&host);
    !(host == "reddit.com"
        || host.ends_with(".reddit.com")
        || matches!(
            host,
            "x.com" | "twitter.com" | "news.ycombinator.com" | "mp.weixin.qq.com"
        ))
}

pub(super) fn feed_sibling(feed_path: &str, filename: &str) -> String {
    if let Some((dir, _)) = feed_path.rsplit_once('/') {
        if dir.is_empty() {
            format!("/{filename}")
        } else {
            format!("{dir}/{filename}")
        }
    } else {
        format!("/{filename}")
    }
}

pub(super) fn archive_title(lang: Lang) -> &'static str {
    lang.choose(
        "AI Digest — Curated Daily & Weekly AI Briefings",
        "AI Digest — 每日与每周 AI 简报归档",
    )
}

pub(super) fn archive_desc(lang: Lang) -> &'static str {
    lang.choose(
        "Curated daily and weekly briefings on frontier AI models, research, systems engineering, and industry developments.",
        "每日与每周前沿 AI 模型发布、研究论文、工程实践与产业动态。",
    )
}

pub(super) fn archive_desc_for(lang: Lang, entries: &[&GeoPage]) -> String {
    let latest = entries.iter().max_by(|a, b| {
        a.date_iso
            .cmp(&b.date_iso)
            .then_with(|| a.kind.cmp(&b.kind))
    });
    let Some(latest) = latest else {
        return archive_desc(lang).into();
    };
    let headline = latest
        .parsed
        .as_ref()
        .and_then(|issue| {
            issue
                .must
                .first()
                .map(|m| m.title.as_str())
                .or_else(|| issue.items.first().map(|it| it.title.as_str()))
        })
        .map(clean_meta)
        .unwrap_or_default();
    if headline.is_empty() {
        return archive_desc(lang).into();
    }
    let count = entries.len();
    let raw = match lang {
        Lang::En => format!(
            "Curated daily & weekly frontier AI briefings ({count} issues). Latest ({}): {headline}.",
            latest.date_iso
        ),
        Lang::ZhCn => format!(
            "每日与每周前沿 AI 简报归档（共 {count} 期）。最新（{}）：{headline}。",
            latest.date_iso
        ),
    };
    trunc(&raw, lang.choose(158, 88))
}

pub(super) fn title(page: &GeoPage) -> &str {
    page.parsed
        .as_ref()
        .map_or(archive_title(page.lang), |issue| &issue.title)
}

pub(super) fn description(page: &GeoPage) -> &str {
    page.parsed
        .as_ref()
        .map_or(archive_desc(page.lang), |issue| &issue.description)
}

pub(super) fn canonical_edition_prefix<'a>(canonical_path: &'a str, kind: &str) -> Option<&'a str> {
    let needle = format!("/{kind}/");
    canonical_path
        .find(&needle)
        .map(|idx| &canonical_path[..idx])
}

pub(super) fn sort_recent(entries: &mut [&GeoPage]) {
    entries.sort_by_key(|p| std::cmp::Reverse((&p.date_iso, &p.kind)));
}

#[cfg(test)]
mod tests {
    use super::is_primary_citation_url;

    #[test]
    fn primary_citation_url_excludes_all_reddit_subdomains_and_social_mirrors() {
        for excluded in [
            "https://reddit.com/r/MachineLearning/comments/abc",
            "https://www.reddit.com/r/LocalLLaMA/comments/abc",
            "https://old.reddit.com/r/MachineLearning/comments/abc",
            "https://new.reddit.com/r/MachineLearning/comments/abc",
            "https://sh.reddit.com/r/MachineLearning/comments/abc",
            "https://np.reddit.com/r/MachineLearning/comments/abc",
            "https://x.com/example/status/123",
            "https://twitter.com/example/status/123",
            "https://news.ycombinator.com/item?id=123",
            "https://mp.weixin.qq.com/s/abc",
        ] {
            assert!(
                !is_primary_citation_url(excluded),
                "{excluded} must be excluded from primary citations"
            );
        }
        for primary in [
            "https://arxiv.org/abs/2501.00001",
            "https://openai.com/index/example",
            "https://notreddit.com/post",
            "https://reddit.com.example.org/post",
        ] {
            assert!(
                is_primary_citation_url(primary),
                "{primary} must be treated as a primary citation"
            );
        }
    }
}
