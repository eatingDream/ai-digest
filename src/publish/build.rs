use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::{Path, PathBuf},
};

use anyhow::{ensure, Context, Result};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use chrono::{DateTime, Utc};
use rand::{rngs::OsRng, RngCore};

use super::{
    plan::{
        cache_headers, global_page_dep_key, md_dep_key, page_dep_key, set_redirects_staged,
        trusted_scripts, PagePlan, Plans,
    },
    source::{clean_template, read_if_present},
    Trace,
};
use crate::{
    assets,
    crypto::{
        self, collect_page_csp_hashes, encrypt_dirty_pages_parallel, finalize_csp_headers_cached,
        matching_pages, save_enc_cache_staged, DirtyEncryptJob, EncryptionCache, PrivacyScanner,
        UnlockOptions,
    },
    geo::{self, GeoPage, PageType},
    i18n::Lang,
    model::{
        atomic_write_bytes, parallel_try_map, save_build_state, sha256_file_hex, sha256_hex,
        stage_hard_link_or_copy, stage_write_text, validate_slug, CachedPageArtifact,
        DigestBuildState, DigestPaths, SiteConfig, IR_SCHEMA_VERSION,
    },
    render, verify,
};

pub(super) struct Credentials {
    pub password: String,
    pub salt: Vec<u8>,
}

impl Credentials {
    pub fn generate() -> Self {
        let mut random = [0; 24];
        let mut salt = vec![0; crypto::SALT_LEN];
        OsRng.fill_bytes(&mut random);
        OsRng.fill_bytes(&mut salt);
        Self {
            password: URL_SAFE_NO_PAD.encode(random),
            salt,
        }
    }

    pub fn read() -> Result<Self> {
        Ok(Self {
            password: verify::read_password(None)?,
            salt: crypto::load_or_create_salt(&crypto::salt_file_path()?)?,
        })
    }
}

#[derive(Default)]
pub(super) struct FileChanges(BTreeMap<PathBuf, Option<Vec<u8>>>);

impl FileChanges {
    pub fn remember(&mut self, path: &Path) -> Result<()> {
        if !self.0.contains_key(path) {
            let bytes = match fs::read(path) {
                Ok(bytes) => Some(bytes),
                Err(e) if e.kind() == io::ErrorKind::NotFound => None,
                Err(e) => return Err(e.into()),
            };
            self.0.insert(path.into(), bytes);
        }
        Ok(())
    }

    pub fn commit(&mut self) {
        self.0.clear();
    }
}

impl Drop for FileChanges {
    fn drop(&mut self) {
        for (path, old) in &self.0 {
            let restore = if let Some(bytes) = old {
                atomic_write_bytes(path, bytes)
            } else {
                remove_if_exists(path)
            };
            if let Err(error) = restore {
                eprintln!("error: restore {}: {error}", path.display());
            }
        }
    }
}

pub(super) struct ArtifactStage<'a> {
    pub tmp: tempfile::TempDir,
    pub paths: DigestPaths,
    pub destination: &'a DigestPaths,
}

pub(super) struct InstalledOutputs {
    _backup_dir: tempfile::TempDir,
    applied: Vec<(PathBuf, PathBuf)>,
}

impl InstalledOutputs {
    pub fn rollback(self) -> Result<()> {
        for (path, backup) in self.applied.into_iter().rev() {
            if path.is_dir() {
                fs::remove_dir_all(&path)?;
            } else if path.is_file() {
                fs::remove_file(&path)?;
            }
            if backup.try_exists()? {
                fs::rename(&backup, &path)?;
            }
        }
        Ok(())
    }
}

impl<'a> ArtifactStage<'a> {
    pub fn new(destination: &'a DigestPaths) -> Result<Self> {
        fs::create_dir_all(&destination.site)?;
        let tmp = tempfile::Builder::new()
            .prefix(".prepare-")
            .tempdir_in(&destination.site)?;
        let paths = DigestPaths::at(tmp.path(), destination.timezone);
        fs::create_dir_all(&paths.site)?;
        Ok(Self {
            tmp,
            paths,
            destination,
        })
    }

