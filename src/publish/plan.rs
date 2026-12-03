use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Write as _,
    fs,
    path::{Path, PathBuf},
    sync::LazyLock,
};

use anyhow::{bail, ensure, Context, Result};
use sha2::{Digest as _, Sha256};

use super::{
    build::unlock_opts_for,
    source::{
        clean_template, read_if_present, source_pages_cached, IssueRef, SourcePage,
        LEGACY_BOOT_HASH, LEGACY_LANG_HASH, LEGACY_READER_HASH,
    },
};
use crate::{
    assets,
    crypto::{self, ScriptAllowlist, UnlockOptions},
    geo::{self, GeoPage, PageType},
    i18n::Lang,
    model::{
        files_under, is_protected_security_header, stage_write_text, CachedSourceIr, LangAlt,
        LinkItem, SiteConfig, SiteContext, IR_SCHEMA_VERSION,
    },
    render::{self, ArchiveIssue, NavOptions, RenderOptions},
};

pub(super) fn trusted_scripts(
    legacy: Option<&str>,
    demo_password: Option<&str>,
    plans: &Plans,
) -> Result<ScriptAllowlist> {
    let mut allowed = ScriptAllowlist::default();
    for hash in [LEGACY_BOOT_HASH, LEGACY_READER_HASH, LEGACY_LANG_HASH] {
        allowed.allow_legacy_hash(hash);
    }
    if let Some(template) = legacy {
        for lang in plans
            .pages
            .values()
            .map(|p| p.lang)
            .collect::<BTreeSet<_>>()
        {
            allowed.allow_legacy_template(
                template,
                UnlockOptions {
                    lang,
                    demo_password,
                    ..UnlockOptions::default()
                },
            )?;
        }
    }
    Ok(allowed)
}

pub(super) enum PageBody {
    Issue {
        source: Box<SourcePage>,
        nav: Box<NavOptions>,
    },
    Index {
        html: String,
    },
}

pub(super) struct PagePlan {
    pub body: PageBody,
    pub geo: GeoPage,
    pub lang: Lang,
    pub shell_alt: Option<LangAlt>,
    pub alt_rel: String,
}

impl PagePlan {
    pub fn render_base_html(&self) -> Result<String> {
        match &self.body {
            PageBody::Issue { source, nav } => {
                let raw = source.load_html()?;
                Ok(render::inject_nav(&raw, nav))
            }
            PageBody::Index { html } => Ok(html.clone()),
        }
    }

    pub fn raw_source_sha256(&self) -> Option<&str> {
        match &self.body {
            PageBody::Issue { source, .. } => Some(source.raw_sha256.as_str()),
            PageBody::Index { .. } => None,
        }
    }
}

#[derive(Default)]
pub(super) struct Plans {
    pub pages: BTreeMap<PathBuf, PagePlan>,
    pub prefixes: Vec<String>,
    pub public_root_aliases: Vec<String>,
    pub redirect_root: Option<String>,
    pub symmetric: bool,
    pub next_sources: BTreeMap<String, CachedSourceIr>,
}

pub(super) fn url_prefix(parts: &[&str]) -> String {
    let joined = parts
        .iter()
        .filter(|s| !s.is_empty())
        .copied()
        .collect::<Vec<_>>()
        .join("/");
    if joined.is_empty() {
        String::new()
    } else {
        format!("/{joined}")
    }
}

pub(super) fn page_path(prefix: &str, rel: &str) -> String {
    format!("{prefix}/{rel}")
}

fn with_alt(alt: Option<&LangAlt>, rel: &str) -> Option<LangAlt> {
    alt.map(|alt| LangAlt {
        lang: alt.lang,
        base: format!("{}{rel}", alt.base),
    })
}

fn issue_link(prefix: &str, issue: &IssueRef) -> LinkItem {
    LinkItem {
        label: issue.end.format("%m.%d").to_string(),
        url: page_path(prefix, &issue.rel()),
    }
}

