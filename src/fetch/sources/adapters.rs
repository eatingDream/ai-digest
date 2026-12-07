use std::{
    collections::{BTreeSet, HashMap, HashSet},
    sync::LazyLock,
    time::Duration,
};

use anyhow::{bail, ensure, Context, Result};
use chrono::{DateTime, Days, Duration as Delta, FixedOffset, NaiveDate, Utc};
use futures_util::{stream, StreamExt};
use regex::Regex;
use reqwest::StatusCode;
use serde_json::{json, Map, Value};
use url::Url;

use super::{
    ai_ok, array,
    arxiv::arxiv,
    candidate, clean_text, date_from_text,
    dom::{parse_xml, Document},
    endpoint, extra, first_value, fmt_label, parse_dt, record_errors, require_ok, short,
    source_url, str_field, SourceContext, AI_RE, DERIV_RE, PRERELEASE_RE, RSS_ACCEPT,
    SPAM_OWNER_RE,
};
use crate::{
    i18n::ft,
    model::{canon_url, norm_title, Cand, SourceSpec},
    net::{read_bytes_limited, MAX_BODY_BYTES},
};

pub async fn fetch_source(ctx: &SourceContext, source: &SourceSpec) -> Result<Vec<Cand>> {
    let mut rows = match source.source_type.as_str() {
        "rss" => feed(ctx, source, false).await?,
        "html_links" => html_links(ctx, source).await?,
        "arxiv" => arxiv(ctx, source).await?,
        "hf_daily" => hf_daily(ctx, source).await?,
        "hf_org_models" => hf_models(ctx, source, true).await?,
        "hf_trending" => hf_models(ctx, source, false).await?,
        "github_trending" => github_trending(ctx, source).await?,
        "github_releases" => github_releases(ctx, source).await?,
        "github_org_repos" => github_repositories(ctx, source, true).await?,
        "github_search" => github_repositories(ctx, source, false).await?,
        "hn" => hn(ctx, source).await?,
        "reddit" => feed(ctx, source, true).await?,
        ty => bail!("unsupported source type {ty}"),
    };
    if source.filter.as_deref() == Some("ai") {
        rows.retain(ai_ok);
    }
    Ok(rows)
}

fn partition_batch<T>(
    ctx: &SourceContext,
    label: &str,
    limit: usize,
    fail_if_all: bool,
    results: Vec<(String, Result<T>)>,
) -> Result<Vec<(String, T)>> {
    let total = results.len();
    let mut ok = Vec::with_capacity(total);
    let mut errors = Vec::new();
    for (name, res) in results {
        match res {
            Ok(v) => ok.push((name, v)),
            Err(e) => errors.push(format!("{name}: {e}")),
        }
    }
    record_errors(ctx, label, &errors, limit);
    if fail_if_all && total > 0 && errors.len() == total {
        bail!("{}", errors[0]);
    }
    Ok(ok)
}

