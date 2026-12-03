use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Write,
    sync::LazyLock,
};

use chrono::{DateTime, SecondsFormat, Utc};
use regex::Regex;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use super::{
    abs, archive_desc_for, canonical_edition_prefix, custom_domain, description, feed_sibling,
    item_url, md_path, plain_math, seo_index_title, title, trunc, GeoPage, PageType,
    AGENT_SKILLS_SCHEMA, API_CATALOG_PATH, AUTHOR_NAME, HUB_URL, LLMS_FULL_BUDGET, REPO_URL,
    SEARCH_DOCS_URL, SEARCH_INSTRUCTIONS, SKILL_INDEX, SKILL_PATH,
};
use crate::{
    i18n::{self, Lang},
    model::{normalized_safe_url, ParsedIssue, ParsedItem, SearchDoc},
};

fn quote(value: &str) -> String {
    json!(value).to_string()
}

fn agent_frontmatter(out: &mut String, origin: &str, search: bool) {
    if search {
        writeln!(
            out,
            "agent:\n  instructions: {}\n  endpoint: {}\n  method: \"GET\"\n  documentation: {}",
            quote(SEARCH_INSTRUCTIONS),
            quote(&abs(origin, "/.well-known/search?q={query}")),
            quote(SEARCH_DOCS_URL)
        )
        .unwrap();
    }
}

fn add_json_ld(out: &mut String, ld: Option<&Value>) {
    if let Some(ld) = ld {
        writeln!(out, "```json\n{ld}\n```").unwrap();
    }
}

/// Escape Markdown control syntax and raw HTML angle brackets while preserving
/// `$...$` inline math spans intact so plain text cannot inject active links or HTML.
pub(super) fn md_escape_text(text: &str) -> String {
    static MATH: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\$([^\s$](?:[^$\r\n]*[^\s$])?)\$").unwrap());
    let escape_plain = |s: &str, out: &mut String| {
        for (line_idx, line) in s.split('\n').enumerate() {
            if line_idx > 0 {
                out.push('\n');
            }
            let leading_ws = line.len() - line.trim_start_matches([' ', '\t']).len();
            out.push_str(&line[..leading_ws]);
            let rest = &line[leading_ws..];
            let mut chars = rest.chars().peekable();
            if chars.peek() == Some(&'#') {
                out.push('\\');
            }
            for ch in chars {
                if matches!(ch, '\\' | '<' | '>' | '[' | ']') {
                    out.push('\\');
                }
                out.push(ch);
            }
        }
    };
    let mut out = String::with_capacity(text.len());
    let mut pos = 0;
    for m in MATH.find_iter(text) {
        escape_plain(&text[pos..m.start()], &mut out);
        out.push_str(m.as_str());
        pos = m.end();
    }
    escape_plain(&text[pos..], &mut out);
    out
}

pub(super) fn md_link(label: &str, href: &str) -> String {
    let label = label
        .replace('\\', "\\\\")
        .replace('[', "\\[")
        .replace(']', "\\]");
    let Some(href) = normalized_safe_url(href) else {
        return label;
    };
    let href = href
        .replace('(', "%28")
        .replace(')', "%29")
        .replace('<', "%3C")
        .replace('>', "%3E");
    format!("[{label}]({href})")
}

