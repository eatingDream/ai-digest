use std::{collections::BTreeSet, fmt::Write, sync::LazyLock};

use anyhow::{ensure, Context, Result};
use regex::Regex;
use serde_json::{json, Value};

use super::{
    abs, archive_desc, archive_desc_for, archive_title, canonical_edition_prefix, clean_meta,
    feed_sibling, is_primary_citation_url, item_url, md_path, seo_page_title, site_alternate_names,
    sort_recent, title, trunc, GeoPage, PageType, AUTHOR_NAME, AUTHOR_URL, HUB_URL, OG_CARD_PATH,
    PUBLISHER_NAME, REPO_URL, SEARCH_DOCS_URL, SEARCH_INSTRUCTIONS,
};
use crate::{
    assets,
    model::{
        clean_text, escape_json_for_script, html_escape as esc, normalized_safe_url,
        safe_external_url, strip_marked, strip_tracking_params, ParsedIssue,
    },
};

fn publisher_json(origin: &str) -> Value {
    let base = abs(origin, "/");
    let og_image = abs(origin, &format!("/{OG_CARD_PATH}"));
    json!({
        "@type": "Organization",
        "@id": format!("{base}#publisher"),
        "name": PUBLISHER_NAME,
        "alternateName": site_alternate_names(origin),
        "url": base,
        "logo": {
            "@type": "ImageObject",
            "url": og_image,
            "width": 1200,
            "height": 630
        },
        "founder": {
            "@type": "Person",
            "name": AUTHOR_NAME,
            "url": AUTHOR_URL,
            "sameAs": [HUB_URL, AUTHOR_URL]
        },
        "sameAs": [HUB_URL, REPO_URL, AUTHOR_URL]
    })
}

pub fn build_issue_json_ld(parsed: &ParsedIssue, page: &GeoPage, origin: &str) -> Value {
    let canonical = abs(origin, &page.canonical_path);
    let base = abs(origin, "/");
    let og_image = abs(origin, &format!("/{OG_CARD_PATH}"));
    let headline = clean_meta(&parsed.title);
    let description = clean_meta(&parsed.description);
    let mut article = json!({
        "@type": "NewsArticle",
        "@id": format!("{canonical}#article"),
        "headline": headline,
        "description": description,
        "inLanguage": page.lang.hreflang(),
        "isAccessibleForFree": true,
        "url": canonical,
        "mainEntityOfPage": {"@type": "WebPage", "@id": canonical},
        "image": {"@type": "ImageObject", "url": og_image, "width": 1200, "height": 630},
        "author": {"@type": "Person", "name": AUTHOR_NAME, "url": AUTHOR_URL, "sameAs": [HUB_URL, AUTHOR_URL]},
        "isPartOf": {"@type": "WebSite", "@id": format!("{base}#website"), "name": PUBLISHER_NAME, "url": base},
        "publisher": publisher_json(origin),
        "encoding": {"@type": "MediaObject", "encodingFormat": "text/markdown", "contentUrl": abs(origin, &md_path(page))}
    });
    if !page.date_iso.is_empty() {
        article["datePublished"] = json!(page.date_iso);
        article["dateModified"] = json!(page.date_iso);
    }
    if !parsed.top_tags.is_empty() {
        article["keywords"] = json!(parsed.top_tags.join(", "));
        let about: Vec<Value> = parsed
            .top_tags
            .iter()
            .map(|tag| clean_text(&clean_meta(tag)))
            .filter(|tag| !tag.is_empty())
            .map(|name| json!({"@type": "Thing", "name": name}))
            .collect();
        if !about.is_empty() {
            article["about"] = json!(about);
        }
    }
    let mut seen_citations = BTreeSet::new();
    let mut primary_citations = Vec::new();
    let mut other_citations = Vec::new();
    for item in &parsed.items {
        for (_, href) in &item.links {
            let Some(safe) = safe_external_url(href) else {
                continue;
            };
            let clean = strip_tracking_params(&safe);
            if !seen_citations.insert(clean.clone()) {
                continue;
            }
            if is_primary_citation_url(&clean) {
                primary_citations.push(clean);
            } else {
                other_citations.push(clean);
            }
        }
    }
    let citations: Vec<String> = primary_citations
        .into_iter()
        .chain(other_citations)
        .take(25)
        .collect();
    if !citations.is_empty() {
        article["citation"] = json!(citations);
    }
    let items: Vec<_> = parsed
        .items
        .iter()
        .take(20)
        .enumerate()
        .map(|(i, item)| {
            let mut list = json!({
                "@type": "ListItem",
                "position": i + 1,
                "name": clean_meta(&item.title),
                "url": item_url(&canonical, &item.id)
            });
            if !item.dek.is_empty() {
                list["description"] = json!(trunc(&clean_meta(&item.dek), 180));
            }
            list
        })
        .collect();
    if !items.is_empty() {
        article["mainEntity"] = json!({
            "@type": "ItemList",
            "numberOfItems": parsed.items_count,
            "itemListElement": items
        });
    }
    let edition_prefix =
        canonical_edition_prefix(&page.canonical_path, &page.kind).unwrap_or_default();
    let home_url = abs(origin, &format!("{edition_prefix}/"));
    let kind_label = if page.kind == "weekly" {
        page.lang.choose("Weekly", "周报")
    } else {
        page.lang.choose("Daily", "日报")
    };
    let kind_path = if page.kind.is_empty() {
        format!("{edition_prefix}/")
    } else {
        format!("{edition_prefix}/{}/latest", page.kind)
    };
    let breadcrumbs = json!({
        "@type": "BreadcrumbList",
        "@id": format!("{canonical}#breadcrumb"),
        "itemListElement": [
            {"@type": "ListItem", "position": 1, "name": PUBLISHER_NAME, "item": home_url},
            {"@type": "ListItem", "position": 2, "name": kind_label, "item": abs(origin, &kind_path)},
            {"@type": "ListItem", "position": 3, "name": headline, "item": canonical}
        ]
    });
    json!({"@context": "https://schema.org", "@graph": [article, breadcrumbs]})
}