async fn feed(ctx: &SourceContext, source: &SourceSpec, reddit: bool) -> Result<Vec<Cand>> {
    let base = source_url(source)?;
    let response = if reddit {
        let _guard = ctx.reddit.lock().await;
        tokio::time::sleep(Duration::from_secs(2)).await;
        require_ok(
            ctx.response(&base, "application/atom+xml", source.user_agent.as_deref())
                .await?,
        )?
    } else {
        require_ok(
            ctx.response(&base, RSS_ACCEPT, source.user_agent.as_deref())
                .await?,
        )?
    };
    let bytes = read_bytes_limited(response, MAX_BODY_BYTES).await?;
    let doc = parse_xml(&bytes)?;
    let entries = feed_entries(&doc);
    ensure!(
        reddit || !entries.is_empty(),
        "feed has 0 items (dead or format changed)"
    );
    static SUBMITTED: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"submitted by /u/\S+.*$").unwrap());
    let timestamp = ctx.now.min(ctx.window.end.with_timezone(&Utc)).timestamp();
    let rss_key = format!("rss:{}", source.id);
    let (use_rss_rescue, prev_seen) = if !reddit && ctx.use_state {
        let state = ctx.state.lock().unwrap();
        let seen = match state.0.get(&rss_key) {
            Some(Value::Object(map)) => map.clone(),
            _ => Map::new(),
        };
        (!seen.is_empty(), seen)
    } else {
        (false, Map::new())
    };
    let rescue_floor = ctx.window.start - Delta::hours(48);
    let mut all_urls = Vec::with_capacity(entries.len());
    let mut out = Vec::new();
    for entry in entries {
        let Ok(link) = base.join(entry.link) else {
            continue;
        };
        if entry.link.is_empty()
            || entry.title.is_empty()
            || !matches!(link.scheme(), "http" | "https")
        {
            continue;
        }
        let canonical = canon_url(link.as_str());
        if !reddit && ctx.use_state {
            all_urls.push(canonical.clone());
        }
        let mut late_rss = false;
        let mut date_unknown = false;
        let kept_date = match entry.date {
            Some(d) if ctx.window.contains(d) => Some(d),
            Some(d)
                if use_rss_rescue
                    && d >= rescue_floor
                    && d < ctx.window.start
                    && prev_seen
                        .get(&canonical)
                        .is_none_or(|v| v.as_i64().unwrap_or(0) > ctx.window.start.timestamp()) =>
            {
                late_rss = true;
                Some(d)
            }
            None if use_rss_rescue
                && prev_seen
                    .get(&canonical)
                    .is_none_or(|v| v.as_i64().unwrap_or(0) > ctx.window.start.timestamp()) =>
            {
                late_rss = true;
                date_unknown = true;
                None
            }
            _ => continue,
        };
        let mut summary = clean_text(entry.summary, ctx.summary_chars);
        if reddit {
            summary = SUBMITTED.replace(&summary, "").trim().into();
        }
        let mut c = candidate(
            ctx,
            source,
            clean_text(entry.title, 300),
            link.as_str(),
            kept_date,
            summary,
        );
        if !reddit {
            c.authors = entry.authors.into_iter().take(6).collect();
        }
        if late_rss {
            extra(
                &mut c,
                if date_unknown {
                    json!({"late_rss": true, "date_unknown": true})
                } else {
                    json!({"late_rss": true})
                },
            );
        }
        out.push(c);
    }
    if !reddit && ctx.use_state && !all_urls.is_empty() {
        let mut state = ctx.state.lock().unwrap();
        let entry = state.0.entry(rss_key).or_insert(Value::Null);
        let mut seen = match entry.take() {
            Value::Object(map) => map,
            _ => Map::new(),
        };
        let first = seen.is_empty();
        let current: HashSet<String> = all_urls.into_iter().collect();
        for u in &current {
            seen.entry(u.clone())
                .or_insert(json!(if first { 0 } else { timestamp }));
        }
        const MAX_RSS_SEEN: usize = 1000;
        if seen.len() > MAX_RSS_SEEN {
            let mut kept = Map::new();
            let mut departed = Vec::new();
            for (k, v) in seen {
                if current.contains(&k) {
                    kept.insert(k, v);
                } else {
                    departed.push((k, v));
                }
            }
            let remaining = MAX_RSS_SEEN.saturating_sub(kept.len());
            if remaining > 0 && !departed.is_empty() {
                departed.sort_by_key(|(_, v)| v.as_i64().unwrap_or(0));
                for (k, v) in departed.into_iter().rev().take(remaining) {
                    kept.insert(k, v);
                }
            }
            seen = kept;
        }
        *entry = Value::Object(seen);
    }
    Ok(out)
}

#[derive(Default)]
struct FeedEntry<'a> {
    title: &'a str,
    link: &'a str,
    enclosure: &'a str,
    summary: &'a str,
    date: Option<DateTime<FixedOffset>>,
    authors: Vec<String>,
}

