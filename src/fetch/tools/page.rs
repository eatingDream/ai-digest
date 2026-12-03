use std::{collections::HashSet, sync::LazyLock, time::Duration};

use anyhow::Result;
use clap::Args;
use futures_util::{stream, StreamExt};
use regex::Regex;
use url::Url;

use crate::fetch::sources::{fmt_label, short, Document};
use crate::i18n::{ft, Lang};
use crate::model::clean_text;
use crate::net::{read_text_limited, validate_target, SafeHttpClient, MAX_BODY_BYTES};

#[derive(Args, Debug)]
pub struct PageArgs {
    #[arg(required = true, value_name = "URL[@@KEYWORDS]")]
    pub urls: Vec<String>,
    #[arg(long, default_value_t = 3000)]
    pub chars: usize,
    #[arg(long, value_name = "KW1,KW2")]
    pub find: Option<String>,
    #[arg(long, default_value_t = 160)]
    pub ctx: usize,
    #[arg(long)]
    pub meta: bool,
    #[arg(
        long,
        help = "Exit non-zero if any URL fails and report final resolved URL, status, and host"
    )]
    pub strict: bool,
    #[arg(long, global = true)]
    pub lang: Option<String>,
}

fn page_find(text: &str, keywords: &str, context: usize, lang: Lang) -> String {
    let mut out = Vec::new();
    let positions: Vec<_> = text
        .char_indices()
        .map(|(i, _)| i)
        .chain(std::iter::once(text.len()))
        .collect();
    for kw in keywords.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        let re = Regex::new(&format!("(?i){}", regex::escape(kw))).expect("escaped keyword");
        let hits: Vec<_> = re.find_iter(text).take(3).collect();
        out.push(format!(
            "\n{}",
            fmt_label(
                lang,
                "pg_hits",
                &[
                    ("kw", kw),
                    ("n", &hits.len().to_string()),
                    ("plus", if hits.len() == 3 { "+" } else { "" })
                ]
            )
        ));
        for hit in hits {
            let start = positions
                .binary_search(&hit.start())
                .unwrap()
                .saturating_sub(context);
            let end = positions
                .binary_search(&hit.end())
                .unwrap()
                .saturating_add(context)
                .min(positions.len() - 1);
            out.push(format!(
                "…{}…",
                text[positions[start]..positions[end]].replace('\n', " ")
            ));
        }
    }
    out.join("\n")
}

pub fn page_text(
    html: &str,
    chars: usize,
    find: Option<&str>,
    context: usize,
    meta: bool,
    lang: Lang,
) -> String {
    if html.trim().is_empty() {
        return fmt_label(lang, "pg_short", &[("n", "0")]);
    }
    let doc = Document::parse(html);
    let mut out = page_meta(&doc, lang);
    if meta {
        return out;
    }
    const SKIP: &[&str] = &[
        "script", "style", "noscript", "nav", "footer", "header", "aside", "form", "svg", "iframe",
        "button",
    ];
    let mut excluded = vec![false; doc.nodes.len()];
    for (i, element) in doc.nodes.iter().enumerate().skip(1) {
        excluded[i] = excluded[element.parent] || SKIP.contains(&element.tag.as_str());
    }
    let root = doc
        .nodes
        .iter()
        .enumerate()
        .filter(|(i, e)| {
            !excluded[*i]
                && (matches!(e.tag.as_str(), "article" | "main") || e.attr("role") == "main")
        })
        .max_by_key(|(i, _)| doc.text_len(*i))
        .map_or(0, |(i, _)| i);
    let mut seen = HashSet::new();
    let body = doc
        .descendants(root)
        .filter(|(i, _)| !excluded[*i])
        .filter_map(|(i, e)| {
            let line = clean_text(doc.text(i));
            if line.chars().count() < 2 {
                return None;
            }
            match e.tag.as_str() {
                "h1" | "h2" | "h3" => Some(format!("\n## {line}")),
                "p" | "li" | "pre" | "blockquote" | "td" | "figcaption" => Some(line),
                _ => None,
            }
        })
        .filter(|line| seen.insert(line.clone()))
        .collect::<Vec<_>>()
        .join("\n");
    let length = body.chars().count();
    out.push('\n');
    if length < 200 {
        out.push_str(&fmt_label(lang, "pg_short", &[("n", &length.to_string())]));
    } else if let Some(find) = find {
        out.push_str(&page_find(&body, find, context, lang));
    } else {
        out.push_str(short(&body, chars));
        if length > chars {
            out.push_str(&format!(
                "\n{}",
                fmt_label(lang, "pg_trunc", &[("n", &length.to_string())])
            ));
        }
    }
    out
}

fn page_title(doc: &Document) -> &str {
    doc.meta(&["og:title"])
        .or_else(|| {
            doc.nodes
                .iter()
                .enumerate()
                .find(|(_, e)| e.tag == "title")
                .map(|(id, _)| doc.text(id).trim())
        })
        .unwrap_or_default()
}

fn page_meta(doc: &Document, lang: Lang) -> String {
    let mut out = format!("# {}", page_title(doc));
    for (key, names) in [
        (
            "pg_date",
            &[
                "article:published_time",
                "date",
                "datePublished",
                "og:updated_time",
            ][..],
        ),
        (
            "pg_desc",
            &["og:description", "description", "twitter:description"][..],
        ),
    ] {
        if let Some(value) = doc.meta(names) {
            out.push_str(&format!("\n{}{}", ft(lang, key), short(value, 300)));
        }
    }
    out
}

static ARXIV_PATH: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^/(?:abs|pdf)/(\d{4}\.\d{4,5})(?:v\d+)?(?:\.pdf)?/?$").unwrap());