    pub fn install_reversible(self, encrypted: bool) -> Result<InstalledOutputs> {
        let mut batch = vec![
            (&self.paths.plain, &self.destination.plain),
            (&self.paths.public, &self.destination.public),
        ];
        if encrypted {
            batch.push((&self.paths.enc_cache, &self.destination.enc_cache));
        }
        if self.paths.build_state.is_file() {
            batch.push((&self.paths.build_state, &self.destination.build_state));
        }
        let applied = install_outputs_tracked(&batch, self.tmp.path())?;
        Ok(InstalledOutputs {
            _backup_dir: self.tmp,
            applied,
        })
    }

    pub fn install(self, encrypted: bool) -> Result<()> {
        let _ = self.install_reversible(encrypted)?;
        Ok(())
    }
}

pub(super) fn install_outputs(batch: &[(&PathBuf, &PathBuf)], backup_dir: &Path) -> Result<()> {
    let _ = install_outputs_tracked(batch, backup_dir)?;
    Ok(())
}

fn install_outputs_tracked(
    batch: &[(&PathBuf, &PathBuf)],
    backup_dir: &Path,
) -> Result<Vec<(PathBuf, PathBuf)>> {
    let mut applied = Vec::new();
    for (i, (source, dest)) in batch.iter().enumerate() {
        let backup = backup_dir.join(format!("previous-{i}"));
        let step = (|| -> Result<()> {
            if dest.try_exists()? {
                fs::rename(dest, &backup)?;
            }
            applied.push(((*dest).clone(), backup));
            fs::rename(source, dest)?;
            Ok(())
        })();
        if let Err(err) = step {
            for (path, backup) in applied.into_iter().rev() {
                if path.is_dir() {
                    fs::remove_dir_all(&path)?;
                } else if path.is_file() {
                    fs::remove_file(&path)?;
                }
                if backup.try_exists()? {
                    fs::rename(&backup, &path)?;
                }
            }
            return Err(err);
        }
    }
    Ok(applied)
}

fn secret_backup_path(path: &Path) -> PathBuf {
    let mut os = path.as_os_str().to_owned();
    os.push(".prev");
    PathBuf::from(os)
}

fn remove_if_exists(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        other => other,
    }
}

fn restore_secret(path: &Path, previous: Option<&str>) -> Result<()> {
    if let Some(value) = previous {
        crypto::write_secret_file(path, value)?;
    } else {
        remove_if_exists(path)?;
    }
    Ok(())
}

pub(super) struct RotationRollback {
    password_path: PathBuf,
    salt_path: PathBuf,
    password_backup: PathBuf,
    salt_backup: PathBuf,
    old_password: Option<String>,
    old_salt: Option<String>,
    installed: InstalledOutputs,
}

impl RotationRollback {
    pub fn begin(stage: ArtifactStage<'_>, credentials: &Credentials) -> Result<Self> {
        let password_path = crypto::password_file_path()?;
        let salt_path = crypto::salt_file_path()?;
        ensure!(
            password_path != salt_path,
            "password and salt files must be different"
        );
        let password_backup = secret_backup_path(&password_path);
        let salt_backup = secret_backup_path(&salt_path);
        let old_password = read_if_present(&password_path)?;
        let old_salt = read_if_present(&salt_path)?;
        if let Some(prev) = &old_password {
            crypto::write_secret_file(&password_backup, prev)?;
        }
        if let Some(prev) = &old_salt {
            crypto::write_secret_file(&salt_backup, prev)?;
        }
        let apply = (|| -> Result<InstalledOutputs> {
            crypto::write_secret_file(&password_path, &format!("{}\n", credentials.password))?;
            crypto::write_secret_file(
                &salt_path,
                &format!("{}\n", hex::encode(&credentials.salt)),
            )?;
            stage.install_reversible(true)
        })();
        match apply {
            Ok(installed) => Ok(Self {
                password_path,
                salt_path,
                password_backup,
                salt_backup,
                old_password,
                old_salt,
                installed,
            }),
            Err(error) => {
                let _ = restore_secret(&password_path, old_password.as_deref());
                let _ = restore_secret(&salt_path, old_salt.as_deref());
                let _ = remove_if_exists(&password_backup);
                let _ = remove_if_exists(&salt_backup);
                Err(error)
            }
        }
    }

    pub fn commit(self) -> Result<()> {
        remove_if_exists(&self.password_backup)?;
        remove_if_exists(&self.salt_backup)?;
        Ok(())
    }

