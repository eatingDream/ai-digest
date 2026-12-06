pub mod build;
pub mod deploy;
pub mod plan;
pub mod source;

pub use deploy::{deploy_via_pages_api, pages_asset_key};
pub use source::{discover_english_md, parse_weekly_label};

use std::{
    collections::{BTreeMap, BTreeSet},
    env,
    fmt::Write as _,
    fs,
    io::{self, Write as _},
    path::{Path, PathBuf},
};

use anyhow::{bail, ensure, Context, Result};
use chrono::{DateTime, Datelike, Utc};
use clap::Args;
use rand::{rngs::OsRng, seq::SliceRandom, RngCore};

use crate::{
    crypto, geo,
    i18n::{self, Lang},
    model::{
        atomic_write_bytes, atomic_write_text, load_build_state, sha256_hex, validate_slug,
        DigestBuildState, DigestPaths, FileLock, SiteConfig, SiteContext,
    },
    parser::parse_digest_html_with_lang,
    render::{self, RenderOptions},
    verify,
};
use build::{
    build_artifacts, install_outputs, ArtifactStage, BuildOptions, Credentials, FileChanges,
    RotationRollback,
};
use deploy::{
    deploy, deploy_preconditions, submit_indexnow, token, verify_live, INDEXNOW_MAX_URLS,
};
use plan::{page_path, site_plans, strict_existing_artifacts, url_prefix, Edition, Plans};
use source::{
    legacy_html_path, read_if_present, read_md, read_removed, render_issue_inputs, resolve_input,
    save_source, source_path, source_refs, update_removed, IssueRef, SourcePage,
};

const DEMO_DAILY: &str = "2026-01-15";
const DEMO_WEEKLY: &str = "2026-01-12_01-18";

#[derive(Args, Debug)]
pub struct PublishArgs {
    #[arg(value_name = "HTML", requires_all = ["kind", "date_label"])]
    pub html: Option<PathBuf>,
    #[arg(value_parser = ["daily", "weekly"], requires = "html")]
    pub kind: Option<String>,
    #[arg(requires = "html")]
    pub date_label: Option<String>,
    #[arg(long, help = "Create site/CONFIG and print the initial settings")]
    pub init: bool,
    #[arg(
        long,
        requires = "init",
        help = "Initialize an encrypted site with a random slug"
    )]
    pub encrypt: bool,
    #[arg(long, conflicts_with_all = ["init", "remove", "deploy_only", "demo", "html", "rerender_all", "rotate_password"], value_name = "KIND/LABEL")]
    pub issue: Option<String>,
    #[arg(long, requires = "issue")]
    pub md: Option<PathBuf>,
    #[arg(
        long,
        requires = "md",
        help = "English companion Markdown for the issue"
    )]
    pub md_en: Option<PathBuf>,
    #[arg(long, conflicts_with_all = ["init", "deploy_only", "demo", "html", "rerender_all", "rotate_password"], value_name = "KIND/LABEL")]
    pub remove: Option<String>,
    #[arg(long)]
    pub rebuild: bool,
    #[arg(long)]
    pub rerender_all: bool,
    #[arg(long, conflicts_with_all = ["html", "rebuild", "rerender_all", "rotate_password", "init", "demo"])]
    pub deploy_only: bool,
    #[arg(
        long,
        alias = "dry-run",
        help = "Prepare the site without deploying it"
    )]
    pub prepare_only: bool,
    #[arg(long, help = "Replace the password and salt and re-encrypt the site")]
    pub rotate_password: bool,
    #[arg(long, help = "Skip local and deployed byte-for-byte verification")]
    pub no_verify: bool,
    #[arg(
        long,
        help = "Verify external URLs in --md via live HTTP checks before publishing"
    )]
    pub verify_urls: bool,
    #[arg(long, help = "Also write incremental progress to stderr")]
    pub verbose: bool,
    #[arg(long, conflicts_with_all = ["init", "html", "rebuild", "rerender_all", "rotate_password"], help = "Build an offline example site")]
    pub demo: bool,
    #[arg(long, requires = "demo", default_value = "dist")]
    pub out: PathBuf,
    #[arg(long, requires = "demo")]
    pub examples: Option<PathBuf>,
    #[arg(
        long,
        global = true,
        help = "Output language (en, zh-CN, or all for a demo)"
    )]
    pub lang: Option<String>,
}