struct FetchedPage {
    final_url: String,
    status: u16,
    host: String,
    body: String,
}

async fn page_url(
    http: &SafeHttpClient,
    input: &str,
    args: &PageArgs,
    find: Option<&str>,
    lang: Lang,
) -> Result<FetchedPage> {
    let url = Url::parse(input)?;
    validate_target(&url)?;
    let fetch = |url: Url| async move {
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert(
            reqwest::header::ACCEPT_LANGUAGE,
            reqwest::header::HeaderValue::from_static("en,zh;q=0.8"),
        );
        let resp = http
            .get_with_headers(&url, None, &headers)
            .await?
            .error_for_status()?;
        let final_url = resp.url().to_string();
        let status = resp.status().as_u16();
        let host = resp.url().host_str().unwrap_or("").to_owned();
        let text = read_text_limited(resp, MAX_BODY_BYTES).await?;
        Ok::<_, anyhow::Error>(FetchedPage {
            final_url,
            status,
            host,
            body: text,
        })
    };
    if matches!(url.host_str(), Some("arxiv.org" | "www.arxiv.org")) {
        if let Some(aid) = ARXIV_PATH.captures(url.path()) {
            let mut fetched =
                fetch(Url::parse(&format!("https://arxiv.org/abs/{}", &aid[1]))?).await?;
            if fetched.body.trim().is_empty() {
                fetched.body = fmt_label(lang, "pg_short", &[("n", "0")]);
                return Ok(fetched);
            }
            let doc = Document::parse_strict(&fetched.body)?;
            let date = doc
                .class_text("dateline")
                .map(clean_text)
                .unwrap_or_default();
            let abs = doc
                .class_text("abstract")
                .map(|t| clean_text(t.trim().trim_start_matches("Abstract:")))
                .unwrap_or_default();
            let authors = doc
                .nodes
                .iter()
                .enumerate()
                .find(|(_, e)| e.has_class("authors"))
                .map(|(i, _)| {
                    doc.descendants(i)
                        .filter(|(_, e)| e.tag == "a")
                        .take(8)
                        .map(|(a_id, _)| clean_text(doc.text(a_id)))
                        .collect::<Vec<_>>()
                        .join(", ")
                })
                .unwrap_or_default();
            fetched.body = format!(
                "# {}\n{date} | {authors}\n{}",
                page_title(&doc),
                short(&abs, args.chars)
            );
            return Ok(fetched);
        }
    }
    if url.host_str() == Some("github.com") && url.query().is_none() && url.fragment().is_none() {
        let parts: Vec<_> = url.path().trim_matches('/').split('/').collect();
        if let [owner, repo] = parts.as_slice() {
            if [owner, repo].iter().all(|part| {
                !part.is_empty()
                    && part
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c))
            }) {
                for branch in ["HEAD", "main", "master"] {
                    let raw = Url::parse(&format!(
                        "https://raw.githubusercontent.com/{owner}/{repo}/{branch}/README.md"
                    ))?;
                    if let Ok(mut fetched) = fetch(raw).await {
                        let head = format!("# {owner}/{repo} README");
                        let text = fetched.body;
                        fetched.body = if args.meta {
                            head
                        } else if let Some(find) = find {
                            format!("{head}\n{}", page_find(&text, find, args.ctx, lang))
                        } else {
                            format!("{head}\n{}", short(&text, args.chars))
                        };
                        return Ok(fetched);
                    }
                }
            }
        }
    }
    let mut fetched = fetch(url).await?;
    let _ = Document::parse_strict(&fetched.body)?;
    fetched.body = page_text(&fetched.body, args.chars, find, args.ctx, args.meta, lang);
    Ok(fetched)
}

pub async fn pages(args: &PageArgs, lang: Lang) -> (bool, String) {
    let http = SafeHttpClient::new(
        Duration::from_secs(25),
        1,
        "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 Chrome/124 Safari/537.36",
    );
    pages_with_client(args, lang, &http).await
}

pub async fn pages_with_client(
    args: &PageArgs,
    lang: Lang,
    http: &SafeHttpClient,
) -> (bool, String) {
    let multi = args.urls.len() > 1 || args.urls.first().is_some_and(|s| s.contains("@@"));
    let results = stream::iter(&args.urls)
        .map(|spec| async move {
            let (url, kw) = spec.split_once("@@").unwrap_or((spec, ""));
            let find = if kw.is_empty() {
                args.find.as_deref()
            } else {
                Some(kw)
            };
            let (ok, body) = match page_url(http, url, args, find, lang).await {
                Ok(fetched) => {
                    let body = if args.strict {
                        format!(
                            "Final-URL: {} | Status: {} | Host: {}\n{}",
                            fetched.final_url, fetched.status, fetched.host, fetched.body
                        )
                    } else {
                        fetched.body
                    };
                    (true, body)
                }
                Err(e) => (
                    false,
                    format!(
                        "ERROR {} → {}",
                        short(&e.to_string(), 150),
                        ft(lang, "pg_fallback")
                    ),
                ),
            };
            (
                ok,
                if multi {
                    format!("### {url}\n{}\n", body.trim())
                } else {
                    body
                },
            )
        })
        .buffered(8)
        .collect::<Vec<_>>()
        .await;
    (
        if args.strict {
            results.iter().all(|(ok, _)| *ok)
        } else {
            multi || results.iter().all(|(ok, _)| *ok)
        },
        results
            .into_iter()
            .map(|(_, s)| s)
            .collect::<Vec<_>>()
            .join("\n"),
    )
}