    pub fn preserve_after_deploy(self) -> (PathBuf, PathBuf) {
        (self.password_backup, self.salt_backup)
    }

    pub fn rollback(self) -> Result<()> {
        restore_secret(&self.password_path, self.old_password.as_deref())?;
        restore_secret(&self.salt_path, self.old_salt.as_deref())?;
        self.installed.rollback()?;
        remove_if_exists(&self.password_backup)?;
        remove_if_exists(&self.salt_backup)?;
        Ok(())
    }
}

pub(super) struct BuildOptions<'a> {
    pub config: &'a SiteConfig,
    pub credentials: Option<&'a Credentials>,
    pub demo_password: Option<&'a str>,
    pub verify: bool,
    pub now: DateTime<Utc>,
    pub removed: &'a [String],
    pub legacy_template: Option<&'a str>,
}

pub(super) fn unlock_opts_for<'a>(
    p: &'a PagePlan,
    demo_password: Option<&'a str>,
    legacy_template: Option<&'a str>,
) -> UnlockOptions<'a> {
    UnlockOptions {
        lang: p.lang,
        lang_alt: p.shell_alt.as_ref(),
        relative_page: if p.alt_rel == "index.html" {
            "index.html"
        } else {
            &p.alt_rel
        },
        demo_password,
        legacy_template,
    }
}

fn stage_text_or_reuse(prev_path: &Path, stage_path: &Path, text: &str, sha: &str) -> Result<bool> {
    if prev_path.is_file() && sha256_file_hex(prev_path)?.as_deref() == Some(sha) {
        stage_hard_link_or_copy(prev_path, stage_path)?;
        Ok(true)
    } else {
        stage_write_text(stage_path, text)?;
        Ok(false)
    }
}