fn feed_entries(doc: &Document) -> Vec<FeedEntry<'_>> {
    doc.nodes
        .iter()
        .enumerate()
        .filter(|(_, e)| matches!(e.tag.as_str(), "item" | "entry"))
        .map(|(id, _)| {
            let mut entry = FeedEntry::default();
            for (child, e) in doc.children(id) {
                let text = doc.text(child).trim();
                match e.tag.as_str() {
                    "title" => entry.title = text,
                    "link" if entry.link.is_empty() => {
                        let (href, rel) = (e.attr("href"), e.attr("rel"));
                        if !href.is_empty() && matches!(rel, "" | "alternate") {
                            entry.link = href;
                        } else if !text.is_empty() {
                            entry.link = text;
                        }
                    }
                    "guid" if entry.link.is_empty() && text.starts_with("http") => {
                        entry.link = text
                    }
                    "enclosure" if entry.enclosure.is_empty() => {
                        let url = e.attr("url").trim();
                        if !url.is_empty() {
                            entry.enclosure = url;
                        }
                    }
                    "description" | "summary" | "encoded" | "content"
                        if entry.summary.is_empty() =>
                    {
                        entry.summary = text
                    }
                    "group" if entry.summary.is_empty() => {
                        if let Some((desc_id, _)) =
                            doc.children(child).find(|(_, e)| e.tag == "description")
                        {
                            entry.summary = doc.text(desc_id).trim();
                        }
                    }
                    "pubDate" | "published" | "date" | "issued" | "updated"
                        if entry.date.is_none() =>
                    {
                        entry.date = parse_dt(text)
                    }
                    "author" | "creator" if !text.is_empty() => {
                        entry.authors.push(clean_text(text, 80))
                    }
                    _ => {}
                }
            }
            if entry.link.is_empty() {
                entry.link = entry.enclosure;
            }
            entry
        })
        .collect()
}

static JSON_DATE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#""datePublished"\s*:\s*"([^"]+)""#).unwrap());