pub(super) struct Edition<'a> {
    pub lang: Lang,
    pub default_lang: Lang,
    pub prefix: &'a str,
    pub canonical: &'a str,
    pub pages: &'a [SourcePage],
    pub other_prefix: Option<&'a str>,
    pub other_pages: &'a [SourcePage],
    pub external: Option<&'a LangAlt>,
    pub feed: &'a str,
    pub encrypt: bool,
}

impl Edition<'_> {
    fn alternate(&self, issue: Option<&IssueRef>, rel: &str) -> (Option<LangAlt>, String) {
        if let Some(prefix) = self.other_prefix {
            let rel = if issue.is_some_and(|i| !self.other_pages.iter().any(|p| p.issue == *i)) {
                ""
            } else {
                rel
            };
            (
                Some(LangAlt {
                    lang: self.lang.other(),
                    base: page_path(prefix, ""),
                }),
                rel.to_owned(),
            )
        } else {
            (self.external.cloned(), rel.to_owned())
        }
    }

    fn alternates(
        &self,
        issue: Option<&IssueRef>,
        canonical_path: &str,
    ) -> BTreeMap<String, String> {
        let mut alts =
            BTreeMap::from([(self.lang.hreflang().to_owned(), canonical_path.to_owned())]);
        let rel = issue.map_or_else(String::new, IssueRef::rel);
        let mut other_url: Option<String> = None;
        if let Some(prefix) = self.other_prefix {
            if issue.is_none_or(|i| self.other_pages.iter().any(|p| p.issue == *i)) {
                let target = page_path(prefix, &rel);
                alts.insert(self.lang.other().hreflang().into(), target.clone());
                other_url = Some(target);
            }
        } else if let Some(alt) = with_alt(self.external, &rel) {
            alts.insert(alt.lang.hreflang().into(), alt.base.clone());
            other_url = Some(alt.base);
        }
        if alts.len() > 1 {
            let x_default = if self.lang == self.default_lang {
                canonical_path.to_owned()
            } else {
                other_url.unwrap_or_else(|| canonical_path.to_owned())
            };
            alts.insert("x-default".into(), x_default);
        }
        alts
    }

    fn make_issue(
        &self,
        source: &SourcePage,
        route: &str,
        alias_only: bool,
        root_alias: bool,
    ) -> PagePlan {
        let issue = &source.issue;
        let (html_url, canonical_path) = (
            page_path(self.prefix, route),
            page_path(self.canonical, &issue.rel()),
        );
        let canonical = !alias_only && self.prefix == self.canonical;
        let (shell_alt, alt_rel) = if root_alias {
            (None, String::new())
        } else {
            self.alternate(Some(issue), route)
        };
        let relevant: Vec<_> = self
            .pages
            .iter()
            .filter(|p| p.issue.kind == issue.kind)
            .collect();
        let current = relevant.iter().position(|p| p.issue == *issue);
        let prev = current
            .and_then(|i| i.checked_sub(1))
            .and_then(|i| relevant.get(i));
        let next = current.and_then(|i| relevant.get(i + 1));
        let weekly = if issue.kind == "daily" {
            self.pages.iter().rev().find(|p| {
                p.issue.kind == "weekly"
                    && p.issue.start <= issue.start
                    && issue.start <= p.issue.end
            })
        } else {
            None
        };
        let nav_prefix = if root_alias {
            self.canonical
        } else {
            self.prefix
        };
        let link = |p: &&SourcePage| issue_link(nav_prefix, &p.issue);
        let nav = NavOptions {
            lang: self.lang,
            home: Some(LinkItem {
                label: String::new(),
                url: page_path(nav_prefix, ""),
            }),
            previous: prev.map(link),
            next: next.map(link),
            weekly: weekly.map(|p| issue_link(nav_prefix, &p.issue)),
            lang_alt: with_alt(shell_alt.as_ref(), &alt_rel),
            noindex: self.encrypt,
        };
        let geo = GeoPage {
            rel_html: format!("{}.html", html_url.trim_start_matches('/')),
            url_path: html_url.clone(),
            canonical_path: canonical_path.clone(),
            rel_md: format!("{}.md", html_url.trim_start_matches('/')),
            lang: self.lang,
            kind: issue.kind.clone(),
            label: issue.label.clone(),
            date_iso: issue.end.to_string(),
            is_canonical: canonical,
            alternates: self.alternates(Some(issue), &canonical_path),
            feed_path: self.feed.to_owned(),
            parsed: Some(source.parsed.clone()),
            ..GeoPage::default()
        };
        PagePlan {
            body: PageBody::Issue {
                source: Box::new(source.clone()),
                nav: Box::new(nav),
            },
            geo,
            lang: self.lang,
            shell_alt,
            alt_rel: if alt_rel.is_empty() {
                "index.html".into()
            } else {
                alt_rel
            },
        }
    }

    fn make_index(&self) -> PagePlan {
        let (shell_alt, _) = self.alternate(None, "");
        let issue_prefix = if self.encrypt {
            self.prefix
        } else {
            self.canonical
        };
        let archive: Vec<_> = self
            .pages
            .iter()
            .map(|p| {
                let mut seen = BTreeSet::new();
                let tags = p
                    .parsed
                    .top_tags
                    .iter()
                    .chain(p.parsed.items.iter().flat_map(|item| &item.tags))
                    .filter(|s| !s.is_empty() && seen.insert(s.as_str()))
                    .cloned()
                    .collect();
                ArchiveIssue {
                    date: p.issue.end,
                    weekly: p.issue.kind == "weekly",
                    href: page_path(issue_prefix, &p.issue.rel()),
                    title: p.parsed.title.clone(),
                    headline: p
                        .parsed
                        .must
                        .first()
                        .map(|m| m.title.clone())
                        .or_else(|| p.parsed.items.first().map(|i| i.title.clone()))
                        .unwrap_or_default(),
                    tags,
                    item_count: p.parsed.items_count,
                }
            })
            .collect();
        let folio_dek = if self.encrypt {
            String::new()
        } else {
            self.lang
                .choose(
                    "Curated bilingual daily and weekly frontier AI briefings from ~155 primary sources — arXiv, Hugging Face, GitHub, and research labs — covering models, papers, open-source engineering, compute, and safety.",
                    "双语每日与每周前沿 AI 简报：从 arXiv、Hugging Face、GitHub 与前沿实验室等约 155 个一手信源精选模型发布、学术论文、开源工程、算力与安全动态。",
                )
                .to_owned()
        };
        let mut html = render::render_archive_html(
            &archive,
            self.lang,
            &RenderOptions {
                lang_alt: shell_alt.clone(),
                folio_dek,
                ..RenderOptions::default()
            },
        );
        if self.encrypt {
            html = html.replacen(
                "</head>",
                "<!-- digest-meta:start --><meta name=\"robots\" content=\"noindex,nofollow\"><!-- digest-meta:end --></head>",
                1,
            );
        }
        let index_dir = page_path(self.prefix, "");
        let canonical = page_path(self.canonical, "");
        let latest_date = self
            .pages
            .iter()
            .map(|p| p.issue.end)
            .max()
            .map(|d| d.to_string())
            .unwrap_or_default();
        let geo = GeoPage {
            rel_html: page_path(self.prefix, "index.html")
                .trim_start_matches('/')
                .into(),
            rel_md: page_path(self.prefix, "index.md")
                .trim_start_matches('/')
                .into(),
            url_path: index_dir,
            canonical_path: canonical.clone(),
            lang: self.lang,
            page_type: PageType::Index,
            date_iso: latest_date,
            alternates: self.alternates(None, &canonical),
            feed_path: self.feed.to_owned(),
            is_canonical: self.prefix == self.canonical,
            ..GeoPage::default()
        };
        PagePlan {
            body: PageBody::Index { html },
            geo,
            lang: self.lang,
            shell_alt,
            alt_rel: "index.html".into(),
        }
    }

    pub fn aliases(&self, plans: &mut Plans, root: bool) {
        let daily = self.pages.iter().rev().find(|p| p.issue.kind == "daily");
        let weekly = self.pages.iter().rev().find(|p| p.issue.kind == "weekly");
        for (route, page) in [
            ("daily/latest", daily),
            ("weekly/latest", weekly),
            ("latest", daily.or(weekly)),
        ] {
            if let Some(page) = page {
                let page = self.make_issue(page, route, true, root);
                plans.pages.insert(PathBuf::from(&page.geo.rel_html), page);
            }
        }
    }

    pub fn add(&self, plans: &mut Plans) {
        plans.prefixes.push(self.prefix.into());
        let index = self.make_index();
        plans
            .pages
            .insert(PathBuf::from(&index.geo.rel_html), index);
        for source in self.pages {
            let page = self.make_issue(source, &source.issue.rel(), false, false);
            plans.pages.insert(PathBuf::from(&page.geo.rel_html), page);
        }
        self.aliases(plans, false);
    }
}