pub fn render_issue_markdown(
    parsed: &ParsedIssue,
    page: &GeoPage,
    origin: &str,
    search: bool,
    ld: Option<&Value>,
) -> String {
    let canonical = abs(origin, &page.canonical_path);
    let md = abs(origin, &md_path(page));
    let mut out = format!(
        "---\ntitle: {}\ndescription: {}\ndate: {}\nkind: {}\nlang: {}\ncanonical: {}\nurl: {}\nitems_count: {}\n",
        quote(&parsed.title),
        quote(&plain_math(&parsed.description)),
        quote(&page.date_iso),
        quote(&page.kind),
        quote(page.lang.as_str()),
        quote(&canonical),
        quote(&md),
        parsed.items_count
    );
    if !parsed.top_tags.is_empty() {
        writeln!(out, "tags: {}", json!(parsed.top_tags)).unwrap();
    }
    agent_frontmatter(&mut out, origin, search);
    let parts = [&parsed.period_line, &parsed.stats_line]
        .into_iter()
        .filter(|p| !p.is_empty())
        .map(|p| p.as_str())
        .chain(std::iter::once("[HTML]"))
        .collect::<Vec<_>>()
        .join(" · ");
    writeln!(
        out,
        "---\n\n# {}\n\n> {parts}({canonical}) · [llms.txt]({origin}/llms.txt)\n",
        md_escape_text(&parsed.title)
    )
    .unwrap();
    if !parsed.must.is_empty() {
        writeln!(out, "## {}\n", page.lang.choose("Must Read", "必读精选")).unwrap();
        for row in &parsed.must {
            let title = if row.anchor.starts_with('#') {
                md_link(&row.title, &format!("{canonical}{}", row.anchor))
            } else {
                md_escape_text(&row.title)
            };
            if row.dek.is_empty() {
                writeln!(out, "- **{title}**").unwrap();
            } else {
                writeln!(out, "- **{title}** — {}", md_escape_text(&row.dek)).unwrap();
            }
        }
        out.push('\n');
    }
    if !parsed.themes.is_empty() {
        writeln!(out, "## {}\n", i18n::t(page.lang, "themes")).unwrap();
        for theme in &parsed.themes {
            if !theme.title.is_empty() {
                writeln!(out, "### {}\n", md_escape_text(&theme.title)).unwrap();
            }
            writeln!(out, "{}\n", md_escape_text(&theme.body)).unwrap();
        }
    }
    if parsed.sections.is_empty() {
        for item in &parsed.items {
            format_item(&mut out, item, &canonical, page.lang);
        }
    } else {
        for section in &parsed.sections {
            let title = if section.title.is_empty() {
                page.lang.choose("Items", "精选条目").to_owned()
            } else {
                md_escape_text(&section.title)
            };
            writeln!(out, "## {title}\n").unwrap();
            for item in &section.items {
                format_item(&mut out, item, &canonical, page.lang);
            }
        }
        for item in parsed.items.iter().filter(|item| {
            item.section.is_empty()
                && !parsed
                    .sections
                    .iter()
                    .flat_map(|s| &s.items)
                    .any(|it| it == *item)
        }) {
            format_item(&mut out, item, &canonical, page.lang);
        }
    }
    add_json_ld(&mut out, ld);
    format!("{}\n", out.trim_end())
}

fn format_item(out: &mut String, item: &ParsedItem, canonical: &str, lang: Lang) {
    let number = if item.number.is_empty() {
        String::new()
    } else {
        format!("{}. ", item.number)
    };
    writeln!(out, "### {number}{}", md_escape_text(&item.title)).unwrap();
    let mut parts = Vec::new();
    if !item.source.is_empty() {
        parts.push(format!("Source: {}", md_escape_text(&item.source)));
    }
    if !item.when.is_empty() {
        parts.push(format!("Date: {}", md_escape_text(&item.when)));
    }
    if !item.tags.is_empty() {
        let escaped_tags: Vec<_> = item.tags.iter().map(|t| md_escape_text(t)).collect();
        parts.push(format!("Tags: {}", escaped_tags.join(", ")));
    }
    if !item.id.is_empty() {
        parts.push(md_link("Permalink", &item_url(canonical, &item.id)));
    }
    if !parts.is_empty() {
        writeln!(out, "*{}*", parts.join(" | ")).unwrap();
    }
    out.push('\n');
    for (label, body) in [
        ("", &item.dek),
        (i18n::t(lang, "label_look"), &item.look),
        (i18n::t(lang, "label_detail"), &item.detail),
        ("", &item.extra),
    ] {
        if body.is_empty() {
            continue;
        }
        if !label.is_empty() {
            write!(out, "**{label}**: ").unwrap();
        }
        writeln!(out, "{}\n", md_escape_text(body)).unwrap();
    }
    if !item.links.is_empty() {
        let links = item
            .links
            .iter()
            .map(|(title, href)| md_link(title, href))
            .collect::<Vec<_>>();
        writeln!(out, "Links: {}\n", links.join(" · ")).unwrap();
    }
}

