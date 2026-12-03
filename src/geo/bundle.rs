use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Write,
    fs, io,
    path::{Component, Path, PathBuf},
};

use anyhow::{ensure, Context, Result};
use chrono::{DateTime, Utc};

use super::{
    feeds::{
        render_api_catalog, render_atom_feed, render_json_feed, render_robots_txt, render_rss_feed,
        render_sitemap_xml,
    },
    head::{build_index_json_ld, build_issue_json_ld},
    markdown::{
        dedup_aliases, latest_md_for_lang, render_agent_skill_files, render_index_markdown,
        render_issue_markdown, render_llms_full_txt_lazy, render_llms_txt,
        render_search_index_json,
    },
    md_path, site_origin, sort_recent,
    worker::{
        build_link_header_for, parse_headers, render_geo_headers_with_indexnow, worker_enabled,
    },
    GeoPage, PageType, API_CATALOG_PATH, DISALLOW_ALL, GEO_ROOT_FILES, OG_CARD_PATH, SKILL_INDEX,
    SKILL_PATH,
};
use crate::{
    assets,
    i18n::Lang,
    model::{
        atomic_write_bytes, atomic_write_text, files_under, parallel_try_map, sha256_file_hex,
        sha256_hex, stage_hard_link_or_copy, stage_write_bytes, stage_write_text,
        validate_indexnow_key, CachedMarkdownArtifact, SiteConfig,
    },
};

fn remove_file(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

fn indexnow_key_stem(rel: &Path) -> Option<&str> {
    (rel.parent() == Some(Path::new("")))
        .then(|| rel.file_name().and_then(|s| s.to_str()))
        .flatten()
        .filter(|name| !name.eq_ignore_ascii_case("robots.txt"))
        .and_then(|name| name.strip_suffix(".txt"))
        .filter(|stem| !stem.is_empty() && validate_indexnow_key(stem).is_ok())
}

fn is_managed_indexnow_file(public: &Path, rel: &Path) -> bool {
    let Some(stem) = indexnow_key_stem(rel) else {
        return false;
    };
    fs::read_to_string(public.join(rel)).is_ok_and(|body| body == stem)
}

fn is_geo_path(rel: &Path) -> bool {
    rel.starts_with(".well-known")
        || rel
            .extension()
            .is_some_and(|s| s.eq_ignore_ascii_case("md"))
        || rel
            .file_name()
            .and_then(|s| s.to_str())
            .is_some_and(|name| GEO_ROOT_FILES.contains(&name))
}

fn is_geo_header_path(rel: &Path) -> bool {
    is_geo_path(rel) || indexnow_key_stem(rel).is_some()
}

fn prune_geo(public: &Path, keep: Option<&BTreeSet<PathBuf>>) -> Result<()> {
    if keep.is_none() {
        let wk = public.join(".well-known");
        match fs::symlink_metadata(&wk) {
            Ok(meta) if meta.is_dir() => fs::remove_dir_all(wk)?,
            Ok(_) => remove_file(&wk)?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
    }
    for path in files_under(public)? {
        let relative = path.strip_prefix(public)?;
        if (is_geo_path(relative) || is_managed_indexnow_file(public, relative))
            && keep.is_none_or(|keep| !keep.contains(relative))
        {
            remove_file(&path)?;
        }
    }
    Ok(())
}

pub fn clean_stale_geo_files(public: &Path) -> Result<()> {
    prune_geo(public, None)
}

fn merge_geo_headers(old: &str, geo: Option<&str>) -> String {
    let (mut global, _) = parse_headers(old);
    global.retain(|key, value| {
        let key = key.to_ascii_lowercase();
        !(matches!(key.as_str(), "content-signal" | "link")
            || (key == "vary" && value.eq_ignore_ascii_case("accept"))
            || (geo.is_some() && key == "x-robots-tag"))
    });
    if let Some(geo) = geo {
        global.extend(parse_headers(geo).0);
    }
    let mut rest = String::new();
    let mut favicon = String::new();
    let mut path = "";
    for line in old.lines() {
        let trimmed = line.trim();
        if !trimmed.is_empty() && line == line.trim_start() && line.starts_with('/') {
            path = trimmed;
        }
        if path == "/*"
            || (!path.is_empty() && is_geo_header_path(Path::new(path.trim_start_matches('/'))))
            || (geo.is_some() && matches!(path, "/404.html" | "/robots.txt"))
        {
            continue;
        }
        let block = if path == "/favicon.svg" {
            &mut favicon
        } else {
            &mut rest
        };
        writeln!(block, "{line}").unwrap();
    }
    let mut output = String::new();
    if !global.is_empty() {
        output.push_str("/*\n");
        for (key, value) in global {
            writeln!(output, "  {key}: {value}").unwrap();
        }
    }
    output.push_str(&favicon);
    output.push_str(&rest);
    if let Some(geo) = geo.and_then(|text| text.find("/404.html\n").map(|i| &text[i..])) {
        output.push_str(geo);
    }
    output
}

pub fn write_private_robots(public: &Path) -> Result<()> {
    write_private_robots_impl(public, false)
}

pub(crate) fn write_private_robots_staged(public: &Path) -> Result<()> {
    write_private_robots_impl(public, true)
}

fn write_private_robots_impl(public: &Path, staged: bool) -> Result<()> {
    clean_stale_geo_files(public)?;
    let path = public.join("_headers");
    let old = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e.into()),
    };
    let clean = merge_geo_headers(&old, None);
    const NOINDEX: &str = "  X-Robots-Tag: noindex, nofollow\n";
    let headers = if let Some(global) = clean.strip_prefix("/*\n") {
        let mut text = format!("/*\n{NOINDEX}");
        let mut global_block = true;
        for line in global.lines() {
            if line.starts_with('/') {
                global_block = false;
            }
            if global_block
                && line
                    .trim_start()
                    .split_once(':')
                    .is_some_and(|(key, _)| key.eq_ignore_ascii_case("X-Robots-Tag"))
            {
                continue;
            }
            writeln!(text, "{line}").unwrap();
        }
        text
    } else {
        format!("/*\n{NOINDEX}{clean}")
    };
    if staged {
        stage_write_text(&path, &headers)?;
        stage_write_text(&public.join("robots.txt"), DISALLOW_ALL)?;
    } else {
        atomic_write_text(&path, &headers)?;
        atomic_write_text(&public.join("robots.txt"), DISALLOW_ALL)?;
    }
    Ok(())
}