pub(super) fn site_plans(
    ctx: &SiteContext,
    prev_sources: &BTreeMap<String, CachedSourceIr>,
) -> Result<Plans> {
    let cfg = &ctx.config;
    let mut next_sources = BTreeMap::new();
    let primary = source_pages_cached(
        &ctx.paths.sources,
        ctx.lang,
        "",
        prev_sources,
        &mut next_sources,
    )?;
    let en = if ctx.lang == Lang::ZhCn {
        source_pages_cached(
            &ctx.paths.sources.join("en"),
            Lang::En,
            "en/",
            prev_sources,
            &mut next_sources,
        )?
    } else {
        Vec::new()
    };
    let symmetric = !en.is_empty();
    let prefix = url_prefix(&[&cfg.slug]);
    let zh_prefix = url_prefix(&[&cfg.slug, "zh"]);
    let en_prefix = url_prefix(&[&cfg.slug, "en"]);
    let common = Edition {
        lang: ctx.lang,
        default_lang: ctx.lang,
        prefix: &prefix,
        canonical: if symmetric { &zh_prefix } else { &prefix },
        pages: &primary,
        other_prefix: symmetric.then_some(en_prefix.as_str()),
        other_pages: &en,
        external: cfg.lang_alt.as_ref(),
        feed: if symmetric {
            "/zh/feed.xml"
        } else {
            "/feed.xml"
        },
        encrypt: cfg.encrypt,
    };
    let en_edition = |prefix, other| Edition {
        lang: Lang::En,
        default_lang: ctx.lang,
        prefix,
        canonical: &en_prefix,
        pages: &en,
        other_prefix: Some(other),
        other_pages: &primary,
        external: None,
        feed: "/en/feed.xml",
        encrypt: cfg.encrypt,
    };
    let mut plans = Plans {
        symmetric,
        next_sources,
        ..Plans::default()
    };
    common.add(&mut plans);
    if symmetric {
        Edition {
            prefix: &zh_prefix,
            ..common
        }
        .add(&mut plans);
        en_edition(&en_prefix, &zh_prefix).add(&mut plans);
    }
    if cfg.root_latest && !prefix.is_empty() {
        plans.public_root_aliases.push(String::new());
        Edition {
            prefix: "",
            ..common
        }
        .aliases(&mut plans, true);
        if symmetric {
            plans
                .public_root_aliases
                .extend(["/zh".into(), "/en".into()]);
            Edition {
                prefix: "/zh",
                ..common
            }
            .aliases(&mut plans, true);
            en_edition("/en", "/zh").aliases(&mut plans, true);
        }
    }
    Ok(plans)
}