async fn html_links(ctx: &SourceContext, src: &SourceSpec) -> Result<Vec<Cand>> {
    let base = source_url(src)?;
    let doc = ctx.html(&base, src.user_agent.as_deref()).await?;
    let pattern = Regex::new(src.pattern.as_deref().context("missing link pattern")?)?;
    let exclude = src.exclude.as_deref().map(Regex::new).transpose()?;
    let mut found = Map::new();
    let mut dates = HashMap::new();
    for (a_id, a) in doc.nodes.iter().enumerate().filter(|(_, e)| e.tag == "a") {
        let href = a.attr("href").trim();
        if href.is_empty()
            || !pattern.is_match(href)
            || exclude.as_ref().is_some_and(|rx| rx.is_match(href))
        {
            continue;
        }
        let Ok(url) = base.join(href) else { continue };
        let url = url.as_str();
        if !url.starts_with("http") || canon_url(url) == canon_url(base.as_str()) {
            continue;
        }
        let title = clean_text(doc.text(a_id), 200);
        if found
            .get(url)
            .and_then(Value::as_str)
            .is_none_or(|old| old.chars().count() < title.chars().count())
        {
            if let Some(date) = date_from_text(&title)
                .or_else(|| date_from_text(url))
                .or_else(|| date_from_text(short(doc.text(a.parent), 300)))
            {
                dates.insert(url.to_owned(), date);
            }
            found.insert(url.into(), json!(title));
        }
    }
    ensure!(!found.is_empty(), "0 links matched pattern (page changed?)");
    let key = format!("html:{}", src.id);
    let timestamp = ctx.now.min(ctx.window.end.with_timezone(&Utc)).timestamp();
    let (first, new) = {
        let mut state = ctx.state.lock().unwrap();
        let entry = state.0.entry(key).or_insert(Value::Null);
        let mut seen = match entry.take() {
            Value::Object(map) => map,
            Value::Array(list) => list
                .into_iter()
                .filter_map(|v| Some((v.as_str()?.to_owned(), json!(0))))
                .collect(),
            _ => Map::new(),
        };
        let first = seen.is_empty();
        let new: Vec<_> = if first || !ctx.use_state {
            found
                .keys()
                .take(src.first_run_keep.unwrap_or(6))
                .cloned()
                .collect()
        } else {
            found
                .keys()
                .filter(|url| {
                    seen.get(*url)
                        .is_none_or(|v| v.as_i64().unwrap_or(0) > ctx.window.start.timestamp())
                })
                .cloned()
                .collect()
        };
        for url in found.keys() {
            seen.entry(url)
                .or_insert(json!(if first { 0 } else { timestamp }));
        }
        if seen.len() > 3000 {
            let mut entries: Vec<_> = seen.into_iter().collect();
            entries.sort_by_key(|(_, v)| v.as_i64().unwrap_or(0));
            seen = entries.into_iter().rev().take(3000).rev().collect();
        }
        *entry = Value::Object(seen);
        (first, new)
    };
    let results = stream::iter(
        new.into_iter()
            .filter(|url| {
                dates
                    .get(url)
                    .is_none_or(|&d| d >= ctx.window.start - Delta::days(1))
            })
            .take(src.resolve_max.unwrap_or(15)),
    )
    .map(|url| async move {
        let details = if src.resolve {
            match Url::parse(&url) {
                Ok(target) => tokio::time::timeout(
                    Duration::from_secs(12),
                    ctx.html(&target, src.user_agent.as_deref()),
                )
                .await
                .ok()
                .and_then(Result::ok),
                Err(_) => None,
            }
        } else {
            None
        };
        (url, details)
    })
    .buffered(6)
    .collect::<Vec<_>>()
    .await;
    Ok(results
        .into_iter()
        .filter_map(|(url, doc)| {
            let mut dt = doc.as_ref().and_then(article_date);
            if dt.is_none() {
                if let Some(&hint) = dates.get(&url) {
                    if hint <= ctx.window.start - Delta::hours(12)
                        || hint > ctx.window.end + Delta::hours(12)
                    {
                        return None;
                    }
                    dt = Some(hint);
                }
            }
            if dt.is_some_and(|d| {
                !ctx.window.contains(d) && (first || !ctx.use_state || d > ctx.window.end)
            }) || (dt.is_none() && first && ctx.use_state)
            {
                return None;
            }
            let mut title = doc
                .as_ref()
                .and_then(|d| d.meta(&["og:title", "twitter:title"]))
                .map(|s| clean_text(s, 300))
                .unwrap_or_default();
            if title.is_empty() {
                title = found
                    .get(&url)
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
            }
            if title.is_empty() {
                title = url
                    .trim_end_matches('/')
                    .rsplit('/')
                    .next()
                    .unwrap_or_default()
                    .replace('-', " ");
            }
            let desc = doc
                .as_ref()
                .and_then(|d| d.meta(&["og:description", "description", "twitter:description"]))
                .unwrap_or_default();
            let mut c = candidate(ctx, src, title, url, dt, clean_text(desc, ctx.summary_chars));
            extra(
                &mut c,
                json!({"date_unknown": dt.is_none(), "baseline_run": first, "date_from": dt.map(|_| "page")}),
            );
            Some(c)
        })
        .collect())
}

fn article_date(doc: &Document) -> Option<DateTime<FixedOffset>> {
    doc.meta(&[
        "article:published_time",
        "og:published_time",
        "datePublished",
        "publish_date",
        "date",
        "pubdate",
        "parsely-pub-date",
    ])
    .and_then(parse_dt)
    .or_else(|| {
        doc.nodes
            .iter()
            .find(|e| e.tag == "time" && !e.attr("datetime").is_empty())
            .and_then(|e| parse_dt(e.attr("datetime")))
    })
    .or_else(|| {
        doc.nodes
            .iter()
            .enumerate()
            .filter(|(_, e)| e.tag == "script" && e.attr("type") == "application/ld+json")
            .find_map(|(id, _)| parse_dt(JSON_DATE.captures(doc.text(id))?.get(1)?.as_str()))
    })
}