/// Dependency-aware incremental site builder:
/// - Unchanged issues whose full `dep_key` and on-disk SHA-256 match `.digest-state.json`
///   are hard-linked straight into the staging directory (0 re-renders, 0 re-encrypts,
///   0 re-decrypts, 0 disk rewrites).
/// - Any changed/new/tampered page is freshly rendered, privacy-scanned, encrypted in
///   parallel with fresh `OsRng` nonces, CSP-hashed, and verified.
pub(super) fn build_artifacts(
    stage: &ArtifactStage<'_>,
    plans: &mut Plans,
    prev_state: &DigestBuildState,
    build: &BuildOptions<'_>,
    log: &mut Trace,
) -> Result<Vec<PathBuf>> {
    let paths = &stage.paths;
    let dest = stage.destination;
    let cfg = build.config;
    let is_private = cfg.encrypt;
    let template = build.legacy_template.map(clean_template);
    let search = cfg.geo_search && geo::worker_enabled(cfg);
    let origin = geo::site_origin(&cfg.domain);
    fs::create_dir_all(&paths.plain)?;
    fs::create_dir_all(&paths.public)?;

    let derived_key = build
        .credentials
        .map(|c| crypto::derive_key(&c.password, &c.salt));
    let key_and_salt = derived_key
        .as_ref()
        .zip(build.credentials.map(|c| c.salt.as_slice()));
    let old_enc_cache = if is_private {
        crypto::load_enc_cache(&dest.enc_cache)?
    } else {
        EncryptionCache::new()
    };
    let scanner = PrivacyScanner::load_from_env(&dest.site)?;
    let privacy_patterns_same = prev_state.privacy_patterns_hash == scanner.patterns_hash;
    let allowlist = trusted_scripts(template.as_deref(), build.demo_password, plans)?;
    let global_key = global_page_dep_key(
        cfg,
        &origin,
        search,
        key_and_salt,
        template.as_deref(),
        build.demo_password,
    );

    let mut canonicals = BTreeMap::<Lang, Vec<&GeoPage>>::new();
    let mut canonical_source_fps = BTreeMap::<Lang, Vec<String>>::new();
    for p in plans
        .pages
        .values()
        .filter(|p| p.geo.page_type == PageType::Issue && p.geo.is_canonical)
    {
        canonicals.entry(p.lang).or_default().push(&p.geo);
        canonical_source_fps
            .entry(p.lang)
            .or_default()
            .push(format!(
                "{}|{}|{}|{}",
                p.geo.canonical_path,
                p.geo.date_iso,
                p.geo.kind,
                p.raw_source_sha256().unwrap_or("")
            ));
    }
    let canonicals_fp: BTreeMap<Lang, String> = canonical_source_fps
        .into_iter()
        .map(|(lang, entries)| (lang, sha256_hex(entries.join("\n").as_bytes())))
        .collect();

    // Static control files (404.html & favicon.svg)
    let blank = render::render_404_html();
    let blank_sha = sha256_hex(blank.as_bytes());
    let _ = stage_text_or_reuse(
        &dest.public.join("404.html"),
        &paths.public.join("404.html"),
        &blank,
        &blank_sha,
    )?;
    let _ = stage_text_or_reuse(
        &dest.plain.join("404.html"),
        &paths.plain.join("404.html"),
        &blank,
        &blank_sha,
    )?;
    let fav_sha = sha256_hex(assets::FAVICON_SVG.as_bytes());
    let _ = stage_text_or_reuse(
        &dest.public.join("favicon.svg"),
        &paths.public.join("favicon.svg"),
        assets::FAVICON_SVG,
        &fav_sha,
    )?;

    // Pre-create staging parent directories once before parallel page work.
    let mut parent_dirs = BTreeSet::new();
    for relative in plans.pages.keys() {
        for base in [&paths.plain, &paths.public] {
            if let Some(parent) = base.join(relative).parent() {
                parent_dirs.insert(parent.to_path_buf());
            }
        }
    }
    for dir in parent_dirs {
        fs::create_dir_all(dir)?;
    }

    enum PageWorkResult {
        Reused {
            relative: PathBuf,
            rel_str: String,
            artifact: CachedPageArtifact,
            is_clean: bool,
        },
        DirtyPrivate {
            relative: PathBuf,
            html: String,
            dep_key: String,
        },
        DirtyPublic {
            relative: PathBuf,
            rel_str: String,
            artifact: CachedPageArtifact,
            changed: bool,
        },
    }

    let page_entries: Vec<(&PathBuf, &PagePlan)> = plans.pages.iter().collect();
    let page_results = parallel_try_map(&page_entries, 4, |&(relative, p)| {
        let rel_str = relative.to_str().context("invalid HTML path")?.to_owned();
        let dep_key = page_dep_key(
            &global_key,
            p,
            canonicals_fp.get(&p.lang).map(String::as_str),
        );
        let prev_plain_path = dest.plain.join(relative);
        let prev_pub_path = dest.public.join(relative);

        let reusable = (|| {
            let cached = prev_state.pages.get(&rel_str)?;
            if cached.dep_key != dep_key {
                return None;
            }
            if build.verify && !cached.verified {
                return None;
            }
            if !cached
                .script_hashes
                .iter()
                .all(|h| allowlist.accepts_cached_hash(h))
            {
                return None;
            }
            if is_private
                && (cached.enc_fingerprint.is_empty()
                    || old_enc_cache.get(&rel_str) != Some(&cached.enc_fingerprint))
            {
                return None;
            }
            let live_plain = sha256_file_hex(&prev_plain_path).ok()??;
            if live_plain != cached.plain_sha256 {
                return None;
            }
            let live_pub = sha256_file_hex(&prev_pub_path).ok()??;
            if live_pub != cached.public_sha256 {
                return None;
            }
            Some(cached)
        })();

        if let Some(cached) = reusable {
            stage_hard_link_or_copy(&prev_plain_path, &paths.plain.join(relative))?;
            stage_hard_link_or_copy(&prev_pub_path, &paths.public.join(relative))?;
            let is_clean = cached.privacy_clean && privacy_patterns_same;
            return Ok(PageWorkResult::Reused {
                relative: relative.clone(),
                rel_str,
                artifact: CachedPageArtifact {
                    privacy_clean: is_clean,
                    ..cached.clone()
                },
                is_clean,
            });
        }

        let base_html = p.render_base_html()?;
        if is_private {
            let html = crypto::inject_lock_ui_html(&base_html, p.lang);
            let plain_sha = sha256_hex(html.as_bytes());
            let _ = stage_text_or_reuse(
                &prev_plain_path,
                &paths.plain.join(relative),
                &html,
                &plain_sha,
            )?;
            Ok(PageWorkResult::DirtyPrivate {
                relative: relative.clone(),
                html,
                dep_key,
            })
        } else {
            let pages_for_lang = canonicals.get(&p.lang).map_or(&[][..], Vec::as_slice);
            let html = geo::decorate_public_html_with_ir(
                &base_html,
                &p.geo,
                pages_for_lang,
                &origin,
                search,
            )?;
            let plain_sha = sha256_hex(html.as_bytes());
            let _ = stage_text_or_reuse(
                &prev_plain_path,
                &paths.plain.join(relative),
                &html,
                &plain_sha,
            )?;
            let reused_pub = stage_text_or_reuse(
                &prev_pub_path,
                &paths.public.join(relative),
                &html,
                &plain_sha,
            )?;
            let hashes = collect_page_csp_hashes(&html, &allowlist)?;
            Ok(PageWorkResult::DirtyPublic {
                relative: relative.clone(),
                rel_str,
                artifact: CachedPageArtifact {
                    dep_key,
                    plain_sha256: plain_sha.clone(),
                    public_sha256: plain_sha,
                    enc_fingerprint: String::new(),
                    script_hashes: hashes,
                    privacy_clean: false,
                    verified: build.verify,
                },
                changed: !reused_pub,
            })
        }
    })?;

    let mut dirty_rels = BTreeSet::<PathBuf>::new();
    let mut dirty_private = Vec::<(PathBuf, String, String)>::new();
    let mut cached_csp_hashes = BTreeMap::<PathBuf, Vec<String>>::new();
    let mut clean_plain_skip = BTreeSet::<PathBuf>::new();
    let mut clean_public_skip = BTreeSet::<PathBuf>::new();
    let mut next_enc_cache = EncryptionCache::new();
    let mut next_pages = BTreeMap::<String, CachedPageArtifact>::new();
    let mut public_changed = Vec::<PathBuf>::new();

    for res in page_results {
        match res {
            PageWorkResult::Reused {
                relative,
                rel_str,
                artifact,
                is_clean,
            } => {
                cached_csp_hashes.insert(relative.clone(), artifact.script_hashes.clone());
                if is_private {
                    next_enc_cache.insert(rel_str.clone(), artifact.enc_fingerprint.clone());
                }
                if is_clean {
                    clean_plain_skip.insert(relative.clone());
                    clean_public_skip.insert(relative);
                }
                next_pages.insert(rel_str, artifact);
            }
            PageWorkResult::DirtyPrivate {
                relative,
                html,
                dep_key,
            } => {
                log.detail(format!("rendered {}", relative.display()))?;
                dirty_rels.insert(relative.clone());
                dirty_private.push((relative, html, dep_key));
            }
            PageWorkResult::DirtyPublic {
                relative,
                rel_str,
                artifact,
                changed: was_changed,
            } => {
                log.detail(format!("rendered {}", relative.display()))?;
                dirty_rels.insert(relative.clone());
                if was_changed {
                    public_changed.push(relative.clone());
                }
                cached_csp_hashes.insert(relative, artifact.script_hashes.clone());
                next_pages.insert(rel_str, artifact);
            }
        }
    }

    stage_write_text(&paths.public.join("_headers"), &cache_headers(plans)?)?;

    let mut next_markdowns = BTreeMap::new();
    let changed: Vec<PathBuf> = if is_private {
        let credentials = build
            .credentials
            .context("missing encryption credentials")?;
        let key = derived_key.as_ref().expect("derived key");
        let slug = if build.demo_password.is_some() {
            ""
        } else {
            &cfg.slug
        };
        validate_slug(slug)?;
        geo::write_private_robots_staged(&paths.public)?;
        // First privacy pass: scan all dirty plain pages + control files (skip verified clean pages).
        scanner.scan_trees(
            &paths.plain,
            &paths.public,
            Some(&clean_plain_skip),
            Some(&clean_public_skip),
        )?;

        let mut dep_by_rel = BTreeMap::new();
        let jobs: Vec<DirtyEncryptJob<'_>> = dirty_private
            .into_iter()
            .map(|(rel, plain, dk)| {
                dep_by_rel.insert(rel.clone(), dk);
                let p = &plans.pages[&rel];
                DirtyEncryptJob {
                    options: unlock_opts_for(p, build.demo_password, template.as_deref()),
                    rel,
                    plain,
                }
            })
            .collect();
        let encrypted_map =
            encrypt_dirty_pages_parallel(&jobs, key, &credentials.salt, &paths.public, &allowlist)?;
        for (rel, outcome) in encrypted_map {
            let rel_str = rel.to_str().context("invalid HTML path")?.to_owned();
            next_enc_cache.insert(rel_str.clone(), outcome.fingerprint.clone());
            cached_csp_hashes.insert(rel.clone(), outcome.script_hashes.clone());
            if let Some(dk) = dep_by_rel.remove(&rel) {
                next_pages.insert(
                    rel_str,
                    CachedPageArtifact {
                        dep_key: dk,
                        plain_sha256: outcome.plain_sha256,
                        public_sha256: outcome.public_sha256,
                        enc_fingerprint: outcome.fingerprint,
                        script_hashes: outcome.script_hashes,
                        privacy_clean: false,
                        verified: build.verify,
                    },
                );
            }
        }
        save_enc_cache_staged(&paths.enc_cache, &next_enc_cache)?;
        let _ = matching_pages(&paths.plain, &paths.public)?;
        dirty_rels.iter().cloned().collect()
    } else {
        let mut md_dep_keys = BTreeMap::new();
        let mut geo_pages = Vec::with_capacity(plans.pages.len());
        for p in plans.pages.values() {
            if let Some(dk) = md_dep_key(&origin, search, p) {
                md_dep_keys.insert(p.geo.rel_md.clone(), dk);
            }
            geo_pages.push(&p.geo);
        }
        let geo_outcome = geo::write_public_geo_bundle_incremental(
            &paths.public,
            &dest.public,
            &geo_pages,
            &md_dep_keys,
            &prev_state.markdowns,
            cfg,
            plans.symmetric,
            build.now,
            privacy_patterns_same,
        )?;
        next_markdowns = geo_outcome.markdowns;
        clean_public_skip.extend(geo_outcome.clean_public_skip);
        crypto::assert_public_matches_plain_subset(&paths.plain, &paths.public, Some(&dirty_rels))?;
        // Every dirty public HTML file was just verified byte-identical to its plain counterpart,
        // which `scanner.scan_trees` scans right below; skip duplicate scan of identical HTML bytes.
        clean_public_skip.extend(dirty_rels.iter().cloned());
        public_changed
    };

    set_redirects_staged(plans, &paths.public.join("_redirects"), build.removed)?;
    finalize_csp_headers_cached(
        &paths.public,
        &paths.plain,
        !is_private,
        &allowlist,
        &cached_csp_hashes,
    )?;
    geo::finalize_public_worker_staged(&paths.public, cfg)?;

    // Final privacy pass: scan all newly produced/updated files (including Worker, headers,
    // redirects, GEO indexes, and newly encrypted shells); skip only verified clean files.
    let final_plain_skip = if is_private {
        // Every dirty plain file was already scanned before encryption; skip all plain files now.
        plans
            .pages
            .keys()
            .cloned()
            .chain(std::iter::once(PathBuf::from("404.html")))
            .collect()
    } else {
        clean_plain_skip
    };
    scanner.scan_trees(
        &paths.plain,
        &paths.public,
        Some(&final_plain_skip),
        Some(&clean_public_skip),
    )?;

    if build.verify {
        let checked = verify::verify_local_subset_with_key(
            paths,
            is_private,
            derived_key
                .as_ref()
                .zip(build.credentials.map(|c| c.salt.as_slice()))
                .map(|(k, s)| (s, k)),
            build.credentials.map(|c| c.password.as_str()),
            Some(&dirty_rels),
        )?;
        log.line(format!("local verification: {checked} pages, exact match"))?;
    }

    // All privacy scans and verifications passed — persist clean build state into stage.
    for art in next_pages.values_mut() {
        art.privacy_clean = true;
        if build.verify {
            art.verified = true;
        }
    }
    for md in next_markdowns.values_mut() {
        md.privacy_clean = true;
    }
    let next_state = DigestBuildState {
        schema: IR_SCHEMA_VERSION,
        sources: std::mem::take(&mut plans.next_sources),
        pages: next_pages,
        markdowns: next_markdowns,
        privacy_patterns_hash: scanner.patterns_hash,
    };
    save_build_state(&paths.build_state, &next_state, false)?;

    Ok(changed)
}