fn assets_fingerprint() -> &'static str {
    static FP: LazyLock<String> = LazyLock::new(|| {
        let mut h = Sha256::new();
        for piece in [
            assets::BOOT_JS.as_bytes(),
            assets::READER_JS.as_bytes(),
            assets::INDEX_JS.as_bytes(),
            assets::UNLOCK_JS.as_bytes(),
            assets::LOCK_JS.as_bytes(),
            assets::WORKER_JS.as_bytes(),
            assets::READER_CSS.as_bytes(),
            assets::INDEX_CSS.as_bytes(),
            assets::UNLOCK_CSS.as_bytes(),
            assets::NOT_FOUND_CSS.as_bytes(),
            assets::FAVICON_SVG.as_bytes(),
            assets::OG_CARD_PNG,
            assets::THEME_DARK_BG.as_bytes(),
            assets::THEME_LIGHT_BG.as_bytes(),
        ] {
            h.update((piece.len() as u64).to_le_bytes());
            h.update(piece);
        }
        hex::encode(h.finalize())
    });
    FP.as_str()
}

fn hash_field(h: &mut Sha256, tag: &[u8], val: &[u8]) {
    h.update(tag);
    h.update([0]);
    h.update((val.len() as u64).to_le_bytes());
    h.update(val);
}