async fn hf_daily(ctx: &SourceContext, src: &SourceSpec) -> Result<Vec<Cand>> {
    let base = source_url(src)?;
    let start = ctx.window.start.with_timezone(&Utc);
    let end = ctx.window.end.with_timezone(&Utc);
    let gap = ctx.use_state && ctx.daily_board_state;
    let age = ctx.now - end;
    let cutoff = if gap && age >= Delta::zero() && age < Delta::hours(12) {
        ctx.now
    } else {
        end
    }
    .min(ctx.now);
    let close = |d: NaiveDate| -> Option<DateTime<Utc>> {
        Some(d.succ_opt()?.and_hms_opt(0, 0, 0)?.and_utc())
    };
    let mut dates = BTreeSet::new();
    let mut cur = start.date_naive().pred_opt();
    while let Some(d) = cur {
        let Some(c) = close(d) else { break };
        if c > cutoff {
            break;
        }
        if start <= c && c < end {
            dates.insert(d);
        }
        cur = d.succ_opt();
    }
    if gap {
        let last = ctx
            .state
            .lock()
            .unwrap()
            .0
            .get("hf_daily:last")
            .and_then(Value::as_str)
            .and_then(|s| s.parse::<NaiveDate>().ok());
        if let Some(last) = last {
            let floor = cutoff
                .date_naive()
                .checked_sub_days(Days::new(14))
                .unwrap_or(NaiveDate::MIN);
            let mut cur = last.checked_add_days(Days::new(1)).map(|d| d.max(floor));
            while let Some(d) = cur {
                let Some(c) = close(d) else { break };
                if c > cutoff {
                    break;
                }
                dates.insert(d);
                cur = d.succ_opt();
            }
            dates.retain(|d| *d > last);
        }
    }
    let mut out = Vec::new();
    let mut counts = Vec::new();
    let mut last_fetched = None;
    for day in dates {
        let Some(close_time) = close(day) else {
            continue;
        };
        let day = day.to_string();
        let url = endpoint(base.clone(), &[("date", &day), ("limit", "100")]);
        let response = ctx
            .response(&url, "application/json", src.user_agent.as_deref())
            .await?;
        if response.status() == StatusCode::BAD_REQUEST {
            ctx.note(fmt_label(ctx.lang, "hf_not_open", &[("d", &day)]));
            break;
        }
        let bytes = read_bytes_limited(require_ok(response)?, MAX_BODY_BYTES).await?;
        let data: Value = serde_json::from_slice(&bytes)?;
        let papers = data.as_array().context("expected HF Daily JSON array")?;
        counts.push(format!("{day}({})", papers.len()));
        last_fetched = Some(day.clone());
        let date = close_time.fixed_offset();
        for item in papers {
            let p = &item["paper"];
            let aid = str_field(p, "id");
            if aid.is_empty() {
                continue;
            }
            let title = first_value(str_field(p, "title"), str_field(item, "title"));
            let summary = first_value(str_field(p, "summary"), str_field(p, "ai_summary"));
            let mut c = candidate(
                ctx,
                src,
                clean_text(title, 0),
                format!("https://huggingface.co/papers/{aid}"),
                Some(date),
                clean_text(summary, ctx.summary_chars),
            );
            c.authors = array(&p["authors"])
                .iter()
                .take(12)
                .map(|a| str_field(a, "name").to_owned())
                .collect();
            extra(
                &mut c,
                json!({"arxiv_id": aid, "github": p["githubRepo"], "project": p["projectPage"], "org": p["organization"]["fullname"], "hf_date": day}),
            );
            out.push(c);
        }
    }
    if let Some(day) = last_fetched.filter(|_| gap) {
        ctx.state
            .lock()
            .unwrap()
            .0
            .insert("hf_daily:last".into(), json!(day));
    }
    ctx.note(if counts.is_empty() {
        ft(ctx.lang, "hf_none").into()
    } else {
        format!("{}{}", ft(ctx.lang, "hf_utc"), counts.join(", "))
    });
    Ok(out)
}