fn validate_md_path(path: &str) -> Result<()> {
    let relative = Path::new(path);
    ensure!(
        relative
            .components()
            .all(|comp| matches!(comp, Component::Normal(_)))
            && relative.extension().is_some_and(|e| e == "md")
            && !path.contains('\\')
            && !path.split('/').any(|part| matches!(part, "" | "." | "..")),
        "invalid GEO Markdown path"
    );
    Ok(())
}

type ClassifiedGeoPages<'a> = (BTreeMap<Lang, Vec<&'a GeoPage>>, Vec<&'a GeoPage>);

fn classify_geo_pages<'a>(pages: &[&'a GeoPage]) -> Result<ClassifiedGeoPages<'a>> {
    let mut entries = BTreeMap::<Lang, Vec<&'a GeoPage>>::new();
    let mut aliases = Vec::new();
    for &page in pages {
        validate_md_path(&page.rel_md)?;
        if page.page_type == PageType::Issue {
            ensure!(
                page.parsed.is_some(),
                "GEO bundle is missing parsed issue HTML"
            );
            if page.is_canonical {
                entries.entry(page.lang).or_default().push(page);
            } else if page.rel_md.ends_with("/daily/latest.md")
                || page.rel_md.ends_with("/weekly/latest.md")
                || matches!(page.rel_md.as_str(), "daily/latest.md" | "weekly/latest.md")
            {
                aliases.push(page);
            }
        }
    }
    for list in entries.values_mut() {
        sort_recent(list);
    }
    Ok((entries, aliases))
}

