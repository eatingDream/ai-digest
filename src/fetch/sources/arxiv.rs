use std::{
    collections::{BTreeMap, BTreeSet},
    sync::LazyLock,
    time::Duration,
};

use anyhow::{bail, Context, Result};
use chrono::{DateTime, Datelike, Days, Duration as Delta, FixedOffset, NaiveDate, TimeZone};
use futures_util::{stream, StreamExt};
use regex::Regex;
use serde_json::json;
use url::Url;

use super::{
    array, candidate, clean_text,
    dom::{parse_xml, Document},
    endpoint, extra, first_value, fmt_label, require_ok, SourceContext, ARXIV_ID, RSS_ACCEPT,
};
use crate::{
    i18n::ft,
    model::{Cand, SourceSpec},
    net::{read_bytes_limited, MAX_BODY_BYTES},
};

static ARXIV_DAY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(?:mon|tue|wed|thu|fri|sat|sun)\w*,\s*(\d{1,2} [a-z]+ \d{4})").unwrap()
});
static ARXIV_ABS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"/abs/(\d{4}\.\d{4,5})(?:v\d+)?\b").unwrap());

fn listing_day(text: &str) -> Option<NaiveDate> {
    let text = ARXIV_DAY.captures(text)?.get(1)?.as_str();
    NaiveDate::parse_from_str(text, "%d %B %Y")
        .or_else(|_| NaiveDate::parse_from_str(text, "%d %b %Y"))
        .ok()
}

fn announce(day: NaiveDate) -> Option<DateTime<FixedOffset>> {
    let prev = day.pred_opt()?;
    let dt = prev.and_hms_opt(20, 0, 0)?;
    chrono_tz::America::New_York
        .from_local_datetime(&dt)
        .earliest()
        .map(|d| d.fixed_offset())
}

fn listing_dates(doc: &Document) -> BTreeSet<NaiveDate> {
    doc.nodes
        .iter()
        .enumerate()
        .filter(|(_, e)| e.tag == "h3")
        .filter_map(|(id, _)| listing_day(doc.text(id)))
        .collect()
}

#[derive(Default)]
struct Paper {
    title: String,
    authors: Vec<String>,
    subjects: String,
    abstract_text: String,
    categories: Vec<String>,
    listing: Option<NaiveDate>,
}

fn listing_papers(doc: &Document, new_day: Option<NaiveDate>) -> Vec<(String, Paper)> {
    let mut rows = Vec::new();
    let preferred = doc
        .nodes
        .iter()
        .any(|e| e.tag == "dl" && e.attr("id") == "articles");
    for (dl, _) in doc
        .nodes
        .iter()
        .enumerate()
        .filter(|(_, e)| e.tag == "dl" && (!preferred || e.attr("id") == "articles"))
    {
        let mut day = if new_day.is_some() {
            new_day
        } else {
            doc.nodes[..dl]
                .iter()
                .enumerate()
                .rev()
                .filter(|(_, e)| e.tag == "h3")
                .find_map(|(h_id, _)| listing_day(doc.text(h_id)))
        };
        let mut allowed = new_day.is_none();
        let mut aid = None;
        for (id, node) in doc.children(dl) {
            match node.tag.as_str() {
                "h3" => {
                    let text = doc.text(id).to_ascii_lowercase();
                    allowed = new_day.is_none()
                        || (text.contains("new") || text.contains("cross"))
                            && !text.contains("replacement");
                    day = listing_day(&text).or(day);
                }
                "dt" => {
                    aid = doc
                        .descendants(id)
                        .filter(|(_, e)| e.tag == "a")
                        .find_map(|(_, e)| {
                            ARXIV_ABS.captures(e.attr("href")).map(|m| m[1].to_owned())
                        });
                }
                "dd" if allowed => {
                    let Some(aid) = aid.take() else { continue };
                    let field = |class: &str| doc.descendants(id).find(|(_, e)| e.has_class(class));
                    let clean_field = |class: &str, prefix: &str| {
                        field(class)
                            .map(|(f_id, _)| {
                                let text = doc.text(f_id).trim();
                                clean_text(text.strip_prefix(prefix).unwrap_or(text), 0)
                            })
                            .unwrap_or_default()
                    };
                    let authors = field("list-authors")
                        .map(|(position, _)| {
                            doc.descendants(position)
                                .filter(|(_, e)| e.tag == "a")
                                .take(12)
                                .map(|(a_id, _)| clean_text(doc.text(a_id), 0))
                                .collect()
                        })
                        .unwrap_or_default();
                    let abstract_text = doc
                        .descendants(id)
                        .find(|(_, e)| e.tag == "p" && e.has_class("mathjax"))
                        .map(|(f_id, _)| clean_plain_text(doc.text(f_id), 0))
                        .unwrap_or_default();
                    rows.push((
                        aid,
                        Paper {
                            title: clean_field("list-title", "Title:"),
                            subjects: clean_field("list-subjects", "Subjects:"),
                            abstract_text,
                            authors,
                            listing: day,
                            ..Paper::default()
                        },
                    ));
                }
                _ => {}
            }
        }
    }
    rows
}

