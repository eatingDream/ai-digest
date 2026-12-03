use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Write,
};

use chrono::{DateTime, NaiveDate, NaiveTime, TimeZone, Utc};
use serde_json::{json, Value};

use super::{
    abs, clean_meta, description, md_path, plain_math, title, GeoPage, PageType, AI_SEARCH_BOTS,
    AI_TRAIN_BOTS, AUTHOR_NAME, AUTHOR_URL, DISALLOW_ALL, SEARCH_BOTS, SEARCH_DOCS_URL,
    SKILL_INDEX, SKILL_PATH,
};
use crate::{
    i18n::Lang,
    model::{normalized_safe_url, xml_escape},
};

pub fn render_robots_txt(origin: &str, signal: &str, allow_train: bool, encrypted: bool) -> String {
    if encrypted {
        return DISALLOW_ALL.into();
    }
    let mut out = format!(
        "# AI Digest public site — search and AI agent discovery\n# Content Signals: https://contentsignals.org/\nUser-agent: *\nContent-Signal: {signal}\nAllow: /\n\n# Search Engine Crawlers\n"
    );
    for bot in SEARCH_BOTS {
        write!(out, "User-agent: {bot}\nAllow: /\n\n").unwrap();
    }
    out.push_str("# AI Search & Assistant Crawlers\n");
    for bot in AI_SEARCH_BOTS {
        write!(out, "User-agent: {bot}\nAllow: /\n\n").unwrap();
    }
    out.push_str("# AI Training & Foundation Crawlers\n");
    for bot in AI_TRAIN_BOTS {
        write!(
            out,
            "User-agent: {bot}\n{}: /\n\n",
            if allow_train { "Allow" } else { "Disallow" }
        )
        .unwrap();
    }
    writeln!(out, "Sitemap: {origin}/sitemap.xml").unwrap();
    out
}

struct SitemapEntry<'a> {
    page: &'a GeoPage,
    canonical: String,
    lastmod: &'a str,
    changefreq: &'static str,
    priority: &'static str,
}

fn ordered_sitemap_entries<'a, P: std::borrow::Borrow<GeoPage>>(
    pages: &'a [P],
    origin: &str,
) -> Vec<SitemapEntry<'a>> {
    let latest_issue_date = pages
        .iter()
        .map(std::borrow::Borrow::borrow)
        .filter(|p| p.is_canonical && p.page_type == PageType::Issue && !p.date_iso.is_empty())
        .map(|p| p.date_iso.as_str())
        .max()
        .unwrap_or("");
    let mut indexes = Vec::new();
    let mut issues = Vec::new();
    let mut seen = BTreeSet::new();
    for page in pages
        .iter()
        .map(std::borrow::Borrow::borrow)
        .filter(|p| p.is_canonical)
    {
        if page.page_type == PageType::Index {
            indexes.push(page);
        } else {
            issues.push(page);
        }
    }
    let index_rank = |path: &str| match path {
        "/" => 0u8,
        "/zh/" => 1,
        "/en/" => 2,
        _ => 3,
    };
    indexes.sort_by(|a, b| {
        index_rank(&a.canonical_path)
            .cmp(&index_rank(&b.canonical_path))
            .then_with(|| a.canonical_path.cmp(&b.canonical_path))
    });
    issues.sort_by(|a, b| {
        b.date_iso
            .cmp(&a.date_iso)
            .then_with(|| (a.kind != "weekly").cmp(&(b.kind != "weekly")))
            .then_with(|| (a.lang != Lang::ZhCn).cmp(&(b.lang != Lang::ZhCn)))
            .then_with(|| a.canonical_path.cmp(&b.canonical_path))
    });

    let mut out = Vec::with_capacity(indexes.len() + issues.len());
    for page in indexes {
        let canonical = abs(origin, &page.canonical_path);
        if !seen.insert(canonical.clone()) {
            continue;
        }
        let lastmod = if !page.date_iso.is_empty() {
            page.date_iso.as_str()
        } else {
            latest_issue_date
        };
        out.push(SitemapEntry {
            page,
            canonical,
            lastmod,
            changefreq: "daily",
            priority: "1.0",
        });
    }
    let mut lang_ranks = BTreeMap::<Lang, usize>::new();
    for page in issues {
        let canonical = abs(origin, &page.canonical_path);
        if !seen.insert(canonical.clone()) {
            continue;
        }
        let (changefreq, priority) = if page.kind == "weekly" {
            ("weekly", "0.9")
        } else {
            let rank = lang_ranks.entry(page.lang).or_insert(0);
            let is_recent = *rank < 7;
            *rank += 1;
            ("monthly", if is_recent { "0.9" } else { "0.8" })
        };
        out.push(SitemapEntry {
            page,
            canonical,
            lastmod: page.date_iso.as_str(),
            changefreq,
            priority,
        });
    }
    out
}