#[derive(Debug, thiserror::Error)]
#[error("no Cloudflare API token; the site was prepared without deploying")]
pub struct MissingToken;

#[derive(Debug, thiserror::Error)]
#[error("select a publish mode or supply HTML, kind, and date label")]
pub struct MissingMode;

pub(super) struct Trace {
    pub file: Option<fs::File>,
    pub verbose: bool,
}

impl Trace {
    pub fn line(&mut self, message: impl AsRef<str>) -> Result<()> {
        let message = message.as_ref();
        if let Some(file) = &mut self.file {
            writeln!(file, "{message}")?;
        }
        if self.file.is_none() || self.verbose {
            eprintln!("{message}");
        }
        Ok(())
    }

    pub fn detail(&mut self, message: impl AsRef<str>) -> Result<()> {
        if self.file.is_some() || self.verbose {
            self.line(message)?;
        }
        Ok(())
    }
}

pub fn load_config(path: &Path, lang: Option<&str>) -> Result<SiteConfig> {
    SiteConfig::load(path, lang)
}

fn valid_config_value(s: &str) -> bool {
    !s.contains(['\n', '\r'])
}

/// The caller holds the site lock while initializing its configuration.
pub fn init_config(paths: &DigestPaths, lang: Option<&str>, encrypt: bool) -> Result<SiteConfig> {
    if paths.config.try_exists()? {
        let cfg = load_config(&paths.config, lang)?;
        if encrypt {
            ensure!(
                cfg.encrypt,
                "existing site/CONFIG or DIGEST_ENCRYPT resolves to ENCRYPT=0, conflicting with --init --encrypt"
            );
        }
        return Ok(cfg);
    }
    if !encrypt && env::var("SITE_SLUG").is_ok_and(|s| !s.trim().is_empty()) {
        return load_config(&paths.config, lang);
    }
    let mut cfg = load_config(&paths.config, lang)?;
    if encrypt {
        if env::var("DIGEST_ENCRYPT").is_ok_and(|v| !v.trim().is_empty()) {
            ensure!(
                cfg.encrypt,
                "DIGEST_ENCRYPT=0 conflicts with --init --encrypt"
            );
        }
        cfg.encrypt = true;
        if cfg.slug.is_empty() {
            const ALPHABET: &[u8] = b"abcdefghijkmnopqrstuvwxyz23456789";
            cfg.slug = (0..22)
                .map(|_| char::from(*ALPHABET.choose(&mut OsRng).expect("nonempty slug alphabet")))
                .collect();
        }
    }
    let data = [
        ("PLATFORM", cfg.platform.as_str()),
        ("PROJECT", &cfg.project),
        ("ACCOUNT_ID", &cfg.account_id),
        ("ZONE_ID", &cfg.zone_id),
        ("DOMAIN", &cfg.domain),
        ("SLUG", &cfg.slug),
        ("ENCRYPT", if cfg.encrypt { "1" } else { "0" }),
        ("LANG", cfg.lang.as_str()),
    ];
    let mut text = String::new();
    for (key, val) in data {
        ensure!(valid_config_value(val), "invalid config value for {key}");
        writeln!(text, "{key}={val}")?;
    }
    atomic_write_text(&paths.config, &text)?;
    let effective = load_config(&paths.config, lang)?;
    if encrypt {
        ensure!(
            effective.encrypt,
            "initialized configuration did not resolve to ENCRYPT=1"
        );
    }
    Ok(effective)
}

fn rerender_sources(ctx: &SiteContext, log: &mut Trace, changes: &mut FileChanges) -> Result<()> {
    for lang in [ctx.lang, Lang::En] {
        let english = lang == Lang::En && ctx.lang == Lang::ZhCn;
        let base = if english {
            ctx.paths.sources.join("en")
        } else {
            ctx.paths.sources.clone()
        };
        let opts = RenderOptions::default();
        for (issue, _) in source_refs(&base)? {
            let mut md = ctx.root.join(issue.md_name());
            if english {
                let stem = md.file_stem().unwrap().to_string_lossy();
                md.set_file_name(format!("{stem}.en.md"));
            }
            if !md.is_file() {
                log.line(format!("skipped {}: no markdown", issue.rel()))?;
                continue;
            }
            let digest = read_md(&md, lang, issue.start.year())?;
            let html = render::render_digest_html(&digest, lang, &opts);
            changes.remember(&source_path(&ctx.paths, &issue, english))?;
            changes.remember(&legacy_html_path(&ctx.paths, &issue, english))?;
            save_source(&ctx.paths, &issue, english, &html)?;
            atomic_write_text(&legacy_html_path(&ctx.paths, &issue, english), &html)?;
            log.line(format!("re-rendered {} ({lang})", issue.rel()))?;
        }
        if ctx.lang == Lang::En {
            break;
        }
    }
    Ok(())
}