pub fn build_index_json_ld(
    page: &GeoPage,
    origin: &str,
    entries: &[&GeoPage],
    search: bool,
) -> Value {
    let canonical = abs(origin, &page.canonical_path);
    let base = abs(origin, "/");
    let site_id = format!("{base}#website");
    let pub_id = format!("{base}#publisher");
    let description = archive_desc_for(page.lang, entries);
    let search_template = if search {
        abs(origin, "/.well-known/search?q={search_term_string}")
    } else {
        abs(origin, "/?q={search_term_string}")
    };
    let site = json!({
        "@type": "WebSite",
        "@id": site_id,
        "name": PUBLISHER_NAME,
        "alternateName": site_alternate_names(origin),
        "url": base,
        "description": archive_desc(page.lang),
        "inLanguage": ["zh-Hans", "en"],
        "publisher": {"@id": pub_id},
        "sameAs": [HUB_URL, REPO_URL, AUTHOR_URL],
        "potentialAction": {
            "@type": "SearchAction",
            "target": {
                "@type": "EntryPoint",
                "urlTemplate": search_template
            },
            "query-input": "required name=search_term_string"
        }
    });
    let name = page
        .lang
        .choose("AI Digest — Archive", "AI Digest — 归档目录");
    let mut collection = json!({
        "@type": "CollectionPage",
        "@id": canonical,
        "name": name,
        "description": description,
        "url": canonical,
        "inLanguage": page.lang.hreflang(),
        "isPartOf": {"@id": site_id},
        "publisher": {"@id": pub_id}
    });
    if !page.date_iso.is_empty() {
        collection["dateModified"] = json!(page.date_iso);
    }
    if !entries.is_empty() {
        let mut sorted = entries.to_vec();
        sort_recent(&mut sorted);
        let items: Vec<_> = sorted
            .iter()
            .take(20)
            .enumerate()
            .map(|(i, row)| {
                json!({
                    "@type": "ListItem",
                    "position": i + 1,
                    "name": clean_meta(title(row)),
                    "url": abs(origin, &row.canonical_path)
                })
            })
            .collect();
        collection["mainEntity"] = json!({
            "@type": "ItemList",
            "numberOfItems": sorted.len(),
            "itemListElement": items
        });
    }
    json!({
        "@context": "https://schema.org",
        "@graph": [publisher_json(origin), site, collection]
    })
}

