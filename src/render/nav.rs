use std::sync::LazyLock;

use regex::Regex;
use serde::{Deserialize, Serialize};

use super::{lang_control, prose::prefix_fragment, BOTTOM_SLOT, TOP_SLOT};
use crate::{
    i18n::{t, Lang},
    model::{html_escape as esc, normalized_safe_url, strip_marked, LangAlt, LinkItem},
};

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NavOptions {
    pub lang: Lang,
    pub home: Option<LinkItem>,
    pub previous: Option<LinkItem>,
    pub next: Option<LinkItem>,
    pub weekly: Option<LinkItem>,
    pub lang_alt: Option<LangAlt>,
    pub noindex: bool,
}

static BRAND: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)(<a\s+class="np-link"\s+href=")[^"]*("\s+data-brand-home>)"#).unwrap()
});
static PANE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?i)<div\s+class="lang-pane\s+lang-(zh|en)""#).unwrap());
static HEADER_END: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)</header\s*>").unwrap());
static BODY_END: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)</body\s*>").unwrap());
static HEAD_END: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)</head\s*>").unwrap());
static LEGACY_END: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?is)<div class="end">[^<]*</div>"#).unwrap());
static ROBOTS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?i)<meta\s+name=['"]robots['"][^>]*>"#).unwrap());

const STRIP_MARKERS: &[&str] = &[
    "digest-nav:top",
    "digest-nav:bottom",
    "digest-meta",
    "digest-lock",
    "digest-lock-btn",
    "digest-lock-js",
    "digest-nav-css",
    "digest-perf",
    "digest-lang-btn",
    "digest-nav-top",
    "digest-nav-bottom",
];

pub fn strip_injections(html: &str) -> String {
    let clean = STRIP_MARKERS
        .iter()
        .fold(html.to_owned(), |doc, marker| strip_marked(&doc, marker));
    BRAND.replace_all(&clean, "${1}./${2}").into_owned()
}

pub fn inject_nav(html: &str, options: &NavOptions) -> String {
    let mut clean = strip_injections(html);
    if options.noindex {
        clean = ROBOTS.replace_all(&clean, "").into_owned();
        if let Some(head) = HEAD_END.find(&clean) {
            clean.insert_str(
                head.start(),
                r#"<!-- digest-meta:start --><meta name="robots" content="noindex,nofollow"><!-- digest-meta:end -->"#,
            );
        }
    }
    let panes: Vec<_> = PANE
        .captures_iter(&clean)
        .map(|m| {
            (
                m.get(0).unwrap().start(),
                if m[1].eq_ignore_ascii_case("en") {
                    Lang::En
                } else {
                    Lang::ZhCn
                },
            )
        })
        .collect();
    if panes.len() == 2 {
        let split = panes[1].0;
        return nav_fragment(&clean[..split], options, panes[0].1, true)
            + &nav_fragment(&clean[split..], options, panes[1].1, true);
    }
    nav_fragment(&clean, options, options.lang, false)
}

fn bottom_nav_detail(link: &LinkItem) -> &str {
    let raw = link.label.as_str();
    let is_short_md = raw.len() == 5
        && raw.as_bytes()[2] == b'.'
        && raw
            .bytes()
            .enumerate()
            .all(|(i, b)| i == 2 || b.is_ascii_digit());
    if is_short_md {
        if let Some(seg) = link.url.trim_end_matches('/').rsplit('/').next() {
            if seg.len() == 10
                && seg.as_bytes()[4] == b'-'
                && seg.as_bytes()[7] == b'-'
                && seg
                    .bytes()
                    .enumerate()
                    .all(|(i, b)| matches!(i, 4 | 7) || b.is_ascii_digit())
            {
                return seg;
            }
        }
    }
    raw
}

fn directional_body(role: &str, symbol: &str, txt: &str, top: bool) -> String {
    if top {
        if role == "prev" {
            format!(r#"<span aria-hidden="true">{symbol}</span><span data-short-date>{txt}</span>"#)
        } else {
            format!(r#"<span data-short-date>{txt}</span><span aria-hidden="true">{symbol}</span>"#)
        }
    } else if role == "prev" {
        format!(r#"<span aria-hidden="true">←</span><span>{txt}</span>"#)
    } else {
        format!(r#"<span>{txt}</span><span aria-hidden="true">→</span>"#)
    }
}

fn format_nav_link(
    link: Option<&LinkItem>,
    lang: Lang,
    prefix: &str,
    key: &str,
    role: &str,
    symbol: &str,
    top: bool,
) -> String {
    let label = esc(t(lang, key));
    let class = format!("nav-{role}");
    let short_lbl = match role {
        "prev" => lang.choose("Prev", "上一期"),
        "next" => lang.choose("Next", "下一期"),
        "index" => lang.choose("Archive", "归档"),
        _ => "",
    };
    if let Some((link, url)) =
        link.and_then(|link| normalized_safe_url(&link.url).map(|url| (link, url)))
    {
        let url = esc(&prefix_fragment(url, prefix));
        if top {
            let detail = esc(&link.label);
            let semantics = if matches!(role, "prev" | "next") {
                format!(r#" rel="{role}" data-nav="{role}""#)
            } else {
                String::new()
            };
            let body = match role {
                "week" => label.clone(),
                "index" => format!(
                    r#"<span aria-hidden="true">{symbol}</span><span class="nav-lbl">{short_lbl}</span>"#
                ),
                "prev" | "next" => {
                    let txt = if detail.is_empty() {
                        short_lbl
                    } else {
                        &detail
                    };
                    directional_body(role, symbol, txt, true)
                }
                _ => format!(r#"<span aria-hidden="true">{symbol}</span>"#),
            };
            format!(r#"<a class="{class}" href="{url}"{semantics} aria-label="{label}">{body}</a>"#)
        } else {
            let full_detail = esc(bottom_nav_detail(link));
            let body = match role {
                "prev" => {
                    let txt = if full_detail.is_empty() {
                        short_lbl.to_owned()
                    } else {
                        format!("{short_lbl} · {full_detail}")
                    };
                    directional_body("prev", symbol, &txt, false)
                }
                "next" => {
                    let txt = if full_detail.is_empty() {
                        short_lbl.to_owned()
                    } else {
                        format!("{full_detail} · {short_lbl}")
                    };
                    directional_body("next", symbol, &txt, false)
                }
                "week" => {
                    if full_detail.is_empty() {
                        format!("<span>{label}</span>")
                    } else {
                        format!("<span>{label} · {full_detail}</span>")
                    }
                }
                _ => format!("<span>{symbol} {label}</span>"),
            };
            format!(r#"<a class="{class}" href="{url}">{body}</a>"#)
        }
    } else if matches!(role, "prev" | "next") {
        let body = directional_body(role, symbol, short_lbl, top);
        format!(r#"<span class="{class}" aria-disabled="true" aria-label="{label}">{body}</span>"#)
    } else {
        format!(
            r#"<span class="{class}" aria-disabled="true" aria-label="{label}">{symbol}</span>"#
        )
    }
}

fn nav_fragment(html: &str, opts: &NavOptions, lang: Lang, bilingual: bool) -> String {
    let prefix = if bilingual && lang == Lang::En {
        "en-"
    } else {
        ""
    };
    let links = |top| {
        let prev = format_nav_link(
            opts.previous.as_ref(),
            lang,
            prefix,
            "nav_prev",
            "prev",
            "‹",
            top,
        );
        let next = format_nav_link(
            opts.next.as_ref(),
            lang,
            prefix,
            "nav_next",
            "next",
            "›",
            top,
        );
        let week = opts.weekly.as_ref().map_or_else(String::new, |link| {
            format_nav_link(Some(link), lang, prefix, "nav_week", "week", "", top)
        });
        if top {
            let home = format_nav_link(
                opts.home.as_ref(),
                lang,
                prefix,
                "nav_index",
                "index",
                "⊞",
                top,
            );
            format!("{prev}{home}{next}{week}")
        } else {
            format!("{prev}{week}{next}")
        }
    };
    let label = esc(t(lang, "nav_aria"));
    let top = format!(
        r#"<!-- digest-nav:top:start --><nav class="issue-nav top num" aria-label="{label}">{}</nav><!-- digest-nav:top:end -->"#,
        links(true)
    );
    let bottom = format!(
        r#"<!-- digest-nav:bottom:start --><nav class="issue-nav bottom num" aria-label="{label}">{}</nav><!-- digest-nav:bottom:end -->"#,
        links(false)
    );
    let mut out = if let Some(href) = opts
        .home
        .as_ref()
        .and_then(|link| normalized_safe_url(&link.url))
    {
        let href = esc(&prefix_fragment(href, prefix));
        BRAND
            .replace_all(html, |m: &regex::Captures<'_>| {
                format!("{}{href}{}", &m[1], &m[2])
            })
            .into_owned()
    } else {
        html.to_owned()
    };
    if let Some(pos) = out
        .find(TOP_SLOT)
        .map(|pos| pos + TOP_SLOT.len())
        .or_else(|| HEADER_END.find(&out).map(|m| m.start()))
    {
        out.insert_str(pos, &top);
    }
    if let Some(pos) = out
        .find(BOTTOM_SLOT)
        .map(|pos| pos + BOTTOM_SLOT.len())
        .or_else(|| LEGACY_END.find(&out).map(|m| m.end()))
        .or_else(|| BODY_END.find(&out).map(|m| m.start()))
    {
        out.insert_str(pos, &bottom);
    }
    if let Some(alt) = opts.lang_alt.as_ref().filter(|_| !bilingual) {
        let control = lang_control(lang, Some(alt), false);
        if !control.is_empty() && !out.contains(" data-lang-link") {
            if let Some(i) = out.find(r#"<button type="button" class="ctrl-btn theme-btn"#) {
                out.insert_str(
                    i,
                    &format!("<!-- digest-lang-btn:start -->{control}<!-- digest-lang-btn:end -->"),
                );
            }
        }
    }
    out
}