fn remove_issue(
    ctx: &SiteContext,
    issue: &IssueRef,
    stamp: &str,
    changes: &mut FileChanges,
) -> Result<PathBuf> {
    let paths = &ctx.paths;
    let mut files = vec![
        (
            source_path(paths, issue, false),
            format!("source-{}.html", issue.label),
            true,
        ),
        (
            source_path(paths, issue, true),
            format!("source-en-{}.html", issue.label),
            true,
        ),
        (
            legacy_html_path(paths, issue, false),
            format!("{}.html", issue.name()),
            true,
        ),
        (
            legacy_html_path(paths, issue, true),
            format!("{}.en.html", issue.name()),
            true,
        ),
    ];
    ensure!(
        files.iter().any(|(p, _, _)| p.is_file()),
        "{} not found in site/sources or html",
        issue.rel()
    );
    let base = paths.public.join(&ctx.config.slug);
    for lang in ["", "zh", "en"] {
        let rel = Path::new(lang).join(issue.file());
        files.push((
            base.join(&rel),
            format!("published-{}", rel.to_string_lossy().replace('/', "-")),
            false,
        ));
    }
    fs::create_dir_all(&paths.removed_backup)?;
    let mut dir = paths
        .removed_backup
        .join(format!("{}-{stamp}", issue.name()));
    for i in 2.. {
        match fs::create_dir(&dir) {
            Ok(()) => break,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                dir = paths
                    .removed_backup
                    .join(format!("{}-{stamp}-{i}", issue.name()))
            }
            Err(e) => return Err(e.into()),
        }
    }
    let mut moved = Vec::new();
    for (path, name, remove) in files {
        if path.is_file() {
            atomic_write_bytes(&dir.join(name), &fs::read(&path)?)?;
            if remove {
                moved.push(path);
            }
        }
    }
    for path in moved {
        changes.remember(&path)?;
        fs::remove_file(path)?;
    }
    changes.remember(&paths.removed_paths)?;
    update_removed(&paths.removed_paths, issue, true)?;
    Ok(dir)
}