pub fn build_geo_head_tags(
    page: &GeoPage,
    origin: &str,
    title: &str,
    description: &str,
    search: bool,
    ld: Option<&Value>,
) -> String {
    let canonical = esc(&abs(origin, &page.canonical_path));
    let md = esc(&abs(origin, &md_path(page)));
    let atom_feed = esc(&abs(origin, &page.feed_path));
    let rss_feed = esc(&abs(origin, &feed_sibling(&page.feed_path, "rss.xml")));
    let json_feed = esc(&abs(origin, &feed_sibling(&page.feed_path, "feed.json")));
    let og_image = esc(&abs(origin, &format!("/{OG_CARD_PATH}")));
    let title = esc(&clean_meta(title));
    let description = esc(&clean_meta(description));
    let mut tags = format!(
        r#"<meta name="robots" content="index,follow,max-snippet:-1,max-image-preview:large">
<meta name="title" content="{title}">
<meta name="description" content="{description}">
<link rel="canonical" href="{canonical}">
"#
    );
    let mut has_other_lang = false;
    for (key, target) in page
        .alternates
        .iter()
        .filter(|(k, _)| k.as_str() != "x-default")
        .chain(page.alternates.get_key_value("x-default"))
    {
        if normalized_safe_url(target).is_none() {
            continue;
        }
        if key != "x-default" && key != page.lang.hreflang() && key != page.lang.as_str() {
            has_other_lang = true;
        }
        writeln!(
            tags,
            r#"<link rel="alternate" hreflang="{}" href="{}">"#,
            esc(key),
            esc(&abs(origin, target))
        )
        .unwrap();
    }
    write!(
        tags,
        r#"<link rel="alternate" type="text/markdown" title="Markdown" href="{md}">
<link rel="alternate" type="application/atom+xml" title="AI Digest Atom Feed" href="{atom_feed}">
<link rel="alternate" type="application/rss+xml" title="AI Digest RSS Feed" href="{rss_feed}">
<link rel="alternate" type="application/feed+json" title="AI Digest JSON Feed" href="{json_feed}">
"#
    )
    .unwrap();
    if search {
        let endpoint = esc(&abs(origin, "/.well-known/search?q={query}"));
        write!(
            tags,
            r#"<link rel="search" type="text/markdown" title="Search for Agents" href="{endpoint}">
<meta name="agent:instructions" content="{}">
<meta name="agent:endpoint" content="{endpoint}">
<meta name="agent:method" content="GET">
<meta name="agent:documentation" content="{SEARCH_DOCS_URL}">
"#,
            esc(SEARCH_INSTRUCTIONS)
        )
        .unwrap();
    }
    write!(
        tags,
        r#"<meta property="og:type" content="{}">
<meta property="og:site_name" content="{PUBLISHER_NAME}">
<meta property="og:title" content="{title}">
<meta property="og:description" content="{description}">
<meta property="og:url" content="{canonical}">
<meta property="og:locale" content="{}">
"#,
        if page.page_type == PageType::Issue {
            "article"
        } else {
            "website"
        },
        page.lang.choose("en_US", "zh_CN")
    )
    .unwrap();
    if has_other_lang {
        writeln!(
            tags,
            r#"<meta property="og:locale:alternate" content="{}">"#,
            page.lang.other().choose("en_US", "zh_CN")
        )
        .unwrap();
    }
    write!(
        tags,
        r#"<meta property="og:image" content="{og_image}">
<meta property="og:image:type" content="image/png">
<meta property="og:image:width" content="1200">
<meta property="og:image:height" content="630">
<meta property="og:image:alt" content="{title}">
<meta name="twitter:card" content="summary_large_image">
<meta name="twitter:title" content="{title}">
<meta name="twitter:description" content="{description}">
<meta name="twitter:image" content="{og_image}">
<meta name="twitter:image:alt" content="{title}">
"#
    )
    .unwrap();
    if page.page_type == PageType::Issue && !page.date_iso.is_empty() {
        let d = esc(&page.date_iso);
        writeln!(
            tags,
            r#"<meta property="article:published_time" content="{d}">
<meta property="article:modified_time" content="{d}">"#
        )
        .unwrap();
    }
    if let Some(ld) = ld {
        writeln!(
            tags,
            r#"<script type="application/ld+json">{}</script>"#,
            escape_json_for_script(&ld.to_string())
        )
        .unwrap();
    }
    tags
}