async fn hf_models(ctx: &SourceContext, src: &SourceSpec, org_mode: bool) -> Result<Vec<Cand>> {
    let results = if org_mode {
        stream::iter(src.orgs.iter())
            .map(|org| async move {
                let url = endpoint(
                    Url::parse("https://huggingface.co/api/models").unwrap(),
                    &[
                        ("author", org),
                        ("sort", "createdAt"),
                        ("direction", "-1"),
                        ("limit", "25"),
                        ("full", "false"),
                    ],
                );
                (org.clone(), ctx.json(&url).await)
            })
            .buffered(12)
            .collect::<Vec<_>>()
            .await
    } else {
        vec![(String::new(), Ok(ctx.json(&source_url(src)?).await?))]
    };
    let ok = partition_batch(ctx, "hf_org_models", 8, false, results)?;
    let mut out = Vec::new();
    let cutoff = ctx.window.end - Delta::days(src.max_age_days.unwrap_or(21).into());
    let kind_path = match src.kind.as_str() {
        "dataset" => "datasets/",
        _ if src
            .url
            .as_deref()
            .is_some_and(|url| url.contains("/spaces")) =>
        {
            "spaces/"
        }
        _ => "",
    };
    for (org, data) in ok {
        for m in data.as_array().context("expected HF models JSON array")? {
            let Some(dt) = parse_dt(str_field(m, "createdAt")) else {
                continue;
            };
            if (org_mode && !ctx.window.contains(dt))
                || (!org_mode && (dt < cutoff || dt > ctx.window.end))
            {
                continue;
            }
            let id = first_value(str_field(m, "id"), str_field(m, "modelId"));
            if id.is_empty() || DERIV_RE.is_match(id) {
                continue;
            }
            let tags = array(&m["tags"])
                .iter()
                .filter_map(Value::as_str)
                .filter(|s| {
                    !s.starts_with("region:")
                        && !s.starts_with("endpoints")
                        && (!org_mode || !s.starts_with("autotrain"))
                })
                .take(if org_mode { 12 } else { 10 })
                .collect::<Vec<_>>()
                .join(", ");
            let pipeline = first_value(str_field(m, "pipeline_tag"), "None");
            let desc = if org_mode {
                format!(
                    "pipeline={pipeline}; library={}; tags={tags}",
                    first_value(str_field(m, "library_name"), "None")
                )
            } else {
                clean_text(
                    first_value(
                        str_field(&m["cardData"], "short_description"),
                        &format!("pipeline={pipeline}; tags={tags}"),
                    ),
                    300,
                )
            };
            let mut c = candidate(
                ctx,
                src,
                id,
                format!("https://huggingface.co/{kind_path}{id}"),
                Some(dt),
                desc,
            );
            extra(
                &mut c,
                if org_mode {
                    json!({"org": org, "pipeline": m["pipeline_tag"]})
                } else {
                    json!({"created_in_window": ctx.window.contains(dt), "discovery_only": true})
                },
            );
            out.push(c);
        }
    }
    Ok(out)
}

async fn github_trending(ctx: &SourceContext, src: &SourceSpec) -> Result<Vec<Cand>> {
    let fetched = stream::iter(src.urls.iter())
        .map(|url| async move {
            let res = match Url::parse(url) {
                Ok(parsed) => ctx.html(&parsed, src.user_agent.as_deref()).await,
                Err(err) => Err(err.into()),
            };
            (url.as_str(), res)
        })
        .buffered(4)
        .collect::<Vec<_>>()
        .await;
    let mut out = Vec::new();
    for (url, doc) in fetched {
        let doc = match doc {
            Ok(doc) => doc,
            Err(e) => {
                ctx.note(format!("gh_trending {url}: {e}"));
                continue;
            }
        };
        for (id, _) in doc
            .nodes
            .iter()
            .enumerate()
            .filter(|(_, e)| e.tag == "article" && e.has_class("Box-row"))
        {
            let Some((heading, _)) = doc.descendants(id).find(|(_, e)| e.tag == "h2") else {
                continue;
            };
            let Some((_, a)) = doc.descendants(heading).find(|(_, e)| e.tag == "a") else {
                continue;
            };
            let repo: String = a
                .attr("href")
                .trim_matches('/')
                .chars()
                .filter(|c| !c.is_whitespace())
                .collect();
            if repo.is_empty() {
                continue;
            }
            let desc = doc
                .descendants(id)
                .find(|(_, e)| e.tag == "p")
                .map(|(p_id, _)| clean_text(doc.text(p_id), 0))
                .unwrap_or_default();
            let language = doc
                .descendants(id)
                .find(|(_, e)| e.attr("itemprop") == "programmingLanguage")
                .map(|(l_id, _)| clean_text(doc.text(l_id), 0));
            let mut c = candidate(
                ctx,
                src,
                &repo,
                format!("https://github.com/{repo}"),
                Some(ctx.window.end - Delta::minutes(1)),
                desc,
            );
            extra(
                &mut c,
                json!({"language": language, "trending_list": url.split_once("github.com/").map_or(url, |(_, p)| p), "discovery_only": true}),
            );
            out.push(c);
        }
    }
    Ok(out)
}

