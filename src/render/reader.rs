use std::{
    collections::{HashMap, HashSet},
    fmt::Write,
};

use super::{
    filter_empty, filter_panel, icon,
    prose::{
        classify_source, item_word_units, markdown, pick_highlights, prefix_fragment,
        protect_technical_hyphens, read_minutes, related_links, render_look_html,
        resolve_item_iso_date, same_short_date, source_link_display,
    },
    render_cat_chips, strip_leading_emoji, tags_by_count, tools, RenderOptions, BOTTOM_SLOT,
    TOP_SLOT,
};
use crate::{
    i18n::{self, t, Lang},
    model::{
        canon_url, full_width_len, html_escape as esc, normalized_safe_url, safe_external_url,
        strip_tracking_params, Digest, Item, LinkItem, SectionEntry,
    },
};

pub(super) struct Reader<'a> {
    pub digest: &'a Digest,
    pub lang: Lang,
    pub opts: &'a RenderOptions,
    pub prefix: &'a str,
    pub bilingual: bool,
}

impl Reader<'_> {
    pub(super) fn render(&self, out: &mut String) {
        let Self {
            digest,
            lang,
            opts,
            prefix,
            bilingual,
        } = *self;
        let total = digest.items().count();
        let home = prefix_fragment(
            normalized_safe_url(&opts.home_href).unwrap_or_else(|| "./".into()),
            prefix,
        );
        let kind = if digest.weekly { "weekly" } else { "daily" };
        let edition = t(
            lang,
            if digest.weekly {
                "edition_weekly"
            } else {
                "edition_daily"
            },
        );
        let date = digest
            .dates
            .last()
            .map(|d| d.format(lang.choose("%b %-d", "%-m.%-d")).to_string())
            .unwrap_or_else(|| digest.period.clone());
        let date = if digest.weekly {
            esc(&digest.period)
        } else {
            esc(&date)
        };
        out.push_str("<div class=\"mast-sentinel\" aria-hidden=\"true\"></div>\n");
        writeln!(
            out,
            r#"<header class="mast" role="banner"><div class="mast-row"><span class="np"><a class="np-link" href="{}" data-brand-home><span class="ai">AI</span> Digest</a></span><span class="edition" data-kind="{kind}">{edition}{}{date}</span><span class="mast-sep" aria-hidden="true"></span>{TOP_SLOT}"#,
            esc(&home),
            if date.is_empty() { "" } else { " · " }
        )
        .unwrap();
        tools(out, lang, prefix, opts.lang_alt.as_ref(), bilingual, true);
        out.push_str("</div></header>\n<div class=\"read-prog\" aria-hidden=\"true\"><div class=\"read-prog-fill\"></div></div>\n");
        filter_panel(
            out,
            lang,
            prefix,
            total,
            &tags_by_count(digest.items().flat_map(|it| &it.tags)),
            false,
        );
        out.push_str("<div class=\"reader-shell\">\n");
        self.toc(out);
        let period = match digest.dates.as_slice() {
            [a, .., b] if digest.weekly => i18n::date_range(lang, *a, *b),
            [.., d] if lang == Lang::En => {
                format!("{}, {}", i18n::weekday(lang, *d), i18n::date_long(lang, *d))
            }
            [.., d] => format!(
                "{} · {}",
                i18n::date_long(lang, *d),
                i18n::weekday(lang, *d)
            ),
            [] => digest.period.clone(),
        };
        let iso_date = digest
            .dates
            .last()
            .map(|d| d.format("%Y-%m-%d").to_string())
            .unwrap_or_default();
        let heading_text = if period.is_empty() {
            esc(&protect_technical_hyphens(&digest.full_title()))
        } else if iso_date.is_empty() {
            esc(&period)
        } else {
            format!(
                r#"<time datetime="{}">{}</time>"#,
                esc(&iso_date),
                esc(&period)
            )
        };
        let edition_sr = if digest.weekly {
            lang.choose(" AI Digest Weekly", " AI Digest 周报")
        } else {
            lang.choose(" AI Digest Daily", " AI Digest 日报")
        };
        let mins = read_minutes(digest);
        let read_html = t(lang, "read_time").replace("{m}", &format!("<b>{mins}</b>"));
        let count_html = t(
            lang,
            if total == 1 {
                "items_one"
            } else {
                "items_many"
            },
        )
        .replace("{n}", &format!("<b>{total}</b>"));
        writeln!(
            out,
            r#"<main id="{prefix}main" class="prose-col"><header class="folio issue-head"><h1 class="issue-title">{heading_text}<span class="vh">{edition_sr}</span></h1>"#
        )
        .unwrap();
        if !opts.folio_dek.is_empty() {
            writeln!(
                out,
                r#"<p class="folio-dek">{}</p>"#,
                markdown(&opts.folio_dek, true, prefix)
            )
            .unwrap();
        }
        writeln!(
            out,
            r#"<p class="issue-meta mast-meta"><span data-k="read" data-read-tpl="{}">{read_html}</span><span data-k="count" data-total="{total}">{count_html}</span></p>"#,
            esc(t(lang, "read_time"))
        )
        .unwrap();
        writeln!(
            out,
            r#"<nav class="folio-sections" aria-label="{}">"#,
            esc(t(lang, "issue_sections"))
        )
        .unwrap();
        for (i, sec) in digest.sections.iter().enumerate() {
            let count = sec.items().count();
            if count == 0 {
                continue;
            }
            writeln!(
                out,
                r##"<a href="#{prefix}{}"><span class="num">{:02}</span> {} <span class="num">{count}</span></a>"##,
                esc(&sec.id),
                i + 1,
                esc(&protect_technical_hyphens(strip_leading_emoji(&sec.title)))
            )
            .unwrap();
        }
        out.push_str("</nav></header>\n");
        write!(
            out,
            r#"<div class="mobile-filter-strip" role="group" aria-label="{}">"#,
            esc(t(lang, "filter_by_category"))
        )
        .unwrap();
        render_cat_chips(out, digest, lang);
        out.push_str("</div>\n");
        self.issue_summary(out);
        self.front(out);
        let mut lead = true;
        for (idx, section) in digest.sections.iter().enumerate() {
            let cat_id = esc(&section.id);
            writeln!(
                out,
                r#"<section class="sec" id="{prefix}{cat_id}" data-category="{cat_id}"><div class="sec-head"><span class="sec-no num">{:02}</span><h2>{}</h2><span class="sec-cnt num">{}</span>"#,
                idx + 1,
                esc(&protect_technical_hyphens(strip_leading_emoji(
                    &section.title
                ))),
                section.items().count()
            )
            .unwrap();
            if !section.note.is_empty() {
                writeln!(
                    out,
                    r#"<p class="sec-note">{}</p>"#,
                    markdown(&section.note, true, prefix)
                )
                .unwrap();
            }
            out.push_str("</div>\n");
            for entry in &section.entries {
                match entry {
                    SectionEntry::Subheading(title) => writeln!(
                        out,
                        r#"<h3 class="subhead">{}</h3>"#,
                        esc(&protect_technical_hyphens(title))
                    )
                    .unwrap(),
                    SectionEntry::Item(item) => {
                        self.story(out, &section.id, item, lead);
                        lead = false;
                    }
                }
            }
            out.push_str("</section>\n");
        }
        filter_empty(out, lang, false);
        writeln!(
            out,
            r#"<div class="end"></div><footer class="colophon">{}</footer>{BOTTOM_SLOT}
</main></div>
<nav class="dock" aria-label="{}"><button type="button" class="dock-toc" data-sheet-open aria-controls="{prefix}toc-sheet">{}<span>{}</span></button><div class="dock-nav" data-dock-nav></div><button type="button" class="dock-top" data-scroll-top hidden aria-label="{}">{}</button></nav>
<button type="button" class="ctrl-btn to-top" data-to-top aria-label="{}" aria-hidden="true" inert>{}</button>
<div class="scrim" data-sheet-scrim hidden></div><div class="sr-only" id="{prefix}liveAnnounce" aria-live="polite"></div>"#,
            t(lang, "end"),
            esc(t(lang, "nav_aria")),
            icon("contents"),
            t(lang, "toc"),
            esc(t(lang, "to_top")),
            icon("up"),
            esc(t(lang, "to_top")),
            icon("up")
        )
        .unwrap();
    }

    fn issue_summary(&self, out: &mut String) {
        let Self {
            digest,
            lang,
            prefix,
            ..
        } = *self;
        let lead_html = if !digest.summary.trim().is_empty() {
            markdown(digest.summary.trim(), true, prefix)
        } else {
            let top = pick_highlights(digest);
            if top.is_empty() {
                String::new()
            } else {
                let linked: Vec<String> = top
                    .iter()
                    .take(3)
                    .map(|(_, item)| {
                        format!(
                            r##"<a href="#{prefix}{}">{}</a>"##,
                            esc(&item.id),
                            esc(&protect_technical_hyphens(&item.title))
                        )
                    })
                    .collect();
                let total = digest.items().count();
                let sec_count = digest
                    .sections
                    .iter()
                    .filter(|s| s.items().count() > 0)
                    .count();
                match lang {
                    Lang::ZhCn => {
                        let joined = match linked.as_slice() {
                            [a] => format!("「{a}」"),
                            [a, b] => format!("「{a}」与「{b}」"),
                            [a, b, c, ..] => format!("「{a}」、「{b}」与「{c}」"),
                            [] => String::new(),
                        };
                        format!(
                            "本期重点关注{joined}等前沿进展，覆盖 {sec_count} 个版面共 {total} 条精选内容。"
                        )
                    }
                    Lang::En => {
                        let joined = match linked.as_slice() {
                            [a] => a.clone(),
                            [a, b] => format!("{a} and {b}"),
                            [a, b, c, ..] => format!("{a}, {b}, and {c}"),
                            [] => String::new(),
                        };
                        format!(
                            "This issue focuses on {joined}, spanning {total} curated items across {sec_count} sections."
                        )
                    }
                }
            }
        };
        if !lead_html.is_empty() {
            writeln!(
                out,
                r#"<section class="issue-summary" aria-labelledby="{prefix}sum-h"><h2 id="{prefix}sum-h">{}</h2><p class="summary-lead">{lead_html}</p></section>"#,
                t(lang, "highlights_title")
            )
            .unwrap();
        }
        writeln!(
            out,
            r#"<div class="filter-banner" data-filter-banner hidden role="status" aria-live="polite"><span class="fb-text" data-fb-text></span><button type="button" class="filter-clear fb-clear">{}</button></div>"#,
            t(lang, "filter_banner_clear")
        )
        .unwrap();
    }

    fn toc(&self, out: &mut String) {
        let Self {
            digest,
            lang,
            prefix,
            ..
        } = *self;
        write!(
            out,
            r#"<nav class="toc-side" id="{prefix}toc-sheet" aria-label="{}"><div class="toc-top"><div class="toc-handle" aria-hidden="true"></div><div class="toc-head"><h2 class="toc-label">{}</h2><button type="button" class="toc-expand-all" aria-expanded="true">{}</button><button type="button" class="toc-close" aria-label="{}">{}</button></div><div class="cat-chips" role="group" aria-label="{}">"#,
            esc(t(lang, "toc")),
            t(lang, "toc"),
            lang.choose("Collapse all", "全部收起"),
            esc(t(lang, "toc_close")),
            icon("close"),
            esc(t(lang, "filter_by_category"))
        )
        .unwrap();
        render_cat_chips(out, digest, lang);
        out.push_str("</div></div>\n");
        if !digest.must.is_empty() || !digest.themes.is_empty() {
            out.push_str("<div class=\"toc-front\">");
            if !digest.must.is_empty() {
                write!(
                    out,
                    r##"<a href="#{prefix}front-must">{}</a>"##,
                    t(lang, "must")
                )
                .unwrap();
            }
            if !digest.themes.is_empty() {
                write!(
                    out,
                    r##"<a href="#{prefix}front-themes">{}</a>"##,
                    t(lang, "themes")
                )
                .unwrap();
            }
            out.push_str("</div>\n");
        }
        for (idx, sec) in digest.sections.iter().enumerate() {
            let id = esc(&sec.id);
            let title = esc(&protect_technical_hyphens(strip_leading_emoji(&sec.title)));
            let count = sec.items().count();
            writeln!(
                out,
                r#"<div class="ts-group" data-sec="{prefix}{id}" data-category="{id}" data-open="true"><button type="button" class="ts-sec" aria-expanded="true" aria-controls="{prefix}ts-list-{id}"><span class="ts-no num">{:02}</span><span class="ts-title">{title}</span><span class="ts-cnt num" data-total="{count}">{count}</span></button><div class="ts-panel" id="{prefix}ts-list-{id}"><ol class="ts-items">"#,
                idx + 1
            )
            .unwrap();
            for item in sec.items() {
                let raw_title = esc(&item.title);
                let title = esc(&protect_technical_hyphens(&item.title));
                let short_cls = if full_width_len(&item.title) <= 30.0 {
                    " short"
                } else {
                    ""
                };
                let num = esc(&item.number);
                writeln!(
                    out,
                    r##"<li data-item-id="{prefix}{}" data-category="{id}"><a href="#{prefix}{}" title="{raw_title}"><span class="ts-num num">{num}.</span><span class="ts-title{short_cls}">{title}</span>{}</a></li>"##,
                    esc(&item.id),
                    esc(&item.id),
                    if item.is_new {
                        r#"<span class="dot-hot" aria-hidden="true"></span>"#
                    } else {
                        ""
                    }
                )
                .unwrap();
            }
            out.push_str("</ol></div></div>\n");
        }
        out.push_str("</nav>\n");
    }

    fn front(&self, out: &mut String) {
        let Self {
            digest,
            lang,
            prefix,
            ..
        } = *self;
        if !digest.must.is_empty() {
            writeln!(
                out,
                r#"<section class="front front-must" id="{prefix}front-must"><h2 class="kicker">{}</h2><ol class="must-list">"#,
                t(lang, "must")
            )
            .unwrap();
            for (i, must) in digest.must.iter().enumerate() {
                let when = if must.when.is_empty() {
                    String::new()
                } else {
                    match lang {
                        Lang::En => format!(" ({})", esc(&must.when)),
                        Lang::ZhCn => format!("（{}）", esc(&must.when)),
                    }
                };
                let title = esc(&protect_technical_hyphens(&must.title));
                write!(
                    out,
                    r#"<li><span class="must-n num">{:02}</span><div class="must-body">"#,
                    i + 1
                )
                .unwrap();
                if let Some(anchor) = must.anchor.strip_prefix('#').filter(|s| !s.is_empty()) {
                    write!(
                        out,
                        r##"<a class="must-title" href="#{prefix}{}">{title}{when}</a>"##,
                        esc(anchor)
                    )
                    .unwrap();
                } else {
                    write!(out, r#"<span class="must-title">{title}{when}</span>"#).unwrap();
                }
                if !must.dek.is_empty() {
                    write!(
                        out,
                        r#"<p class="must-dek">{}</p>"#,
                        markdown(&must.dek, true, prefix)
                    )
                    .unwrap();
                }
                out.push_str("</div></li>\n");
            }
            out.push_str("</ol></section>\n");
        }
        if !digest.themes.is_empty() {
            writeln!(
                out,
                r#"<section class="front front-lead" id="{prefix}front-themes"><h2 class="kicker">{}</h2><div class="themes">"#,
                t(lang, "themes")
            )
            .unwrap();
            for theme in &digest.themes {
                let body = related_links(&theme.body, digest);
                write!(out, r#"<div class="theme-item">"#).unwrap();
                if !theme.title.is_empty() {
                    write!(
                        out,
                        r#"<h4 class="theme-title">{}</h4>"#,
                        markdown(&theme.title, true, prefix)
                    )
                    .unwrap();
                }
                writeln!(out, "{}</div>", markdown(&body, false, prefix)).unwrap();
            }
            out.push_str("</div></section>\n");
        }
    }

    fn story(&self, out: &mut String, category: &str, item: &Item, lead: bool) {
        let Self { lang, prefix, .. } = *self;
        let id = esc(&item.id);
        let cat = esc(category);
        let words = item_word_units(item);
        let lead_class = if lead { " story--lead" } else { "" };
        writeln!(
            out,
            r#"<article class="story{lead_class}" id="{prefix}{id}" data-item-id="{prefix}{id}" data-category="{cat}" data-tags="{}" data-words="{words}">"#,
            esc(&item.tags.join("|"))
        )
        .unwrap();
        out.push_str("<div class=\"story-meta\">");
        if !item.source.is_empty() {
            write!(out, "<span class=\"source\">{}</span>", esc(&item.source)).unwrap();
        }
        for tag in &item.tags {
            let accent = if i18n::BADGE_ACCENT_TAGS.contains(&tag.as_str()) {
                " badge-accent"
            } else {
                ""
            };
            let tag = esc(tag);
            write!(
                out,
                r#"<button type="button" class="badge{accent}" data-tag="{tag}">{tag}</button>"#
            )
            .unwrap();
        }
        if item.is_new {
            write!(
                out,
                r#"<span class="badge badge-hot">{}</span>"#,
                t(lang, "new")
            )
            .unwrap();
        }
        let hide_when = item.when.is_empty()
            || (!self.digest.weekly
                && self
                    .digest
                    .dates
                    .last()
                    .is_some_and(|d| same_short_date(&item.when, *d)));
        let when_hidden = if hide_when { " hidden" } else { "" };
        let when_datetime = resolve_item_iso_date(&item.when, &self.digest.dates)
            .map(|iso| format!(r#" datetime="{iso}""#))
            .unwrap_or_default();
        write!(
            out,
            r#"<time class="when"{when_datetime}{when_hidden}>{}</time><button type="button" class="copy-link" data-copy-anchor="{prefix}{id}" aria-label="{}">{}</button></div>
<div class="story-head"><h3><span class="story-no">{}.</span> {}</h3></div>
"#,
            esc(&item.when),
            esc(t(lang, "copy_link")),
            icon("link"),
            esc(&item.number),
            markdown(&item.title, true, prefix)
        )
        .unwrap();
        if !item.dek.is_empty() {
            writeln!(
                out,
                r#"<p class="dek">{}</p>"#,
                markdown(&item.dek, true, prefix)
            )
            .unwrap();
        }
        if !item.look.is_empty() {
            writeln!(
                out,
                r#"<aside class="look"><span class="look-k">{}</span><div class="prose">{}</div></aside>"#,
                t(lang, "label_look"),
                render_look_html(&item.look, prefix)
            )
            .unwrap();
        }
        for (class, label, value) in [
            ("detail", t(lang, "label_detail"), &item.detail),
            ("extra", t(lang, "label_followup"), &item.followup),
            ("extra", lang.choose("More", "补充"), &item.extra),
        ] {
            if !value.is_empty() {
                writeln!(
                    out,
                    r#"<div class="{class}"><span class="{class}-k">{label}</span><div class="prose">{}</div></div>"#,
                    markdown(value, false, prefix)
                )
                .unwrap();
            }
        }
        if !item.links.is_empty() {
            render_story_links(out, &item.links, lang);
        }
        out.push_str("</article>\n");
    }
}

fn render_story_links(out: &mut String, links: &[LinkItem], lang: Lang) {
    struct RenderedSource<'a> {
        rank: u8,
        idx: usize,
        kind: &'static str,
        key: &'static str,
        host_display: String,
        safe_url: Option<String>,
        orig_label: &'a str,
    }
    let mut seen = HashSet::<String>::new();
    let mut classified = Vec::new();
    for (idx, link) in links.iter().enumerate() {
        if let Some(safe) = safe_external_url(&link.url) {
            let clean = strip_tracking_params(&safe);
            if !seen.insert(canon_url(&clean)) {
                continue;
            }
            let (kind, rank, key, host_display) = classify_source(&clean, &link.label);
            classified.push(RenderedSource {
                rank,
                idx,
                kind,
                key,
                host_display,
                safe_url: Some(clean),
                orig_label: link.label.as_str(),
            });
        } else {
            classified.push(RenderedSource {
                rank: 99,
                idx,
                kind: "media",
                key: "src_media",
                host_display: String::new(),
                safe_url: None,
                orig_label: link.label.as_str(),
            });
        }
    }
    classified.sort_by_key(|s| (s.rank, s.idx));
    let mut host_counts = HashMap::<(&str, &str), usize>::new();
    for s in &classified {
        if s.safe_url.is_some() {
            *host_counts
                .entry((s.kind, s.host_display.as_str()))
                .or_insert(0) += 1;
        }
    }
    let total_links = classified.len();
    out.push_str("<footer class=\"story-links sources\">");
    for (pos, src) in classified.iter().enumerate() {
        let extra = if pos >= 5 {
            " hidden data-src-extra"
        } else {
            ""
        };
        let primary = if pos == 0 { " src-primary" } else { "" };
        if let Some(url) = &src.safe_url {
            let dup_host = host_counts
                .get(&(src.kind, src.host_display.as_str()))
                .copied()
                .unwrap_or(0)
                > 1;
            let display = source_link_display(&src.host_display, src.orig_label, url, dup_host);
            let url_esc = esc(url);
            let title_attr = if src.orig_label.trim().is_empty() {
                url_esc.clone()
            } else {
                esc(&format!("{} — {url}", src.orig_label.trim()))
            };
            let kind_label = t(lang, src.key);
            write!(
                out,
                r#"<a class="src{primary}" data-kind="{}" href="{url_esc}" title="{title_attr}" target="_blank" rel="noopener noreferrer nofollow ugc"{extra}><span class="src-k">{kind_label}</span> {}</a>"#,
                src.kind,
                esc(&protect_technical_hyphens(&display))
            )
            .unwrap();
        } else {
            write!(out, "<span>{}</span>", esc(src.orig_label)).unwrap();
        }
    }
    if total_links > 5 {
        let more = t(lang, "src_more").replace("{n}", &(total_links - 5).to_string());
        write!(
            out,
            r#"<button type="button" class="src-more" data-src-more>{}</button>"#,
            esc(&more)
        )
        .unwrap();
    }
    out.push_str("</footer>\n");
}