pub fn render_index_markdown(
    page: &GeoPage,
    entries: &[&GeoPage],
    origin: &str,
    search: bool,
    ld: Option<&Value>,
) -> String {
    let heading = seo_index_title(page.lang, origin);
    let desc = archive_desc_for(page.lang, entries);
    let mut out = format!(
        "---\ntitle: {}\ndescription: {}\nlang: {}\ncanonical: {}\nurl: {}\n",
        quote(&heading),
        quote(&desc),
        quote(page.lang.as_str()),
        quote(&abs(origin, &page.canonical_path)),
        quote(&abs(origin, &md_path(page)))
    );
    if !page.date_iso.is_empty() {
        writeln!(out, "updated: {}", quote(&page.date_iso)).unwrap();
    }
    agent_frontmatter(&mut out, origin, search);
    let identity = match page.lang {
        Lang::En => format!(
            "Canonical site: {origin}/ — Independent bilingual (`zh-CN` / `en`) daily and weekly briefings on frontier AI models, research papers, open-source engineering, compute, and safety, curated from ~155 primary AI sources (arXiv, Hugging Face, GitHub, and research labs) by [{AUTHOR_NAME}]({HUB_URL}) ([GitHub]({REPO_URL}))."
        ),
        Lang::ZhCn => format!(
            "官方站点：{origin}/ — 独立双语（`zh-CN` / `en`）每日与每周前沿 AI 简报，从 arXiv、Hugging Face、GitHub 与前沿实验室等约 155 个一手 AI 信源精选模型发布、学术论文、开源工程、算力与安全动态，由 [{AUTHOR_NAME}]({HUB_URL})（[开源仓库]({REPO_URL})）维护发布。"
        ),
    };
    writeln!(
        out,
        "---\n\n# {}\n\n> {identity}\n\n## {}\n",
        md_escape_text(&heading),
        page.lang.choose("Agent Resources", "Agent 与订阅入口")
    )
    .unwrap();
    let rss_url = abs(origin, &feed_sibling(&page.feed_path, "rss.xml"));
    let json_feed_url = abs(origin, &feed_sibling(&page.feed_path, "feed.json"));
    writeln!(
        out,
        "- [llms.txt]({origin}/llms.txt): Site directory for AI agents\n- [llms-full.txt]({origin}/llms-full.txt): Expanded Markdown of recent issues\n- [API Catalog]({origin}/{API_CATALOG_PATH}): RFC 9727 machine-readable endpoint catalog\n- [Atom Feed]({}): Atom subscription feed\n- [RSS Feed]({rss_url}): RSS 2.0 subscription feed\n- [JSON Feed]({json_feed_url}): JSON Feed 1.1 subscription feed\n- [Sitemap]({origin}/sitemap.xml): Canonical XML sitemap",
        abs(origin, &page.feed_path)
    )
    .unwrap();
    if search {
        writeln!(
            out,
            "- [Search for Agents]({origin}/.well-known/search?q={{query}}): Site-wide keyword and natural-language Markdown search (`GET` and `QUERY`)"
        )
        .unwrap();
    }
    out.push('\n');
    if !entries.is_empty() {
        writeln!(
            out,
            "## {}\n",
            page.lang.choose("Latest Issues", "最新一期")
        )
        .unwrap();
        for (kind, label) in [("daily", "Daily"), ("weekly", "Weekly")] {
            if let Some(entry) = entries.iter().find(|e| e.kind == kind) {
                writeln!(
                    out,
                    "- **{label}**: {} ([HTML]({})) — {}",
                    md_link(title(entry), &abs(origin, &md_path(entry))),
                    abs(origin, &entry.canonical_path),
                    md_escape_text(description(entry))
                )
                .unwrap();
            }
        }
        writeln!(out, "\n## {}\n", page.lang.choose("Archive", "归档目录")).unwrap();
        for entry in entries.iter().take(40) {
            writeln!(
                out,
                "- `{}` {} ([HTML]({})): {}",
                entry.date_iso,
                md_link(title(entry), &abs(origin, &md_path(entry))),
                abs(origin, &entry.canonical_path),
                md_escape_text(description(entry))
            )
            .unwrap();
        }
        out.push('\n');
    }
    add_json_ld(&mut out, ld);
    format!("{}\n", out.trim_end())
}

fn alias_matches_canonical_prefix(page: &GeoPage) -> bool {
    canonical_edition_prefix(&page.canonical_path, &page.kind)
        .is_some_and(|prefix| page.url_path == format!("{prefix}/{}/latest", page.kind))
}