async fn github_releases(ctx: &SourceContext, src: &SourceSpec) -> Result<Vec<Cand>> {
    const PER_PAGE: usize = 20;
    const MAX_PAGES: usize = 3;
    let results = stream::iter(src.repos.iter())
        .map(|repo| async move {
            let mut collected: Vec<Value> = Vec::new();
            for page in 1..=MAX_PAGES {
                let page_str = page.to_string();
                let per_page_str = PER_PAGE.to_string();
                let resp = match ctx
                    .gh_api(
                        &format!("repos/{repo}/releases"),
                        &[("per_page", &per_page_str), ("page", &page_str)],
                    )
                    .await
                {
                    Ok(v) => v,
                    Err(e) if page == 1 => return (repo.clone(), Err(e)),
                    Err(_) => break,
                };
                let items = array(&resp);
                let mut passed_window = false;
                for release in items {
                    let dt = parse_dt(first_value(
                        str_field(release, "published_at"),
                        str_field(release, "created_at"),
                    ));
                    if dt.is_some_and(|d| d < ctx.window.start) {
                        passed_window = true;
                    }
                    collected.push(release.clone());
                }
                if items.len() < PER_PAGE || passed_window {
                    break;
                }
            }
            (repo.clone(), Ok(Value::Array(collected)))
        })
        .buffered(16)
        .collect::<Vec<_>>()
        .await;
    let ok = partition_batch(ctx, "gh_releases", 10, true, results)?;
    let mut out = Vec::new();
    for (repo, result) in ok {
        let mut releases = Vec::new();
        for release in array(&result) {
            let dt = parse_dt(first_value(
                str_field(release, "published_at"),
                str_field(release, "created_at"),
            ));
            if !dt.is_some_and(|d| ctx.window.contains(d)) || release["draft"] == true {
                continue;
            }
            let tag = str_field(release, "tag_name");
            let title = first_value(str_field(release, "name"), tag);
            if repo != "ggml-org/llama.cpp"
                && (release["prerelease"] == true
                    || PRERELEASE_RE.is_match(&format!("{title} {tag}")))
            {
                continue;
            }
            if title.is_empty() {
                continue;
            }
            let link = str_field(release, "html_url");
            let mut c = candidate(
                ctx,
                src,
                format!("{repo} {}", clean_text(title, 120)),
                first_value(link, &format!("https://github.com/{repo}/releases")),
                dt,
                clean_text(str_field(release, "body"), ctx.summary_chars),
            );
            extra(&mut c, json!({"repo": repo}));
            releases.push(c);
        }
        releases.sort_by_key(|c| std::cmp::Reverse(c.published.clone()));
        let count = releases.len();
        if let Some(mut c) = releases.into_iter().next() {
            if count > 1 {
                c.extra.insert("releases_in_window".into(), json!(count));
            }
            out.push(c);
        }
    }
    Ok(out)
}