pub fn inject_geo_head(
    html: &str,
    page: &GeoPage,
    origin: &str,
    title: &str,
    description: &str,
    search: bool,
    ld: Option<&Value>,
) -> String {
    static ROBOTS: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"(?i)<meta\s+name=['"]robots['"][^>]*>"#).unwrap());
    static TITLE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?is)<title>.*?</title\s*>").unwrap());
    static HEAD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)</head\s*>").unwrap());
    static FAVICON_LINK: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?i)(<link\b[^>]*?\s+href\s*=\s*)["']/favicon\.svg(?:\?v=[0-9a-f]+)?["']"#)
            .unwrap()
    });
    let html = strip_marked(html, "digest-meta");
    let html = strip_marked(&html, "digest-geo-head");
    let html = ROBOTS.replace_all(&html, "");
    let html = FAVICON_LINK.replace_all(&html, |caps: &regex::Captures<'_>| {
        format!("{}\"{}\"", &caps[1], assets::FAVICON_HREF.as_str())
    });
    let seo_title = seo_page_title(page, origin, title);
    let mut clean = TITLE
        .replacen(&html, 1, |_: &regex::Captures<'_>| {
            format!("<title>{}</title>", esc(&seo_title))
        })
        .into_owned();
    let tags = build_geo_head_tags(page, origin, &seo_title, description, search, ld);
    let block = format!(
        "<!-- digest-geo-head:start --><!-- digest-meta:start -->\n{tags}<!-- digest-meta:end --><!-- digest-geo-head:end -->"
    );
    let slot = html_head_slot(&clean);
    if let Some(i) = slot {
        clean.insert_str(i, &block);
    } else if let Some(i) = HEAD.find(&clean) {
        clean.insert_str(i.start(), &block);
    }
    clean
}

fn html_head_slot(html: &str) -> Option<usize> {
    static ICON: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"(?i)<link\b[^>]*\brel=["']icon["'][^>]*>"#).unwrap());
    ICON.find(html).map(|m| {
        let end = m.end();
        end + usize::from(html.as_bytes().get(end) == Some(&b'\n'))
    })
}

pub fn decorate_public_html(
    html: &str,
    page: &mut GeoPage,
    canonicals: &[&GeoPage],
    origin: &str,
    search: bool,
) -> Result<String> {
    page.parse_html(html)?;
    decorate_public_html_with_ir(html, page, canonicals, origin, search)
}

pub(crate) fn decorate_public_html_with_ir(
    html: &str,
    page: &GeoPage,
    canonicals: &[&GeoPage],
    origin: &str,
    search: bool,
) -> Result<String> {
    if page.page_type == PageType::Issue {
        let parsed = page
            .parsed
            .as_ref()
            .context("public issue HTML is missing parsed IR")?;
        ensure!(
            !parsed.items.is_empty(),
            "public issue HTML contains no stories"
        );
    }
    let (fallback_title, description, ld) = if let Some(issue) = &page.parsed {
        (
            issue.title.clone(),
            issue.description.clone(),
            build_issue_json_ld(issue, page, origin),
        )
    } else {
        (
            archive_title(page.lang).to_owned(),
            archive_desc_for(page.lang, canonicals),
            build_index_json_ld(page, origin, canonicals, search),
        )
    };
    Ok(inject_geo_head(
        html,
        page,
        origin,
        &fallback_title,
        &description,
        search,
        Some(&ld),
    ))
}