fn hash_opt(h: &mut Sha256, tag: &[u8], val: Option<&[u8]>) {
    match val {
        Some(v) => {
            hash_field(h, tag, &[1]);
            hash_field(h, tag, v);
        }
        None => hash_field(h, tag, &[0]),
    }
}

fn hash_geo_identity(h: &mut Sha256, geo: &GeoPage) {
    hash_field(h, b"url", geo.url_path.as_bytes());
    hash_field(h, b"canon", geo.canonical_path.as_bytes());
    hash_field(h, b"rel_md", geo.rel_md.as_bytes());
    hash_field(h, b"lang", geo.lang.as_str().as_bytes());
    hash_field(h, b"kind", geo.kind.as_bytes());
    hash_field(h, b"label", geo.label.as_bytes());
    hash_field(h, b"date", geo.date_iso.as_bytes());
    hash_field(h, b"is_canon", &[u8::from(geo.is_canonical)]);
    hash_field(h, b"feed", geo.feed_path.as_bytes());
    let alts = serde_json::to_vec(&geo.alternates).expect("serialize geo alternates");
    hash_field(h, b"alts", &alts);
}

pub(super) fn global_page_dep_key(
    cfg: &SiteConfig,
    origin: &str,
    search: bool,
    key_and_salt: Option<(&[u8; crypto::KEY_LEN], &[u8])>,
    legacy_template: Option<&str>,
    demo_password: Option<&str>,
) -> String {
    let mut h = Sha256::new();
    hash_field(&mut h, b"schema", &IR_SCHEMA_VERSION.to_le_bytes());
    hash_field(&mut h, b"assets", assets_fingerprint().as_bytes());
    hash_field(&mut h, b"encrypt", &[u8::from(cfg.encrypt)]);
    hash_field(&mut h, b"slug", cfg.slug.as_bytes());
    hash_field(&mut h, b"origin", origin.as_bytes());
    hash_field(&mut h, b"search", &[u8::from(search)]);
    hash_field(&mut h, b"lang", cfg.lang.as_str().as_bytes());
    let alt_str = cfg
        .lang_alt
        .as_ref()
        .map(|alt| format!("{}:{}", alt.lang, alt.base));
    hash_opt(&mut h, b"lang_alt", alt_str.as_deref().map(str::as_bytes));
    match key_and_salt {
        Some((key, salt)) => {
            hash_field(&mut h, b"has_cred", &[1]);
            hash_field(&mut h, b"key_hash", &Sha256::digest(key));
            hash_field(&mut h, b"salt_hash", &Sha256::digest(salt));
        }
        None => hash_field(&mut h, b"has_cred", &[0]),
    }
    hash_opt(&mut h, b"template", legacy_template.map(str::as_bytes));
    hash_opt(&mut h, b"demo_pw", demo_password.map(str::as_bytes));
    hex::encode(h.finalize())
}

pub(super) fn page_dep_key(
    global_key: &str,
    page: &PagePlan,
    index_canonicals_fp: Option<&str>,
) -> String {
    let mut h = Sha256::new();
    hash_field(&mut h, b"global", global_key.as_bytes());
    match &page.body {
        PageBody::Issue { source, nav } => {
            hash_field(&mut h, b"kind_body", b"issue");
            hash_field(&mut h, b"src", source.raw_sha256.as_bytes());
            let nav_json = serde_json::to_vec(nav).expect("serialize nav options");
            hash_field(&mut h, b"nav", &nav_json);
        }
        PageBody::Index { html } => {
            hash_field(&mut h, b"kind_body", b"index");
            hash_field(&mut h, b"index_html_sha", &Sha256::digest(html.as_bytes()));
            hash_opt(
                &mut h,
                b"canonicals_fp",
                index_canonicals_fp.map(str::as_bytes),
            );
        }
    }
    hash_field(&mut h, b"rel_html", page.geo.rel_html.as_bytes());
    hash_geo_identity(&mut h, &page.geo);
    hash_field(&mut h, b"alt_rel", page.alt_rel.as_bytes());
    let shell_alt_json = serde_json::to_vec(&page.shell_alt).expect("serialize shell_alt");
    hash_field(&mut h, b"shell_alt", &shell_alt_json);
    hex::encode(h.finalize())
}