pub fn build_demo(
    out: &Path,
    examples: &Path,
    languages: &[Lang],
    password: Option<&str>,
    config: &SiteConfig,
    verify_pages: bool,
) -> Result<usize> {
    let password = password.filter(|s| !s.is_empty());
    ensure!(
        password.is_none_or(|pw| pw.chars().count() >= 4),
        "DIGEST_DEMO_PASSWORD must have at least four characters"
    );
    ensure!(
        !languages.is_empty() && languages.iter().collect::<BTreeSet<_>>().len() == languages.len(),
        "invalid demo languages"
    );
    let multi = languages.len() > 1;
    let slug = if multi {
        ""
    } else if config.slug.is_empty() {
        "demo"
    } else {
        &config.slug
    };
    if slug != "demo" {
        validate_slug(slug)?;
    }
    let encrypted = password.is_some();
    let cfg = SiteConfig {
        slug: slug.into(),
        encrypt: encrypted,
        lang: languages[0],
        lang_alt: None,
        root_latest: false,
        ..config.clone()
    };
    let mut editions = BTreeMap::new();
    for &lang in languages {
        let mut pages = Vec::new();
        for (kind, label, stem) in [
            ("daily", DEMO_DAILY, "sample-digest"),
            ("weekly", DEMO_WEEKLY, "sample-weekly"),
        ] {
            let issue = IssueRef::parse(&format!("{kind}/{label}"))?;
            let path = examples.join(format!("{stem}.{lang}.md"));
            let markdown = read_md(&path, lang, issue.start.year())?;
            let html = render::render_digest_html(&markdown, lang, &RenderOptions::default());
            let raw_sha256 = sha256_hex(html.as_bytes());
            let parsed = parse_digest_html_with_lang(&html, Some(lang))?;
            pages.push(SourcePage {
                issue,
                source_file: None,
                raw_sha256,
                html: Some(html),
                parsed,
            });
        }
        pages.sort_by_key(|p| p.issue.end);
        editions.insert(lang, pages);
    }
    let mut plans = Plans::default();
    for &lang in languages {
        let prefix = url_prefix(&[if multi { lang.as_str() } else { slug }]);
        let other = url_prefix(&[lang.other().as_str()]);
        Edition {
            lang,
            default_lang: languages[0],
            prefix: &prefix,
            canonical: &prefix,
            pages: &editions[&lang],
            other_prefix: multi.then_some(other.as_str()),
            other_pages: editions.get(&lang.other()).map_or(&[], Vec::as_slice),
            external: None,
            feed: "/feed.xml",
            encrypt: encrypted,
        }
        .add(&mut plans);
    }
    plans.redirect_root = plans.prefixes.first().map(|p| page_path(p, ""));
    let out = std::path::absolute(out)?;
    let canonical_out = if out.exists() {
        out.canonicalize()?
    } else {
        out.clone()
    };
    let example_path = examples.canonicalize()?;
    ensure!(
        !example_path.starts_with(&canonical_out),
        "demo output would replace the examples directory"
    );
    let out_parent = out
        .parent()
        .context("demo output requires a parent directory")?;
    if out.exists() {
        ensure!(
            fs::symlink_metadata(&out)?.file_type().is_dir(),
            "demo output must be a directory"
        );
    }
    fs::create_dir_all(out_parent)?;
    let work = tempfile::Builder::new()
        .prefix(".digest-demo-")
        .tempdir_in(out_parent)?;
    let dest = DigestPaths::at(work.path(), chrono_tz::UTC);
    let stage = ArtifactStage::new(&dest)?;
    let credentials = password.map(|pw| {
        let mut salt = vec![0; crypto::SALT_LEN];
        OsRng.fill_bytes(&mut salt);
        Credentials {
            password: pw.into(),
            salt,
        }
    });
    let mut log = Trace {
        file: None,
        verbose: false,
    };
    let empty_state = DigestBuildState::default();
    build_artifacts(
        &stage,
        &mut plans,
        &empty_state,
        &BuildOptions {
            config: &cfg,
            credentials: credentials.as_ref(),
            demo_password: password,
            verify: verify_pages,
            now: Utc::now(),
            removed: &[],
            legacy_template: None,
        },
        &mut log,
    )?;
    install_outputs(&[(&stage.paths.public, &out)], work.path())?;
    Ok(plans.pages.len())
}