#[allow(clippy::too_many_arguments)]
fn populate_site_geo_files(
    generated: &mut BTreeMap<PathBuf, String>,
    pages: &[&GeoPage],
    entries: &BTreeMap<Lang, Vec<&GeoPage>>,
    aliases: &[&GeoPage],
    config: &SiteConfig,
    lang_paths: bool,
    now: DateTime<Utc>,
    public: &Path,
) -> Result<()> {
    let origin = site_origin(&config.domain);
    let search = config.geo_search && worker_enabled(config);
    generated.insert(
        "robots.txt".into(),
        render_robots_txt(&origin, &config.content_signal, config.geo_ai_train, false),
    );
    generated.insert("sitemap.xml".into(), render_sitemap_xml(pages, &origin));
    let primary = if entries.contains_key(&Lang::ZhCn) {
        Lang::ZhCn
    } else {
        Lang::En
    };
    let mut feed_scopes: Vec<(&str, Lang, &[&GeoPage])> = vec![(
        "/",
        primary,
        entries.get(&primary).map_or(&[][..], Vec::as_slice),
    )];
    if lang_paths {
        for (lang, path) in [(Lang::ZhCn, "/zh/"), (Lang::En, "/en/")] {
            if let Some(list) = entries.get(&lang) {
                feed_scopes.push((path, lang, list.as_slice()));
            }
        }
    }
    for (path, lang, list) in feed_scopes {
        let (atom, rss, json_f) = (
            format!("{path}feed.xml"),
            format!("{path}rss.xml"),
            format!("{path}feed.json"),
        );
        generated.insert(
            atom.trim_start_matches('/').into(),
            render_atom_feed(list, &origin, &atom, path, lang, now),
        );
        generated.insert(
            rss.trim_start_matches('/').into(),
            render_rss_feed(list, &origin, &rss, path, lang, now),
        );
        generated.insert(
            json_f.trim_start_matches('/').into(),
            render_json_feed(list, &origin, &json_f, path, lang),
        );
    }
    generated.insert(
        "llms.txt".into(),
        render_llms_txt(&origin, entries, aliases, search, worker_enabled(config)),
    );
    generated.insert(
        API_CATALOG_PATH.into(),
        render_api_catalog(&origin, search, lang_paths),
    );
    let unique_aliases = dedup_aliases(aliases);
    let zh_latest = latest_md_for_lang(Lang::ZhCn, &unique_aliases, entries);
    let en_latest = latest_md_for_lang(Lang::En, &unique_aliases, entries);
    let (skill, index) = render_agent_skill_files(
        &origin,
        zh_latest.as_deref(),
        en_latest.as_deref(),
        search,
        worker_enabled(config),
    );
    generated.insert(SKILL_PATH.into(), skill);
    generated.insert(SKILL_INDEX.into(), index);
    if search {
        generated.insert(
            "search-index.json".into(),
            render_search_index_json(pages, &origin, now),
        );
    }
    let indexnow_key = Some(config.indexnow_key.as_str()).filter(|k| !k.is_empty());
    if let Some(key) = indexnow_key {
        validate_indexnow_key(key)?;
        generated.insert(format!("{key}.txt").into(), key.to_owned());
    }
    let old_headers = match fs::read_to_string(public.join("_headers")) {
        Ok(text) => text,
        Err(e) if e.kind() == io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e.into()),
    };
    let default_index_md = pages
        .iter()
        .copied()
        .find(|p| p.page_type == PageType::Index && p.rel_md == "index.md")
        .or_else(|| {
            pages
                .iter()
                .copied()
                .find(|p| p.page_type == PageType::Index)
        })
        .map_or_else(|| "/index.md".into(), md_path);
    let geo_headers = render_geo_headers_with_indexnow(
        &config.content_signal,
        &build_link_header_for(search, "/feed.xml", &default_index_md),
        indexnow_key,
    );
    generated.insert(
        "_headers".into(),
        merge_geo_headers(&old_headers, Some(&geo_headers)),
    );
    Ok(())
}

fn render_geo_page_md(
    page: &GeoPage,
    entries: &BTreeMap<Lang, Vec<&GeoPage>>,
    origin: &str,
    search: bool,
) -> String {
    if let Some(issue) = &page.parsed {
        let ld = build_issue_json_ld(issue, page, origin);
        render_issue_markdown(issue, page, origin, search, Some(&ld))
    } else {
        let list = entries.get(&page.lang).map_or(&[][..], Vec::as_slice);
        let ld = build_index_json_ld(page, origin, list, search);
        render_index_markdown(page, list, origin, search, Some(&ld))
    }
}

fn stage_bytes_or_reuse(prev: &Path, dst: &Path, bytes: &[u8]) -> Result<()> {
    if prev.is_file() && fs::read(prev).ok().as_deref() == Some(bytes) {
        stage_hard_link_or_copy(prev, dst)?;
    } else {
        stage_write_bytes(dst, bytes)?;
    }
    Ok(())
}

struct IncrementalGeoCtx<'a> {
    prev_public: &'a Path,
    md_dep_keys: &'a BTreeMap<String, String>,
    prev_md_cache: &'a BTreeMap<String, CachedMarkdownArtifact>,
    privacy_patterns_same: bool,
}