fn clean_plain_text(s: &str, limit: usize) -> String {
    let text = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if limit > 0 && text.chars().count() > limit {
        let clipped: String = text.chars().take(limit - 1).collect();
        format!("{}…", clipped.trim_end())
    } else {
        text
    }
}

async fn arxiv_listing(ctx: &SourceContext, cat: &str, name: &str) -> Result<Document> {
    let url = Url::parse(&format!(
        "https://arxiv.org/list/{cat}/{name}?skip=0&show=2000"
    ))?;
    tokio::time::timeout(Duration::from_secs(60), ctx.html(&url, None)).await?
}

async fn listing_pages<'a>(
    ctx: &SourceContext,
    cats: &'a [String],
    name: &str,
) -> Vec<(&'a str, Result<Document>)> {
    stream::iter(cats)
        .map(|cat| async move { (cat.as_str(), arxiv_listing(ctx, cat, name).await) })
        .buffered(4)
        .collect()
        .await
}

pub(super) async fn arxiv(ctx: &SourceContext, src: &SourceSpec) -> Result<Vec<Cand>> {
    let first = src.categories.first().context("missing arXiv categories")?;
    let mut past = listing_pages(ctx, &src.categories, "pastweek").await;
    let mut days = past
        .first()
        .and_then(|(_, result)| result.as_ref().ok())
        .map(listing_dates)
        .unwrap_or_default();
    let scan_start = ctx
        .window
        .start
        .date_naive()
        .checked_sub_days(Days::new(1))
        .unwrap_or(NaiveDate::MIN);
    let scan_end = ctx
        .window
        .end
        .date_naive()
        .checked_add_days(Days::new(2))
        .unwrap_or(NaiveDate::MAX);
    let expected: Vec<_> = scan_start
        .iter_days()
        .take_while(|d| *d <= scan_end)
        .filter(|d| {
            d.weekday().num_days_from_monday() < 5
                && announce(*d).is_some_and(|dt| ctx.window.contains(dt))
        })
        .collect();
    let mut new = Vec::new();
    if let Some(&latest) = expected.last() {
        let latest_ann = announce(latest);
        if !days.contains(&latest) {
            let now = ctx.now.fixed_offset();
            let retries = latest_ann.is_some_and(|ann| now >= ann)
                && ctx
                    .window
                    .end
                    .checked_add_signed(Delta::days(1))
                    .is_some_and(|limit| now < limit);
            let wait = if retries {
                ctx.wait_arxiv.max(Duration::from_secs(20))
            } else {
                Duration::ZERO
            };
            let elapsed = std::time::Instant::now();
            loop {
                match arxiv_listing(ctx, first, "new").await {
                    Ok(doc) if listing_dates(&doc).contains(&latest) => {
                        new.push((first.as_str(), Ok(doc)));
                        new.extend(listing_pages(ctx, &src.categories[1..], "new").await);
                        days.insert(latest);
                        ctx.note(fmt_label(
                            ctx.lang,
                            "arxiv_from_new",
                            &[("label", &latest.format("%a %d %b").to_string())],
                        ));
                        break;
                    }
                    Err(e) => ctx.note(format!("arxiv /new check: {e}")),
                    _ => {}
                }
                if elapsed.elapsed() >= wait {
                    break;
                }
                tokio::time::sleep(
                    wait.saturating_sub(elapsed.elapsed())
                        .min(Duration::from_secs(20)),
                )
                .await;
                if let Ok(doc) = arxiv_listing(ctx, first, "pastweek").await {
                    days = listing_dates(&doc);
                    past[0] = (first, Ok(doc));
                    if days.contains(&latest) {
                        past.truncate(1);
                        past.extend(listing_pages(ctx, &src.categories[1..], "pastweek").await);
                        break;
                    }
                }
            }
        }
        let label = latest.format("%a %d %b").to_string();
        if !days.contains(&latest) {
            if let Some(ann) = latest_ann {
                let age = (ctx.now.fixed_offset() - ann).num_days();
                ctx.note(if age > 5 {
                    fmt_label(
                        ctx.lang,
                        "arxiv_rolled",
                        &[("label", &label), ("days", &age.to_string())],
                    )
                } else {
                    fmt_label(
                        ctx.lang,
                        "arxiv_missing",
                        &[("label", &label), ("when", &ctx.window.iso(ann))],
                    )
                });
            }
        }
        let missing: Vec<_> = expected[..expected.len() - 1]
            .iter()
            .filter(|d| {
                !days.contains(d)
                    && announce(**d)
                        .is_some_and(|ann| ctx.now.fixed_offset() - ann <= Delta::days(5))
            })
            .map(|d| d.format("%a %d %b").to_string())
            .collect();
        if !missing.is_empty() {
            ctx.note(format!(
                "{}{}",
                ft(ctx.lang, "arxiv_missing_prev"),
                missing.join(", ")
            ));
        }
    }
    let mut ingested: BTreeSet<NaiveDate> = {
        let state = ctx.state.lock().unwrap();
        state
            .0
            .get("arxiv:ingested")
            .map(array)
            .unwrap_or_default()
            .iter()
            .filter_map(|v| v.as_str()?.parse().ok())
            .collect()
    };
    let targets: BTreeMap<_, _> = days
        .iter()
        .filter_map(|&day| {
            let dt = announce(day)?;
            if ctx.window.contains(dt) {
                Some((day, "window"))
            } else if ctx.catchup
                && ctx.use_state
                && !ingested.is_empty()
                && !ingested.contains(&day)
                && dt < ctx.window.start
                && ctx
                    .window
                    .start
                    .checked_sub_signed(Delta::days(4))
                    .is_some_and(|floor| dt > floor)
            {
                Some((day, "catchup"))
            } else {
                None
            }
        })
        .collect();
    if targets.is_empty() {
        if past.iter().all(|(_, result)| result.is_err()) && new.is_empty() {
            bail!(
                "arXiv listing requests failed: {}",
                past[0].1.as_ref().err().unwrap()
            );
        }
        ctx.note(
            days.last()
                .and_then(|d| Some((*d, announce(*d)?)))
                .map_or_else(
                    || "arxiv: no listing".into(),
                    |(d, ann)| {
                        format!(
                            "arxiv: no announcement in window; latest listing {} announced {}",
                            d.format("%a %d %b"),
                            ctx.window.iso(ann)
                        )
                    },
                ),
        );
        return Ok(Vec::new());
    }
    let latest = days.last().copied();
    let mut papers = BTreeMap::<String, Paper>::new();
    for (dataset, is_new) in [(&new, true), (&past, false)] {
        for (cat, doc) in dataset {
            let doc = match doc {
                Ok(doc) => doc,
                Err(e) => {
                    ctx.note(format!("arxiv {cat}: {e}"));
                    continue;
                }
            };
            if is_new && !latest.is_some_and(|d| listing_dates(doc).contains(&d)) {
                continue;
            }
            for (id, mut paper) in listing_papers(doc, if is_new { latest } else { None }) {
                if !paper.listing.is_some_and(|d| targets.contains_key(&d)) {
                    continue;
                }
                paper.categories.clear();
                let entry = papers.entry(id).or_insert(paper);
                if !entry.categories.iter().any(|c| c == cat) {
                    entry.categories.push((*cat).into());
                }
            }
        }
    }
    if new.is_empty() && targets.last_key_value().map(|(d, _)| *d) == latest {
        for (_, doc) in listing_pages(ctx, &src.categories, "new").await {
            if let Ok(doc) = doc {
                for (id, row) in listing_papers(&doc, latest) {
                    if let Some(p) = papers.get_mut(&id).filter(|p| p.abstract_text.is_empty()) {
                        p.abstract_text = row.abstract_text;
                    }
                }
            }
        }
    }
    let missing: Vec<_> = papers
        .iter()
        .filter(|(_, m)| m.abstract_text.is_empty())
        .map(|(id, _)| id.clone())
        .collect();
    for (i, chunk) in missing.chunks(150).enumerate() {
        if i > 0 {
            tokio::time::sleep(Duration::from_secs(3)).await;
        }
        let url = endpoint(
            Url::parse("https://export.arxiv.org/api/query")?,
            &[
                ("id_list", &chunk.join(",")),
                ("max_results", &chunk.len().to_string()),
            ],
        );
        let fetched = async {
            let response = require_ok(ctx.response(&url, RSS_ACCEPT, None).await?)?;
            let bytes = read_bytes_limited(response, MAX_BODY_BYTES).await?;
            parse_xml(&bytes)
        }
        .await;
        let doc = match fetched {
            Ok(doc) => doc,
            Err(e) => {
                ctx.note(format!("arxiv export API chunk {i}: {e}"));
                continue;
            }
        };
        for (i, _) in doc
            .nodes
            .iter()
            .enumerate()
            .filter(|(_, e)| e.tag == "entry")
        {
            let id = doc
                .children(i)
                .find(|(_, e)| e.tag == "id")
                .and_then(|(id_node, _)| ARXIV_ID.captures(doc.text(id_node)));
            let summary = doc.children(i).find(|(_, e)| e.tag == "summary");
            if let (Some(id), Some((sum_node, _))) = (id, summary) {
                if let Some(p) = papers.get_mut(&id[1]) {
                    p.abstract_text = clean_plain_text(doc.text(sum_node), 0);
                }
            }
        }
    }
    ingested.extend(targets.keys());
    let stored: Vec<_> = ingested
        .iter()
        .rev()
        .take(60)
        .rev()
        .map(ToString::to_string)
        .collect();
    ctx.state
        .lock()
        .unwrap()
        .0
        .insert("arxiv:ingested".into(), json!(stored));
    ctx.note(format!(
        "arxiv batches: {}",
        targets
            .iter()
            .filter_map(|(d, why)| {
                let ann = announce(*d)?;
                Some(format!(
                    "{d}({why}, {})",
                    fmt_label(ctx.lang, "arxiv_pub", &[("when", &ctx.window.iso(ann))])
                ))
            })
            .collect::<Vec<_>>()
            .join(", ")
    ));
    Ok(papers
        .into_iter()
        .map(|(id, p)| {
            let day = p.listing.unwrap();
            let mut c = candidate(
                ctx,
                src,
                first_value(&p.title, &id),
                format!("https://arxiv.org/abs/{id}"),
                announce(day),
                clean_plain_text(&p.abstract_text, ctx.summary_chars),
            );
            c.authors = p.authors;
            extra(
                &mut c,
                json!({"arxiv_id": id, "cats": p.categories, "subjects": p.subjects, "listing": day, "batch": targets[&day]}),
            );
            c
        })
        .collect())
}