pub(super) fn dedup_aliases<'a>(aliases: &[&'a GeoPage]) -> Vec<&'a GeoPage> {
    let mut best = BTreeMap::<(Lang, &str), (usize, &'a GeoPage)>::new();
    for (idx, &page) in aliases.iter().enumerate() {
        let key = (page.lang, page.kind.as_str());
        match best.get_mut(&key) {
            None => {
                best.insert(key, (idx, page));
            }
            Some(slot) => {
                if !alias_matches_canonical_prefix(slot.1) && alias_matches_canonical_prefix(page) {
                    slot.1 = page;
                }
            }
        }
    }
    let mut ordered: Vec<(usize, &'a GeoPage)> = best.into_values().collect();
    ordered.sort_by_key(|(idx, _)| *idx);
    ordered.into_iter().map(|(_, page)| page).collect()
}

pub(super) fn latest_md_for_lang(
    lang: Lang,
    aliases: &[&GeoPage],
    entries: &BTreeMap<Lang, Vec<&GeoPage>>,
) -> Option<String> {
    aliases
        .iter()
        .find(|p| p.lang == lang && p.kind == "daily")
        .or_else(|| {
            aliases
                .iter()
                .find(|p| p.lang == lang && p.kind == "weekly")
        })
        .or_else(|| entries.get(&lang).and_then(|list| list.first()))
        .map(|p| md_path(p))
}

pub fn render_llms_txt(
    origin: &str,
    entries: &BTreeMap<Lang, Vec<&GeoPage>>,
    aliases: &[&GeoPage],
    search: bool,
    worker: bool,
) -> String {
    let negotiation = if worker {
        " Request `Accept: text/markdown` for content negotiation."
    } else {
        ""
    };
    let heading = match custom_domain(origin) {
        Some(domain) => format!("AI Digest ({domain})"),
        None => "AI Digest".to_owned(),
    };
    let mut out = format!(
        "# {heading}\n\n> Canonical site: {origin}/ — Independent bilingual (`zh-CN` / `en`) daily and weekly briefings on frontier AI models, research papers, open-source systems engineering, compute, and safety, curated from ~155 primary AI sources (arXiv, Hugging Face, GitHub, and research labs) by [{AUTHOR_NAME}]({HUB_URL}) ([source repository]({REPO_URL})). Pages have direct `.md` mirrors.{negotiation}\n\n## Agent Endpoints\n\n"
    );
    if search {
        writeln!(
            out,
            "- [Search for Agents]({origin}/.well-known/search?q={{query}}): Site-wide Markdown search supporting `GET ?q=...` and HTTP `QUERY` (`text/plain` or JSON `{{\"q\":\"...\"}}`).\n- [Archive Search Index JSON]({origin}/search-index.json): Structured JSON search index of all canonical items."
        )
        .unwrap();
    }
    writeln!(
        out,
        "- [API Catalog (RFC 9727)]({origin}/{API_CATALOG_PATH}): Machine-readable `application/linkset+json` discovery catalog.\n- [Full Recent Digest Bundle]({origin}/llms-full.txt): Combined Markdown of the latest daily and weekly issues.\n- [Agent Skills Discovery]({origin}/{SKILL_INDEX}): Machine-readable usage instructions for AI agents.\n- [XML Sitemap]({origin}/sitemap.xml): Canonical URL index with reciprocal `hreflang` alternates.\n- [Atom Feed]({origin}/feed.xml) · [RSS 2.0 Feed]({origin}/rss.xml) · [JSON Feed 1.1]({origin}/feed.json): Machine-readable subscription feeds."
    )
    .unwrap();
    let archive_links: Vec<String> = entries
        .iter()
        .filter_map(|(&lang, list)| {
            let first = list.first()?;
            let prefix = canonical_edition_prefix(&first.canonical_path, &first.kind).unwrap_or("");
            Some(format!(
                "[{} Archive Index]({origin}{prefix}/index.md)",
                lang.choose("English", "Chinese")
            ))
        })
        .collect();
    if !archive_links.is_empty() {
        writeln!(
            out,
            "- {}: Full Markdown archive directory.",
            archive_links.join(" · ")
        )
        .unwrap();
    }
    out.push('\n');
    let unique_aliases = dedup_aliases(aliases);
    if !unique_aliases.is_empty() {
        out.push_str("## Latest Briefings\n\n");
        for p in unique_aliases {
            let kind = if p.kind == "weekly" {
                "Weekly"
            } else {
                "Daily"
            };
            let label = format!("{} {kind} Latest ({})", p.lang, title(p));
            writeln!(
                out,
                "- {}: {}",
                md_link(&label, &abs(origin, &md_path(p))),
                md_escape_text(description(p))
            )
            .unwrap();
        }
        out.push('\n');
    }
    for (&lang, entries) in entries {
        if entries.is_empty() {
            continue;
        }
        writeln!(
            out,
            "## {}\n",
            lang.choose(
                "Recent English Briefings (en)",
                "Recent Chinese Briefings (zh-CN)"
            )
        )
        .unwrap();
        for entry in entries.iter().take(25) {
            let label = format!("{} ({})", title(entry), entry.date_iso);
            writeln!(
                out,
                "- {}: {}",
                md_link(&label, &abs(origin, &md_path(entry))),
                md_escape_text(description(entry))
            )
            .unwrap();
        }
        out.push('\n');
    }
    format!("{}\n", out.trim_end())
}

fn format_llms_full_block(origin: &str, page: &GeoPage, md: &str) -> String {
    let body = md
        .strip_prefix("---\n")
        .and_then(|s| s.split_once("\n---\n"))
        .map_or(md, |(_, body)| body);
    let body = body
        .rsplit_once("\n```json\n")
        .filter(|(_, tail)| tail.starts_with('{') && tail.trim_end().ends_with("```"))
        .map_or(body, |(before, _)| before);
    format!(
        "---\nSource-URL: {}\nMarkdown-URL: {}\n\n{}\n\n",
        abs(origin, &page.canonical_path),
        abs(origin, &md_path(page)),
        body.trim()
    )
}

pub fn render_llms_full_txt(origin: &str, issues: &[(&GeoPage, String)], search: bool) -> String {
    render_llms_full_txt_lazy(
        origin,
        issues
            .iter()
            .map(|(p, md)| (*p, Ok(md.as_str().to_owned()))),
        search,
    )
    .expect("in-memory llms-full rendering is infallible")
}

pub(super) fn render_llms_full_txt_lazy<'a>(
    origin: &str,
    issues: impl IntoIterator<Item = (&'a GeoPage, anyhow::Result<String>)>,
    search: bool,
) -> anyhow::Result<String> {
    let search = if search {
        format!(" | Search: {origin}/.well-known/search?q={{query}}")
    } else {
        String::new()
    };
    let mut out = format!(
        "# AI Digest — Recent Briefings (Full Markdown)\n\n> Source: {origin}/ | Directory: {origin}/llms.txt{search}\n\n"
    );
    for (page, md_res) in issues {
        let md = md_res?;
        let block = format_llms_full_block(origin, page, &md);
        if out.len() + block.len() > LLMS_FULL_BUDGET {
            break;
        }
        out.push_str(&block);
    }
    Ok(format!("{}\n", out.trim_end()))
}

pub fn render_agent_skill_files(
    origin: &str,
    zh_latest: Option<&str>,
    en_latest: Option<&str>,
    search: bool,
    worker: bool,
) -> (String, String) {
    let mut skill = format!(
        "---\nname: ai-digest-reader\ndescription: Read and search curated daily and weekly AI briefings from AI Digest in clean Markdown.\n---\n\n# AI Digest Reader Skill\n\nUse the site's Markdown endpoints to read the briefings.\n\n## Quick Start\n\n1. Fetch the site directory at `{origin}/llms.txt`.\n"
    );
    let has_latest = zh_latest.is_some() || en_latest.is_some();
    if has_latest {
        skill.push_str("2. Fetch the latest daily briefing as Markdown.\n");
        if let Some(zh) = zh_latest {
            writeln!(skill, "   - Chinese at `{origin}{zh}`").unwrap();
        }
        if let Some(en) = en_latest {
            writeln!(skill, "   - English at `{origin}{en}`").unwrap();
        }
    }
    if worker {
        let step = if has_latest { 3 } else { 2 };
        writeln!(
            skill,
            "{step}. Send `Accept: text/markdown` to request Markdown from an HTML page URL."
        )
        .unwrap();
    }
    if search {
        writeln!(
            skill,
            "\n## Site-Wide Search\n\n```sh\ncurl --get \"{origin}/.well-known/search\" --data-urlencode \"q=reasoning models\"\n```\n\nHTTP `QUERY` accepts `text/plain` or JSON `{{\"q\": \"...\"}}`."
        )
        .unwrap();
    }
    writeln!(
        skill,
        "\n## Feeds & Discovery\n\n- RFC 9727 API Catalog at `{origin}/{API_CATALOG_PATH}`\n- Expanded recent bundle at `{origin}/llms-full.txt`\n- XML Sitemap at `{origin}/sitemap.xml`\n- Atom Feed at `{origin}/feed.xml`, RSS 2.0 at `{origin}/rss.xml`, JSON Feed 1.1 at `{origin}/feed.json`"
    )
    .unwrap();
    if search {
        writeln!(
            skill,
            "- Archive JSON index at `{origin}/search-index.json`"
        )
        .unwrap();
    }
    let digest = format!("sha256:{}", hex::encode(Sha256::digest(skill.as_bytes())));
    let index = json!({
        "$schema": AGENT_SKILLS_SCHEMA,
        "skills": [{
            "name": "ai-digest-reader",
            "type": "skill-md",
            "description": "Read and search curated daily and weekly AI briefings from AI Digest using native Markdown endpoints and llms.txt.",
            "url": format!("/{SKILL_PATH}"),
            "digest": digest
        }]
    });
    (skill, format!("{index:#}\n"))
}

#[derive(serde::Serialize)]
struct SearchIndex<'a> {
    v: u8,
    origin: &'a str,
    generated: String,
    docs: Vec<SearchDoc>,
}