pub async fn run(args: &PublishArgs, code_root: &Path, paths: DigestPaths) -> Result<()> {
    if args.demo {
        let languages = match args.lang.as_deref() {
            None | Some("all") => vec![Lang::En, Lang::ZhCn],
            Some(lang) => vec![i18n::normalize_lang(lang)?],
        };
        let cfg = SiteConfig::parse("", Some(languages[0].as_str()), |name| match name {
            "SITE_DOMAIN"
            | "DIGEST_GEO_AI_TRAIN"
            | "DIGEST_CONTENT_SIGNAL"
            | "DIGEST_GEO_WORKER"
            | "DIGEST_GEO_SEARCH" => env::var(name).ok(),
            "SITE_SLUG" if languages.len() == 1 => env::var(name).ok(),
            _ => None,
        })?;
        let examples = args
            .examples
            .clone()
            .unwrap_or_else(|| code_root.join("examples"));
        let pass = env::var("DIGEST_DEMO_PASSWORD").ok();
        let count = build_demo(
            &args.out,
            &examples,
            &languages,
            pass.as_deref(),
            &cfg,
            !args.no_verify,
        )?;
        println!(
            "demo site: {} issue(s), {count} pages → {}",
            languages.len() * 2,
            args.out.display()
        );
        return Ok(());
    }
    if !(args.init
        || args.issue.is_some()
        || args.remove.is_some()
        || args.html.is_some()
        || args.rebuild
        || args.deploy_only
        || args.rerender_all
        || args.rotate_password)
    {
        return Err(MissingMode.into());
    }
    let _lock = FileLock::acquire(&paths.publish_lock)?;
    if let Some(lang) = args.lang.as_deref() {
        i18n::normalize_lang(lang)?;
    }
    if args.init {
        let cfg = init_config(&paths, args.lang.as_deref(), args.encrypt)?;
        println!("SLUG={}\nENCRYPT={}", cfg.slug, u8::from(cfg.encrypt));
        return Ok(());
    }
    let now = Utc::now();
    let stamp = now
        .with_timezone(&paths.timezone)
        .format("%Y%m%d-%H%M%S")
        .to_string();
    let action = if args.remove.is_some() {
        Some("remove")
    } else if args.issue.is_some() {
        Some("issue")
    } else {
        None
    };
    let mut log_path =
        action.map(|action| paths.logs.join(format!("publish-{stamp}-{action}.log")));
    let log_file = if let Some(path) = &mut log_path {
        fs::create_dir_all(&paths.logs)?;
        let mut suffix = 2;
        loop {
            match fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&*path)
            {
                Ok(file) => break Some(file),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                    *path = paths
                        .logs
                        .join(format!("publish-{stamp}-{}-{suffix}.log", action.unwrap()));
                    suffix += 1;
                }
                Err(e) => return Err(e.into()),
            }
        }
    } else {
        None
    };
    let mut trace = Trace {
        file: log_file,
        verbose: args.verbose,
    };
    let result = run_site(args, paths, now, &stamp, &mut trace).await;
    if let Some(action) = action {
        let log = log_path.as_ref().unwrap().display();
        match result {
            Ok(lines) => {
                println!("OK {}\nlog: {log}", lines.join("\n"));
                Ok(())
            }
            Err(error) => {
                trace.line(format!("ERROR {action}: {error:#}"))?;
                println!("ERROR {action}: {error:#}\nlog: {log}");
                Err(error)
            }
        }
    } else {
        for line in result? {
            println!("{line}");
        }
        Ok(())
    }
}