pub(super) fn md_dep_key(origin: &str, search: bool, page: &PagePlan) -> Option<String> {
    let src_sha = page.raw_source_sha256()?;
    let mut h = Sha256::new();
    hash_field(&mut h, b"schema", &IR_SCHEMA_VERSION.to_le_bytes());
    hash_field(&mut h, b"origin", origin.as_bytes());
    hash_field(&mut h, b"search", &[u8::from(search)]);
    hash_field(&mut h, b"src", src_sha.as_bytes());
    hash_geo_identity(&mut h, &page.geo);
    Some(hex::encode(h.finalize()))
}

pub(super) fn set_redirects_staged(plans: &Plans, file: &Path, removed: &[String]) -> Result<()> {
    let mut rules = String::new();
    if let Some(root) = &plans.redirect_root {
        writeln!(rules, "/ {root} 302")?;
    }
    let mut seen = BTreeSet::new();
    for line in removed {
        if let Ok(issue) = IssueRef::parse(line) {
            for prefix in &plans.prefixes {
                let from = page_path(prefix, &issue.rel());
                let relative = PathBuf::from(format!("{}.html", from.trim_start_matches('/')));
                if plans.pages.contains_key(&relative) || !seen.insert(from.clone()) {
                    continue;
                }
                writeln!(rules, "{from} {prefix}/ 302\n{from}.html {prefix}/ 302")?;
            }
        }
    }
    if !rules.is_empty() {
        stage_write_text(file, &rules)?;
    }
    Ok(())
}

pub(super) fn cache_headers(plans: &Plans) -> Result<String> {
    let mut out = String::from(
        "/favicon.svg\n  ! Vary\n  Cache-Control: public, max-age=86400\n/assets/*\n  ! Vary\n  Cache-Control: public, max-age=31536000, immutable\n",
    );
    let full: BTreeSet<_> = plans.prefixes.iter().collect();
    for prefix in plans.prefixes.iter().chain(&plans.public_root_aliases) {
        if full.contains(prefix) {
            writeln!(
                out,
                "{prefix}/\n  Cache-Control: public, max-age=60, s-maxage=600, stale-while-revalidate=86400"
            )?;
            for kind in ["daily", "weekly"] {
                writeln!(
                    out,
                    "{prefix}/{kind}/*\n  Cache-Control: public, max-age=300, s-maxage=600, stale-while-revalidate=86400"
                )?;
            }
        }
        for alias in ["latest", "daily/latest", "weekly/latest"] {
            for tail in ["", "/"] {
                writeln!(
                    out,
                    "{prefix}/{alias}{tail}\n  ! Cache-Control\n  Cache-Control: no-store"
                )?;
            }
        }
    }
    Ok(out)
}