async fn github_repositories(
    ctx: &SourceContext,
    src: &SourceSpec,
    org_mode: bool,
) -> Result<Vec<Cand>> {
    let results = if org_mode {
        stream::iter(src.orgs.iter())
            .map(|org| async move {
                (
                    org.clone(),
                    ctx.gh_api(
                        &format!("orgs/{org}/repos"),
                        &[
                            ("sort", "created"),
                            ("direction", "desc"),
                            ("per_page", "8"),
                        ],
                    )
                    .await,
                )
            })
            .buffered(6)
            .collect()
            .await
    } else {
        let since = (ctx.window.end - Delta::days(3))
            .with_timezone(&Utc)
            .date_naive()
            .to_string();
        let mut collected = Vec::with_capacity(src.queries.len());
        for (i, query) in src.queries.iter().enumerate() {
            let query = query.replace("{since3}", &since);
            collected.push((
                format!("q{}", i + 1),
                ctx.gh_api(
                    "search/repositories",
                    &[
                        ("q", &query),
                        ("sort", "stars"),
                        ("order", "desc"),
                        ("per_page", "50"),
                    ],
                )
                .await,
            ));
            if i + 1 < src.queries.len() {
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        }
        collected
    };
    let ok = partition_batch(
        ctx,
        if org_mode {
            "gh_org_repos"
        } else {
            "gh_search"
        },
        if org_mode { 6 } else { 4 },
        true,
        results,
    )?;
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for (name, value) in ok {
        let list = if org_mode {
            array(&value)
        } else {
            array(&value["items"])
        };
        for it in list {
            let title = str_field(it, "full_name");
            let url = str_field(it, "html_url");
            if title.is_empty() || url.is_empty() {
                continue;
            }
            let dt = parse_dt(str_field(it, "created_at"));
            let desc = str_field(it, "description");
            let tags: Vec<_> = array(&it["topics"])
                .iter()
                .filter_map(Value::as_str)
                .take(8)
                .collect();
            if org_mode {
                if !dt.is_some_and(|d| ctx.window.contains(d)) || it["fork"] == true {
                    continue;
                }
            } else {
                let owner = title.split('/').next().unwrap_or_default();
                let key = norm_title(desc);
                if SPAM_OWNER_RE.is_match(owner)
                    || (!key.is_empty() && !seen.insert(short(&key, 40).to_owned()))
                {
                    continue;
                }
                if !AI_RE.is_match(&format!("{title} {} {}", tags.join(" "), short(desc, 300))) {
                    continue;
                }
            }
            let mut c = candidate(ctx, src, title, url, dt, clean_text(desc, 400));
            extra(
                &mut c,
                if org_mode {
                    json!({"org": name})
                } else {
                    json!({"language": it["language"], "topics": tags, "discovery_only": true})
                },
            );
            out.push(c);
        }
    }
    Ok(out)
}

async fn hn(ctx: &SourceContext, src: &SourceSpec) -> Result<Vec<Cand>> {
    let base = Url::parse(
        src.url
            .as_deref()
            .unwrap_or("https://hn.algolia.com/api/v1/search_by_date"),
    )?;
    let filter = format!(
        "created_at_i>={},created_at_i<{},points>={}",
        ctx.window.start.timestamp(),
        ctx.window.end.timestamp(),
        src.min_points.unwrap_or(25)
    );
    let mut out = Vec::new();
    for page in 0..10 {
        let url = endpoint(
            base.clone(),
            &[
                ("tags", "story"),
                ("numericFilters", &filter),
                ("hitsPerPage", "500"),
                ("page", &page.to_string()),
            ],
        );
        let value = ctx.json(&url).await?;
        for h in array(&value["hits"]) {
            let id = str_field(h, "objectID");
            let discussion = format!("https://news.ycombinator.com/item?id={id}");
            let url = first_value(str_field(h, "url"), &discussion);
            let title = clean_text(str_field(h, "title"), 0);
            let host = Url::parse(url)
                .ok()
                .and_then(|u| u.host_str().map(str::to_owned))
                .unwrap_or_default();
            let date = h["created_at_i"]
                .as_i64()
                .and_then(|n| DateTime::from_timestamp(n, 0))
                .map(|dt| dt.fixed_offset());
            if !date.is_some_and(|d| ctx.window.contains(d))
                || !AI_RE.is_match(&format!("{title} {host}"))
            {
                continue;
            }
            let mut c = candidate(
                ctx,
                src,
                title,
                url,
                date,
                clean_text(str_field(h, "story_text"), 300),
            );
            extra(&mut c, json!({"hn": discussion}));
            out.push(c);
        }
        if page + 1 >= value["nbPages"].as_u64().unwrap_or(0) {
            break;
        }
    }
    Ok(out)
}