async fn run_site(
    args: &PublishArgs,
    paths: DigestPaths,
    now: DateTime<Utc>,
    stamp: &str,
    log: &mut Trace,
) -> Result<Vec<String>> {
    let config = if args.deploy_only {
        load_config(&paths.config, args.lang.as_deref())?
    } else {
        init_config(&paths, args.lang.as_deref(), false)?
    };
    let ctx = SiteContext::new(paths, config);
    let cfg = &ctx.config;
    ensure!(
        !args.rotate_password || cfg.encrypt,
        "--rotate-password requires ENCRYPT=1"
    );
    let rotating = args.rotate_password;
    let prechecked_token = if rotating && !args.prepare_only {
        match token()? {
            Some(token) => {
                deploy_preconditions(cfg)?;
                Some(token)
            }
            None => return Err(MissingToken.into()),
        }
    } else {
        None
    };
    let mut changes = FileChanges::default();
    let mut details = Vec::new();
    let mut requested_issue = None;
    if let Some(reference) = &args.remove {
        let issue = IssueRef::parse(reference)?;
        let backup = remove_issue(&ctx, &issue, stamp, &mut changes)?;
        log.line(format!("removed {} and backed it up", issue.rel()))?;
        details.push(format!(
            "removed: {} (backup: {})",
            issue.rel(),
            backup.display()
        ));
        requested_issue = Some(issue);
    }
    if let Some(reference) = &args.issue {
        let issue = IssueRef::parse(reference)?;
        let primary_html = legacy_html_path(&ctx.paths, &issue, false);
        let english_html = legacy_html_path(&ctx.paths, &issue, true);
        let (primary, english, count) = if let Some(md) = &args.md {
            let md = resolve_input(&ctx.root, md);
            let explicit = args
                .md_en
                .as_deref()
                .map(|path| resolve_input(&ctx.root, path));
            let en = discover_english_md(&md, explicit.as_deref(), ctx.lang)?;
            let (primary, english, count) = render_issue_inputs(
                &issue,
                &md,
                en.as_deref(),
                ctx.lang,
                &ctx.paths.runs,
                args.verify_urls,
            )
            .await?;
            changes.remember(&primary_html)?;
            atomic_write_text(&primary_html, &primary)?;
            if let Some(html) = &english {
                changes.remember(&english_html)?;
                atomic_write_text(&english_html, html)?;
            }
            (primary, english, Some(count))
        } else {
            let html = read_if_present(&primary_html)?
                .context("no --md given and rendered issue HTML does not exist")?;
            let en = if ctx.lang == Lang::ZhCn {
                read_if_present(&english_html)?
            } else {
                None
            };
            (html, en, None)
        };
        changes.remember(&source_path(&ctx.paths, &issue, false))?;
        save_source(&ctx.paths, &issue, false, &primary)?;
        if let Some(en) = english {
            changes.remember(&source_path(&ctx.paths, &issue, true))?;
            save_source(&ctx.paths, &issue, true, &en)?;
        }
        changes.remember(&ctx.paths.removed_paths)?;
        update_removed(&ctx.paths.removed_paths, &issue, false)?;
        let note = count.map_or_else(String::new, |n| format!(" ({n} items)"));
        details.push(format!("published: {}{note}", issue.rel()));
        log.line(format!("saved source {}", issue.rel()))?;
        requested_issue = Some(issue);
    }
    if let Some(input) = &args.html {
        let issue = IssueRef::parse(&format!(
            "{}/{}",
            args.kind.as_deref().unwrap_or_default(),
            args.date_label.as_deref().unwrap_or_default()
        ))?;
        let html = fs::read_to_string(resolve_input(&ctx.root, input))?;
        changes.remember(&source_path(&ctx.paths, &issue, false))?;
        save_source(&ctx.paths, &issue, false, &html)?;
        changes.remember(&ctx.paths.removed_paths)?;
        update_removed(&ctx.paths.removed_paths, &issue, false)?;
        requested_issue = Some(issue);
    }
    if args.rerender_all {
        rerender_sources(&ctx, log, &mut changes)?;
    }
    if args.deploy_only {
        strict_existing_artifacts(&ctx)?;
    }
    let credentials = if cfg.encrypt && !args.deploy_only {
        Some(if rotating {
            Credentials::generate()
        } else {
            Credentials::read()?
        })
    } else {
        None
    };
    let deploy_only_password = if cfg.encrypt && args.deploy_only && !args.no_verify {
        Some(verify::read_password(None)?)
    } else {
        None
    };
    let password = credentials
        .as_ref()
        .map(|c| c.password.as_str())
        .or(deploy_only_password.as_deref());
    let origin = geo::site_origin(&cfg.domain);
    let symmetric;
    let mut indexnow_urls = Vec::new();
    let mut changed_paths = BTreeSet::new();
    let mut rotation_rollback = None;
    if args.deploy_only {
        if !args.no_verify {
            let count = verify::verify_local(&ctx.paths, cfg.encrypt, password)?;
            log.line(format!("local verification: {count} pages, exact match"))?;
        }
        let plans = site_plans(&ctx, &BTreeMap::new())?;
        symmetric = plans.symmetric;
        if !cfg.encrypt && !cfg.indexnow_key.is_empty() {
            let geo_pages: Vec<_> = plans.pages.values().map(|p| &p.geo).collect();
            indexnow_urls = geo::canonical_urls(&geo_pages, &origin);
        }
    } else {
        let prev_state = load_build_state(&ctx.paths.build_state);
        let mut plans = site_plans(&ctx, &prev_state.sources)?;
        symmetric = plans.symmetric;
        let stage = ArtifactStage::new(&ctx.paths)?;
        let removed = read_removed(&ctx.paths.removed_paths)?;
        let template = if cfg.encrypt {
            read_if_present(&ctx.paths.site.join("password_template.html"))?
        } else {
            None
        };
        let changed = build_artifacts(
            &stage,
            &mut plans,
            &prev_state,
            &BuildOptions {
                config: cfg,
                credentials: credentials.as_ref(),
                demo_password: None,
                verify: !args.no_verify,
                now,
                removed: &removed,
                legacy_template: template.as_deref(),
            },
            log,
        )?;
        if !cfg.encrypt && !cfg.indexnow_key.is_empty() {
            let geo_pages: Vec<_> = plans.pages.values().map(|p| &p.geo).collect();
            indexnow_urls = geo::canonical_urls(&geo_pages, &origin);
        }
        if rotating {
            let rollback = RotationRollback::begin(
                stage,
                credentials
                    .as_ref()
                    .expect("credentials for password rotation"),
            )?;
            if args.prepare_only {
                rollback.commit()?;
            } else {
                rotation_rollback = Some(rollback);
            }
            log.line("rotated password and salt")?;
        } else {
            stage.install(cfg.encrypt)?;
        }
        changes.commit();
        changed_paths.extend(changed.iter().cloned());
        let changed = changed
            .iter()
            .map(|p| p.display().to_string())
            .collect::<Vec<_>>()
            .join(", ");
        details.push(format!(
            "changed pages: {}",
            if changed.is_empty() { "none" } else { &changed }
        ));
    }
    let prefix = if symmetric {
        url_prefix(&[&cfg.slug, "zh"])
    } else {
        url_prefix(&[&cfg.slug])
    };
    let mut verified = None;
    if args.prepare_only {
        details.push("deploy: skipped (--prepare-only)".into());
    } else {
        let token = match prechecked_token {
            Some(token) => token,
            None => match token()? {
                Some(token) => token,
                None if args.issue.is_some() || args.remove.is_some() => {
                    bail!("no Cloudflare API token; the site was prepared without deploying")
                }
                None => return Err(MissingToken.into()),
            },
        };
        let message = if let Some(issue) = &requested_issue {
            format!(
                "{} {}",
                if args.remove.is_some() {
                    "remove"
                } else {
                    "publish"
                },
                issue.rel()
            )
        } else {
            "publish rebuild".into()
        };
        let bind_domain = args.issue.is_none() && args.remove.is_none();
        let deployment = match deploy(&ctx, &token, &message, bind_domain, log).await {
            Ok(deployment) => deployment,
            Err(error) => {
                if let Some(rollback) = rotation_rollback.take() {
                    if let Err(restore_err) = rollback.rollback() {
                        log.line(format!(
                            "ERROR restoring previous password/salt after rotation failure: {restore_err:#}"
                        ))?;
                    } else {
                        log.line(
                            "restored previous password, salt, and site after rotation failure",
                        )?;
                    }
                }
                return Err(error);
            }
        };
        let via = deployment["via"].as_str().unwrap_or("Pages");
        log.line(format!("deployed via {via}"))?;
        let live_count = if !args.no_verify {
            match verify_live(&ctx, &deployment, password, &changed_paths, log).await {
                Ok(count) => Some(count),
                Err(error) => {
                    if let Some(rollback) = rotation_rollback.take() {
                        let (pw_bak, salt_bak) = rollback.preserve_after_deploy();
                        let msg = format!(
                            "WARNING: remote deployment succeeded with the rotated password/salt, \
but post-deploy live verification failed. Keeping the new local credentials and site; \
previous backups preserved at {} and {}. Re-run `ai-digest verify` after propagation or \
roll back the remote deployment manually before restoring backups.",
                            pw_bak.display(),
                            salt_bak.display()
                        );
                        log.line(&msg)?;
                        eprintln!("{msg}");
                    }
                    return Err(error);
                }
            }
        } else {
            None
        };
        if let Some(rollback) = rotation_rollback.take() {
            rollback.commit()?;
        }
        details.push(format!("deploy: ok ({via})"));
        verified = live_count;
        if !cfg.encrypt && !cfg.indexnow_key.is_empty() && !indexnow_urls.is_empty() {
            let submitted = indexnow_urls.len().min(INDEXNOW_MAX_URLS);
            match submit_indexnow(cfg, &origin, &indexnow_urls).await {
                Ok(status) => {
                    let _ = log.line(format!(
                        "IndexNow: submitted {submitted} canonical URL(s) -> HTTP {status}"
                    ));
                    details.push(format!("indexnow: ok (HTTP {status}, {submitted} urls)"));
                }
                Err(error) => {
                    let msg = format!("WARNING: IndexNow submission failed (non-fatal): {error:#}");
                    let _ = log.line(&msg);
                    eprintln!("{msg}");
                    details.push("indexnow: warning (submission failed)".into());
                }
            }
        }
    }
    if let Some(issue) = &requested_issue {
        details.push(format!("url: {origin}{prefix}/{}", issue.rel()));
    }
    details.push(format!("index: {origin}{prefix}/"));
    if let Some(count) = verified {
        details.push(format!("verify check: OK ({count} pages, exact match)"));
    } else if !args.no_verify {
        details.push("verify check: OK (local pages, exact match)".into());
    }
    Ok(details)
}