pub(super) fn strict_existing_artifacts(ctx: &SiteContext) -> Result<()> {
    let (paths, cfg) = (&ctx.paths, &ctx.config);
    crypto::privacy_scan(&paths.site, &paths.plain, &paths.public)?;
    let control = paths.public.join("404.html");
    if control.is_file() {
        let expected = paths.plain.join("404.html");
        ensure!(
            expected.is_file() && fs::read(expected)? == fs::read(control)?,
            "published 404 differs from plaintext"
        );
    }
    let template =
        read_if_present(&paths.site.join("password_template.html"))?.map(|s| clean_template(&s));
    let plans = site_plans(ctx, &BTreeMap::new())?;
    if cfg.encrypt {
        for p in files_under(&paths.public)? {
            let rel = p.strip_prefix(&paths.public)?;
            let static_file = matches!(
                rel.to_str(),
                Some("favicon.svg" | "404.html" | "robots.txt" | "_headers" | "_redirects")
            );
            ensure!(
                static_file
                    || p.extension().is_some_and(|e| e == "html")
                        && !rel.starts_with(".well-known"),
                "unexpected public file in encrypted site"
            );
        }
        ensure!(
            fs::read_to_string(paths.public.join("robots.txt"))? == "User-agent: *\nDisallow: /\n",
            "encrypted site robots policy is missing"
        );
        crypto::assert_public_is_encrypted_with(&paths.plain, &paths.public, &cfg.slug, |rel| {
            let p = plans.pages.get(rel).with_context(|| {
                format!("unexpected or stale encrypted page: {}", rel.display())
            })?;
            Ok(unlock_opts_for(p, None, template.as_deref()))
        })?;
    } else {
        crypto::assert_public_matches_plain(&paths.plain, &paths.public)?;
        if !cfg.indexnow_key.is_empty() {
            let key_path = paths.public.join(format!("{}.txt", cfg.indexnow_key));
            ensure!(
                fs::read_to_string(&key_path).ok().as_deref() == Some(cfg.indexnow_key.as_str()),
                "prepared public bundle is missing matching INDEXNOW_KEY verification file"
            );
        }
    }
    let allowed = trusted_scripts(template.as_deref(), None, &plans)?;
    let expected =
        crypto::expected_security_headers(&paths.public, &paths.plain, !cfg.encrypt, &allowed)?;
    let expected_csp = &expected["Content-Security-Policy"];
    let raw_headers = fs::read_to_string(paths.public.join("_headers"))?;
    let mut route = "";
    let mut seen_global = BTreeSet::new();
    for line in raw_headers.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if crypto::is_header_route_line(line) {
            route = trimmed;
        } else if trimmed.starts_with('!') {
            crypto::validate_header_removal(route, trimmed, cfg.encrypt)?;
        } else if let Some((key, _)) = trimmed.split_once(':') {
            let key = key.trim();
            if route != "/*" && is_protected_security_header(key, cfg.encrypt) {
                bail!("route-level security header override is forbidden: {key}");
            }
            let low = key.to_ascii_lowercase();
            if route == "/*"
                && (expected.keys().any(|k| k.eq_ignore_ascii_case(key))
                    || is_protected_security_header(key, cfg.encrypt)
                    || low == "x-robots-tag")
            {
                ensure!(
                    seen_global.insert(low),
                    "duplicate global security header: {key}"
                );
            }
        }
    }
    let (headers, _) = geo::parse_headers(&raw_headers);
    let header_value = |name: &str| {
        headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    };
    let policy = header_value("Content-Security-Policy")
        .context("missing finalized Content-Security-Policy")?;
    crypto::assert_csp_policy_matches(policy, expected_csp)?;
    for (key, want) in &expected {
        if key != "Content-Security-Policy" {
            ensure!(
                header_value(key) == Some(want.as_str()),
                "missing or modified finalized header: {key}"
            );
        }
    }
    if !cfg.encrypt {
        ensure!(
            header_value("X-Robots-Tag").is_none(),
            "public site unexpectedly sets global X-Robots-Tag"
        );
    }
    let (worker, routes) = (
        paths.public.join("_worker.js"),
        paths.public.join("_routes.json"),
    );
    if geo::worker_enabled(cfg) {
        let worker_cfg = geo::public_worker_config(&paths.public, cfg)?;
        let worker_csp = worker_cfg
            .global_headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("Content-Security-Policy"))
            .map(|(_, v)| v.as_str())
            .context("Worker globalHeaders is missing Content-Security-Policy")?;
        crypto::assert_csp_policy_matches(worker_csp, expected_csp)?;
        ensure!(
            fs::read_to_string(&worker)? == geo::render_pages_worker(&worker_cfg)?
                && fs::read_to_string(&routes)?
                    == geo::render_pages_routes_with_indexnow(
                        Some(cfg.indexnow_key.as_str()).filter(|k| !k.is_empty()),
                    ),
            "prepared Worker does not match the finalized headers and redirects"
        );
    } else {
        ensure!(
            !worker.try_exists()? && !routes.try_exists()?,
            "unexpected Worker artifacts"
        );
    }
    Ok(())
}