fn collect_search_index<'a, P: std::borrow::Borrow<GeoPage>>(
    pages: &[P],
    origin: &'a str,
    now: DateTime<Utc>,
) -> SearchIndex<'a> {
    let mut docs = Vec::new();
    let mut seen = BTreeSet::new();
    for page in pages
        .iter()
        .map(std::borrow::Borrow::borrow)
        .filter(|p| p.is_canonical && p.page_type == PageType::Issue)
    {
        let Some(issue) = &page.parsed else {
            continue;
        };
        let url = abs(origin, &page.canonical_path);
        for item in &issue.items {
            let key = if item.id.is_empty() {
                &item.number
            } else {
                &item.id
            };
            if !seen.insert((page.lang, &page.kind, &page.label, key)) {
                continue;
            }
            let snippet = [&item.dek, &item.look, &item.detail]
                .into_iter()
                .filter(|s| !s.is_empty())
                .map(|s| s.as_str())
                .collect::<Vec<_>>()
                .join(" ");
            docs.push(SearchDoc {
                url: item_url(&url, &item.id),
                markdown: md_path(page),
                lang: page.lang,
                kind: page.kind.clone(),
                date: page.date_iso.clone(),
                issue_title: plain_math(&issue.title),
                title: plain_math(&item.title),
                source: item.source.clone(),
                tags: item.tags.clone(),
                snippet: trunc(&plain_math(&snippet), 420),
                links: item
                    .links
                    .iter()
                    .filter_map(|(_, url)| normalized_safe_url(url))
                    .take(2)
                    .collect(),
            });
        }
    }
    SearchIndex {
        v: 1,
        origin,
        generated: now.to_rfc3339_opts(SecondsFormat::Secs, true),
        docs,
    }
}

pub fn build_search_index<P: std::borrow::Borrow<GeoPage>>(
    pages: &[P],
    origin: &str,
    now: DateTime<Utc>,
) -> Value {
    serde_json::to_value(collect_search_index(pages, origin, now))
        .expect("SearchIndex serializes to JSON Value")
}

pub(super) fn render_search_index_json<P: std::borrow::Borrow<GeoPage>>(
    pages: &[P],
    origin: &str,
    now: DateTime<Utc>,
) -> String {
    let mut text = serde_json::to_string(&collect_search_index(pages, origin, now))
        .expect("SearchIndex serializes to JSON string");
    text.push('\n');
    text
}