fn write_public_geo_bundle_core(
    public: &Path,
    pages: &[&GeoPage],
    config: &SiteConfig,
    lang_paths: bool,
    now: DateTime<Utc>,
    extra_markdown: &BTreeMap<String, String>,
    inc: Option<&IncrementalGeoCtx<'_>>,
) -> Result<(Vec<PathBuf>, IncrementalGeoOutcome)> {
    let origin = site_origin(&config.domain);
    let search = config.geo_search && worker_enabled(config);
    let (entries, aliases) = classify_geo_pages(pages)?;
    for path in extra_markdown.keys() {
        validate_md_path(path)?;
    }

    let mut seen_md = BTreeSet::new();
    let mut canonical_pages: Vec<&GeoPage> = Vec::new();
    let mut parent_dirs = BTreeSet::new();
    for &page in pages {
        ensure!(
            seen_md.insert(page.rel_md.clone()),
            "duplicate GEO Markdown path"
        );
        if page.page_type == PageType::Issue && page.is_canonical {
            canonical_pages.push(page);
        }
        if inc.is_some() {
            if let Some(parent) = public.join(&page.rel_md).parent() {
                parent_dirs.insert(parent.to_path_buf());
            }
        }
    }
    for path in extra_markdown.keys() {
        ensure!(seen_md.insert(path.clone()), "duplicate GEO Markdown path");
    }
    for dir in parent_dirs {
        fs::create_dir_all(dir)?;
    }

    let md_results = parallel_try_map(pages, 4, |&page| {
        let rel_path = PathBuf::from(&page.rel_md);
        if let Some(ctx) = inc {
            let dep_key = ctx
                .md_dep_keys
                .get(&page.rel_md)
                .cloned()
                .unwrap_or_default();
            let prev_file = ctx.prev_public.join(&rel_path);
            let dst = public.join(&rel_path);
            let reused = if page.page_type == PageType::Issue && !dep_key.is_empty() {
                ctx.prev_md_cache
                    .get(&page.rel_md)
                    .filter(|cached| cached.dep_key == dep_key)
                    .and_then(|cached| {
                        let live = sha256_file_hex(&prev_file).ok()??;
                        (live == cached.md_sha256).then_some(cached)
                    })
            } else {
                None
            };
            if let Some(cached) = reused {
                stage_hard_link_or_copy(&prev_file, &dst)?;
                let clean = cached.privacy_clean && ctx.privacy_patterns_same;
                return Ok((
                    page.rel_md.clone(),
                    Some(CachedMarkdownArtifact {
                        dep_key,
                        md_sha256: cached.md_sha256.clone(),
                        privacy_clean: clean,
                    }),
                    clean.then_some(rel_path),
                    None,
                ));
            }
            let md = render_geo_page_md(page, &entries, &origin, search);
            let md_sha256 = sha256_hex(md.as_bytes());
            if prev_file.is_file()
                && sha256_file_hex(&prev_file)?.as_deref() == Some(md_sha256.as_str())
            {
                stage_hard_link_or_copy(&prev_file, &dst)?;
            } else {
                stage_write_text(&dst, &md)?;
            }
            let canon_body = (page.page_type == PageType::Issue && page.is_canonical).then_some(md);
            Ok((
                page.rel_md.clone(),
                Some(CachedMarkdownArtifact {
                    dep_key,
                    md_sha256,
                    privacy_clean: false,
                }),
                None,
                canon_body,
            ))
        } else {
            let md = render_geo_page_md(page, &entries, &origin, search);
            Ok((page.rel_md.clone(), None, None, Some(md)))
        }
    })?;

    let mut rendered_md = BTreeMap::<String, String>::new();
    let mut next_md_cache = BTreeMap::<String, CachedMarkdownArtifact>::new();
    let mut clean_public_skip = BTreeSet::<PathBuf>::new();
    let mut generated = BTreeMap::<PathBuf, String>::new();
    for (rel_md, artifact, clean_rel, body) in md_results {
        if let Some(path) = clean_rel {
            clean_public_skip.insert(path);
        }
        if let Some(art) = artifact {
            next_md_cache.insert(rel_md.clone(), art);
        }
        if let Some(text) = body {
            if inc.is_none() {
                generated.insert(PathBuf::from(&rel_md), text.clone());
            }
            rendered_md.insert(rel_md, text);
        }
    }
    for (path, content) in extra_markdown {
        generated.insert(path.into(), content.clone());
    }

    canonical_pages.sort_by_key(|p| std::cmp::Reverse((&p.date_iso, &p.kind)));
    let llms_full = render_llms_full_txt_lazy(
        &origin,
        canonical_pages.into_iter().map(|p| {
            let content = if let Some(md) = rendered_md.get(&p.rel_md) {
                Ok(md.clone())
            } else {
                fs::read_to_string(public.join(&p.rel_md))
                    .with_context(|| format!("read staged markdown {}", p.rel_md))
            };
            (p, content)
        }),
        search,
    )?;
    generated.insert("llms-full.txt".into(), llms_full);
    populate_site_geo_files(
        &mut generated,
        pages,
        &entries,
        &aliases,
        config,
        lang_paths,
        now,
        public,
    )?;

    let mut written = Vec::new();
    if let Some(ctx) = inc {
        for (relative, content) in generated {
            let dst = public.join(&relative);
            if relative == Path::new("_headers") {
                stage_write_text(&dst, &content)?;
            } else {
                stage_bytes_or_reuse(&ctx.prev_public.join(&relative), &dst, content.as_bytes())?;
            }
        }
        stage_bytes_or_reuse(
            &ctx.prev_public.join(OG_CARD_PATH),
            &public.join(OG_CARD_PATH),
            assets::OG_CARD_PNG,
        )?;
    } else {
        let mut keep: BTreeSet<_> = generated.keys().cloned().collect();
        keep.insert(PathBuf::from(OG_CARD_PATH));
        if worker_enabled(config) {
            keep.extend(["_worker.js".into(), "_routes.json".into()]);
        }
        prune_geo(public, Some(&keep))?;
        for (relative, content) in generated {
            let path = public.join(relative);
            if fs::read(&path).ok().as_deref() != Some(content.as_bytes()) {
                atomic_write_text(&path, &content)?;
            }
            written.push(path);
        }
        let og_path = public.join(OG_CARD_PATH);
        if fs::read(&og_path).ok().as_deref() != Some(assets::OG_CARD_PNG) {
            atomic_write_bytes(&og_path, assets::OG_CARD_PNG)?;
        }
        written.push(og_path);
    }
    Ok((
        written,
        IncrementalGeoOutcome {
            markdowns: next_md_cache,
            clean_public_skip,
        },
    ))
}