pub fn canonical_urls<P: std::borrow::Borrow<GeoPage>>(pages: &[P], origin: &str) -> Vec<String> {
    ordered_sitemap_entries(pages, origin)
        .into_iter()
        .map(|entry| entry.canonical)
        .collect()
}

pub fn render_sitemap_xml<P: std::borrow::Borrow<GeoPage>>(pages: &[P], origin: &str) -> String {
    let mut out = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<urlset xmlns=\"http://www.sitemaps.org/schemas/sitemap/0.9\" xmlns:xhtml=\"http://www.w3.org/1999/xhtml\">\n");
    for entry in ordered_sitemap_entries(pages, origin) {
        writeln!(
            out,
            "  <url>\n    <loc>{}</loc>",
            xml_escape(&entry.canonical)
        )
        .unwrap();
        if !entry.lastmod.is_empty() {
            writeln!(out, "    <lastmod>{}</lastmod>", xml_escape(entry.lastmod)).unwrap();
        }
        writeln!(
            out,
            "    <changefreq>{}</changefreq>\n    <priority>{}</priority>",
            entry.changefreq, entry.priority
        )
        .unwrap();
        for (key, target) in entry
            .page
            .alternates
            .iter()
            .filter(|(k, _)| k.as_str() != "x-default")
            .chain(entry.page.alternates.get_key_value("x-default"))
        {
            if normalized_safe_url(target).is_none() {
                continue;
            }
            writeln!(
                out,
                r#"    <xhtml:link rel="alternate" hreflang="{}" href="{}" />"#,
                xml_escape(key),
                xml_escape(&abs(origin, target))
            )
            .unwrap();
        }
        out.push_str("  </url>\n");
    }
    out.push_str("</urlset>\n");
    out
}

fn feed_meta(site_path: &str, lang: Lang) -> (&'static str, &'static str) {
    let title_text = match site_path {
        "/zh/" => "AI Digest（中文）",
        "/en/" => "AI Digest (English)",
        _ => "AI Digest",
    };
    let subtitle = lang.choose(
        "Curated daily and weekly frontier AI briefings",
        "每日与每周前沿 AI 简报",
    );
    (title_text, subtitle)
}

fn parse_feed_date(d: &str) -> Option<NaiveDate> {
    NaiveDate::parse_from_str(d, "%Y-%m-%d").ok()
}

pub fn render_rss_feed(
    entries: &[&GeoPage],
    origin: &str,
    feed_path: &str,
    site_path: &str,
    lang: Lang,
    now: DateTime<Utc>,
) -> String {
    let feed = xml_escape(&abs(origin, feed_path));
    let site = xml_escape(&abs(origin, site_path));
    let (title_text, subtitle) = feed_meta(site_path, lang);
    let rfc2822 = |d: NaiveDate| {
        Utc.from_utc_datetime(&d.and_time(NaiveTime::MIN))
            .to_rfc2822()
    };
    let updated = entries
        .first()
        .and_then(|p| parse_feed_date(&p.date_iso))
        .unwrap_or_else(|| now.date_naive());
    let mut out = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0" xmlns:atom="http://www.w3.org/2005/Atom">
  <channel>
    <title>{}</title>
    <link>{site}</link>
    <description>{}</description>
    <language>{}</language>
    <lastBuildDate>{}</lastBuildDate>
    <atom:link href="{feed}" rel="self" type="application/rss+xml" />
"#,
        xml_escape(title_text),
        xml_escape(subtitle),
        xml_escape(lang.hreflang()),
        xml_escape(&rfc2822(updated)),
    );
    for entry in entries.iter().take(20) {
        let url = xml_escape(&abs(origin, &entry.canonical_path));
        let date = parse_feed_date(&entry.date_iso).unwrap_or(updated);
        write!(
            out,
            r#"    <item>
      <title>{}</title>
      <link>{url}</link>
      <guid isPermaLink="true">{url}</guid>
      <pubDate>{}</pubDate>
      <description>{}</description>
    </item>
"#,
            xml_escape(&clean_meta(title(entry))),
            xml_escape(&rfc2822(date)),
            xml_escape(&clean_meta(description(entry))),
        )
        .unwrap();
    }
    out.push_str("  </channel>\n</rss>\n");
    out
}

pub fn render_json_feed(
    entries: &[&GeoPage],
    origin: &str,
    feed_path: &str,
    site_path: &str,
    lang: Lang,
) -> String {
    let (title_text, subtitle) = feed_meta(site_path, lang);
    let items: Vec<Value> = entries
        .iter()
        .take(20)
        .map(|entry| {
            let url = abs(origin, &entry.canonical_path);
            let md = abs(origin, &md_path(entry));
            let desc = clean_meta(description(entry));
            let mut item = json!({
                "id": url,
                "url": url,
                "title": clean_meta(title(entry)),
                "summary": desc,
                "content_text": desc,
                "language": entry.lang.hreflang(),
                "_markdown_url": md
            });
            if !entry.date_iso.is_empty() {
                item["date_published"] = json!(format!("{}T00:00:00Z", entry.date_iso));
            }
            if let Some(parsed) = &entry.parsed {
                if !parsed.top_tags.is_empty() {
                    item["tags"] = json!(parsed.top_tags);
                }
            }
            item
        })
        .collect();
    let feed = json!({
        "version": "https://jsonfeed.org/version/1.1",
        "title": title_text,
        "home_page_url": abs(origin, site_path),
        "feed_url": abs(origin, feed_path),
        "description": subtitle,
        "language": lang.hreflang(),
        "icon": abs(origin, "/favicon.svg"),
        "authors": [{"name": AUTHOR_NAME, "url": AUTHOR_URL}],
        "items": items
    });
    format!("{feed:#}\n")
}