pub fn write_public_geo_bundle(
    public: &Path,
    pages: &[GeoPage],
    config: &SiteConfig,
    lang_paths: bool,
    now: DateTime<Utc>,
    extra_markdown: &BTreeMap<String, String>,
) -> Result<Vec<PathBuf>> {
    if config.encrypt {
        write_private_robots(public)?;
        return Ok(vec![public.join("robots.txt")]);
    }
    let page_refs: Vec<&GeoPage> = pages.iter().collect();
    let (written, _) = write_public_geo_bundle_core(
        public,
        &page_refs,
        config,
        lang_paths,
        now,
        extra_markdown,
        None,
    )?;
    Ok(written)
}

pub(crate) struct IncrementalGeoOutcome {
    pub markdowns: BTreeMap<String, CachedMarkdownArtifact>,
    pub clean_public_skip: BTreeSet<PathBuf>,
}

/// Incremental public GEO bundle writer for private staging directories:
/// checks & hard-links verified unchanged `.md` mirrors and renders dirty `.md` files
/// in parallel (0 re-renders, 0 disk rewrites on unchanged issues), lazily reads canonical
/// `.md` files up to `LLMS_FULL_BUDGET` for `llms-full.txt`, and writes without per-file fsync.
#[allow(clippy::too_many_arguments)]
pub(crate) fn write_public_geo_bundle_incremental(
    stage_public: &Path,
    prev_public: &Path,
    pages: &[&GeoPage],
    md_dep_keys: &BTreeMap<String, String>,
    prev_md_cache: &BTreeMap<String, CachedMarkdownArtifact>,
    config: &SiteConfig,
    lang_paths: bool,
    now: DateTime<Utc>,
    privacy_patterns_same: bool,
) -> Result<IncrementalGeoOutcome> {
    let empty = BTreeMap::new();
    let ctx = IncrementalGeoCtx {
        prev_public,
        md_dep_keys,
        prev_md_cache,
        privacy_patterns_same,
    };
    let (_, outcome) = write_public_geo_bundle_core(
        stage_public,
        pages,
        config,
        lang_paths,
        now,
        &empty,
        Some(&ctx),
    )?;
    Ok(outcome)
}