pub fn render_atom_feed(
    entries: &[&GeoPage],
    origin: &str,
    feed_path: &str,
    site_path: &str,
    lang: Lang,
    now: DateTime<Utc>,
) -> String {
    let feed = xml_escape(&abs(origin, feed_path));
    let site = xml_escape(&abs(origin, site_path));
    let (title_text, subtitle) = feed_meta(site_path, lang);
    let updated = entries
        .first()
        .and_then(|p| parse_feed_date(&p.date_iso))
        .unwrap_or_else(|| now.date_naive());
    let mut out = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<feed xmlns="http://www.w3.org/2005/Atom" xml:lang="{lang}">
  <id>{feed}</id>
  <title>{title_text}</title>
  <subtitle>{subtitle}</subtitle>
  <updated>{updated}T00:00:00Z</updated>
  <link rel="self" type="application/atom+xml" href="{feed}" />
  <link rel="alternate" type="text/html" href="{site}" />
  <author><name>AI Digest</name></author>
"#
    );
    for entry in entries.iter().take(20) {
        let url = xml_escape(&abs(origin, &entry.canonical_path));
        let md = xml_escape(&abs(origin, &md_path(entry)));
        let date = parse_feed_date(&entry.date_iso).unwrap_or(updated);
        write!(
            out,
            r#"  <entry>
    <id>{url}</id>
    <title>{}</title>
    <updated>{date}T00:00:00Z</updated>
    <link rel="alternate" type="text/html" href="{url}" />
    <link rel="alternate" type="text/markdown" href="{md}" />
    <summary>{}</summary>
  </entry>
"#,
            xml_escape(&plain_math(title(entry))),
            xml_escape(&plain_math(description(entry)))
        )
        .unwrap();
    }
    out.push_str("</feed>\n");
    out
}

pub fn render_api_catalog(origin: &str, search: bool, lang_paths: bool) -> String {
    let mut items = vec![
        json!({"href": abs(origin, "/sitemap.xml"), "type": "application/xml"}),
        json!({"href": abs(origin, "/feed.xml"), "type": "application/atom+xml"}),
        json!({"href": abs(origin, "/rss.xml"), "type": "application/rss+xml"}),
        json!({"href": abs(origin, "/feed.json"), "type": "application/feed+json"}),
    ];
    if lang_paths {
        for lang_dir in ["/zh/", "/en/"] {
            items.push(json!({"href": abs(origin, &format!("{lang_dir}feed.xml")), "type": "application/atom+xml"}));
            items.push(json!({"href": abs(origin, &format!("{lang_dir}rss.xml")), "type": "application/rss+xml"}));
            items.push(json!({"href": abs(origin, &format!("{lang_dir}feed.json")), "type": "application/feed+json"}));
        }
    }
    let mut root_entry = json!({
        "anchor": abs(origin, "/"),
        "describedby": [
            {"href": abs(origin, "/llms.txt"), "type": "text/markdown"},
            {"href": abs(origin, "/llms-full.txt"), "type": "text/markdown"}
        ],
        "service-doc": [
            {"href": abs(origin, &format!("/{SKILL_PATH}")), "type": "text/markdown"}
        ],
        "item": items
    });
    if search {
        root_entry["search"] = json!([
            {"href": abs(origin, "/.well-known/search"), "type": "text/markdown"}
        ]);
    }
    let mut linkset = vec![root_entry];
    if search {
        linkset.push(json!({
            "anchor": abs(origin, "/.well-known/search"),
            "service-doc": [
                {"href": SEARCH_DOCS_URL, "type": "text/html"},
                {"href": abs(origin, "/llms.txt"), "type": "text/markdown"}
            ],
            "service-desc": [
                {"href": abs(origin, &format!("/{SKILL_PATH}")), "type": "text/markdown"}
            ],
            "describedby": [
                {"href": abs(origin, "/search-index.json"), "type": "application/json"}
            ]
        }));
    }
    linkset.push(json!({
        "anchor": abs(origin, &format!("/{SKILL_INDEX}")),
        "service-desc": [
            {"href": abs(origin, &format!("/{SKILL_PATH}")), "type": "text/markdown"}
        ]
    }));
    let catalog = json!({"linkset": linkset});
    format!("{catalog:#}\n")
}
