use std::{
    collections::{BTreeSet, HashMap},
    fs,
    path::{Path, PathBuf},
};

use anyhow::{ensure, Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use clap::Args;
use futures_util::{stream, StreamExt};
use html5gum::Token;
use url::Url;

use crate::crypto::{self, KEY_LEN, MAX_DECOMPRESSED_BYTES, PBKDF2_ITERATIONS};
use crate::model::{files_under, html_tokens, DigestPaths};
use crate::net::{read_bytes_limited, redact_url, SafeHttpClient};

#[derive(Args, Debug)]
pub struct VerifyArgs {
    #[arg(long, help = "Compare the local public and plaintext trees")]
    pub local: bool,
    #[arg(long, value_name = "URL", help = "Verify extensionless deployed URLs")]
    pub url_base: Option<Url>,
    #[arg(long = "url", value_name = "URL", requires = "plains")]
    pub urls: Vec<Url>,
    #[arg(long = "plain", value_name = "PATH", requires = "urls")]
    pub plains: Vec<PathBuf>,
    #[arg(long, value_name = "PATH")]
    pub password_file: Option<PathBuf>,
    #[arg(
        long,
        help = "Enforce security headers on live HTML, .md, and search routes"
    )]
    pub check_headers: bool,
}

#[derive(Debug, thiserror::Error)]
#[error("no verification targets under site/plain or supplied on the command line")]
pub struct NoTargets;

#[derive(Debug, thiserror::Error)]
#[error("--url and --plain must be paired")]
pub struct UnpairedUrls;

#[derive(Debug)]
enum Published {
    File(PathBuf),
    Url(Url),
}

impl std::fmt::Display for Published {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::File(path) => path.display().fmt(f),
            Self::Url(url) => write!(f, "GET {}", redact_url(url)),
        }
    }
}

#[derive(Debug)]
struct Target {
    published: Published,
    plaintext: PathBuf,
    control: bool,
}

fn html_paths(dir: &Path) -> Result<BTreeSet<PathBuf>> {
    Ok(files_under(dir)?
        .into_iter()
        .filter(|p| {
            p.extension()
                .is_some_and(|x| x.eq_ignore_ascii_case("html"))
        })
        .map(|p| p.strip_prefix(dir).map(Path::to_owned))
        .collect::<std::result::Result<_, _>>()?)
}

fn discover(paths: &DigestPaths, local: bool) -> Result<BTreeSet<PathBuf>> {
    let mut rels = html_paths(&paths.plain)?;
    if rels.iter().all(|p| p == Path::new("404.html")) {
        return Err(NoTargets.into());
    }
    if local {
        rels.extend(
            html_paths(&paths.public)?
                .into_iter()
                .filter(|p| p != Path::new("404.html")),
        );
    }
    Ok(rels)
}

pub fn extensionless(relative: &str) -> &str {
    if relative == "index.html" {
        ""
    } else if let Some(p) = relative.strip_suffix("/index.html") {
        &relative[..p.len() + 1]
    } else {
        relative.strip_suffix(".html").unwrap_or(relative)
    }
}

fn live_targets(
    paths: &DigestPaths,
    base: &Url,
    priority: Option<&BTreeSet<PathBuf>>,
) -> Result<Vec<Target>> {
    let mut base = base.clone();
    ensure!(
        base.query().is_none() && base.fragment().is_none(),
        "URL base cannot contain a query or fragment"
    );
    let prefix = format!("{}/", base.path().trim_end_matches('/'));
    base.set_path(&prefix);
    let mut rels: Vec<PathBuf> = discover(paths, false)?
        .into_iter()
        .filter(|rel| rel != Path::new("404.html"))
        .collect();
    if let Some(prio) = priority.filter(|p| !p.is_empty()) {
        rels.sort_by_key(|rel| !prio.contains(rel));
    }
    rels.into_iter()
        .map(|rel| {
            let name = rel.to_str().context("invalid plaintext HTML path")?;
            let route = extensionless(name);
            let mut url = base.clone();
            // set_path encodes names without allowing them to replace the origin.
            url.set_path(&format!("{prefix}{route}"));
            Ok(Target {
                published: Published::Url(url),
                plaintext: paths.plain.join(rel),
                control: false,
            })
        })
        .collect()
}

fn local_targets(paths: &DigestPaths) -> Result<Vec<Target>> {
    Ok(discover(paths, true)?
        .into_iter()
        .map(|rel| Target {
            published: Published::File(paths.public.join(&rel)),
            plaintext: paths.plain.join(&rel),
            control: rel == Path::new("404.html"),
        })
        .collect())
}

pub fn verify_local(paths: &DigestPaths, encrypted: bool, password: Option<&str>) -> Result<usize> {
    verify_local_subset_with_key(paths, encrypted, None, password, None)
}

/// Verifies local pages (optionally restricted to `subset` dirty paths plus `404.html`),
/// reusing a key already derived via full 600,000-iteration PBKDF2 in the same command.
/// Standalone `verify_local` always checks every page without skipping.
pub(crate) fn verify_local_subset_with_key(
    paths: &DigestPaths,
    encrypted: bool,
    prederived: Option<(&[u8], &[u8; KEY_LEN])>,
    password: Option<&str>,
    subset: Option<&BTreeSet<PathBuf>>,
) -> Result<usize> {
    let targets = local_targets(paths)?;
    let mut check = Compare::new(encrypted, password);
    if let Some((salt, key)) = prederived {
        check.keys.insert(STANDARD.encode(salt), *key);
    }
    for pair in &targets {
        let Published::File(published) = &pair.published else {
            unreachable!()
        };
        if let Some(dirty) = subset {
            let rel = published.strip_prefix(&paths.public)?;
            if !pair.control && !dirty.contains(rel) {
                ensure!(
                    published.is_file() && pair.plaintext.is_file(),
                    "cached verification target missing: {}",
                    rel.display()
                );
                continue;
            }
        }
        let actual = fs::read(published)
            .with_context(|| format!("read published page {}", published.display()))?;
        check
            .page(pair, &actual)
            .with_context(|| format!("verify {}", pair.published))?;
    }
    Ok(targets.len())
}

pub async fn verify_url_base(
    paths: &DigestPaths,
    base: &Url,
    encrypted: bool,
    password: Option<&str>,
) -> Result<usize> {
    verify_url_base_with_client(paths, base, encrypted, password, &SafeHttpClient::default()).await
}

pub async fn verify_url_base_with_client(
    paths: &DigestPaths,
    base: &Url,
    encrypted: bool,
    password: Option<&str>,
    client: &SafeHttpClient,
) -> Result<usize> {
    verify_url_base_prioritized_with_client(paths, base, encrypted, password, None, client).await
}

pub(crate) async fn verify_url_base_prioritized(
    paths: &DigestPaths,
    base: &Url,
    encrypted: bool,
    password: Option<&str>,
    priority: Option<&BTreeSet<PathBuf>>,
) -> Result<usize> {
    verify_url_base_prioritized_with_client(
        paths,
        base,
        encrypted,
        password,
        priority,
        &SafeHttpClient::default(),
    )
    .await
}

pub(crate) async fn verify_url_base_prioritized_with_client(
    paths: &DigestPaths,
    base: &Url,
    encrypted: bool,
    password: Option<&str>,
    priority: Option<&BTreeSet<PathBuf>>,
    client: &SafeHttpClient,
) -> Result<usize> {
    verify_targets(
        live_targets(paths, base, priority)?,
        encrypted,
        password,
        false,
        client,
    )
    .await
}

fn assert_required_security_headers(
    headers: &reqwest::header::HeaderMap,
    label: &str,
) -> Result<()> {
    for (name, expected) in [
        ("content-security-policy", None),
        ("x-content-type-options", Some("nosniff")),
        ("x-frame-options", Some("DENY")),
        ("referrer-policy", Some("no-referrer")),
    ] {
        let val = headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .with_context(|| format!("{label}: missing required security header {name}"))?;
        if let Some(want) = expected {
            ensure!(
                val.eq_ignore_ascii_case(want),
                "{label}: header {name} expected {want}, got {val}"
            );
        }
    }
    Ok(())
}

pub async fn verify_security_headers(
    base: &Url,
    client: &SafeHttpClient,
    public_geo: bool,
) -> Result<()> {
    let mut root = base.clone();
    if !root.path().ends_with('/') {
        root.set_path(&format!("{}/", root.path()));
    }
    let html_resp = client.fetch_exact_200_no_redirect(&root).await?;
    assert_required_security_headers(html_resp.headers(), "HTML root")?;
    if public_geo {
        let md_url = root.join("index.md")?;
        if let Ok(md_resp) = client.fetch_exact_200_no_redirect(&md_url).await {
            assert_required_security_headers(md_resp.headers(), "Markdown mirror")?;
        }
        let search_url = root.join(".well-known/search?q=ai")?;
        let search_resp = client
            .get_with_headers(&search_url, None, &reqwest::header::HeaderMap::new())
            .await?;
        assert_required_security_headers(search_resp.headers(), "/.well-known/search")?;
    }
    Ok(())
}

pub async fn run(args: &VerifyArgs, paths: &DigestPaths, encrypted: bool) -> Result<usize> {
    if args.urls.len() != args.plains.len() {
        return Err(UnpairedUrls.into());
    }
    let mut pairs = Vec::new();
    if args.local {
        pairs.extend(local_targets(paths)?);
    }
    if let Some(base) = &args.url_base {
        pairs.extend(live_targets(paths, base, None)?);
    }
    pairs.extend(
        args.urls
            .iter()
            .cloned()
            .zip(&args.plains)
            .map(|(url, plain)| Target {
                published: Published::Url(url),
                plaintext: plain.clone(),
                control: false,
            }),
    );
    if pairs.is_empty() {
        return Err(NoTargets.into());
    }
    let password = if encrypted {
        Some(read_password(args.password_file.as_deref())?)
    } else {
        None
    };
    let client = SafeHttpClient::default();
    let count = verify_targets(pairs, encrypted, password.as_deref(), true, &client).await?;
    if args.check_headers {
        if let Some(base) = &args.url_base {
            verify_security_headers(base, &client, !encrypted).await?;
        }
    }
    Ok(count)
}

pub fn read_password(file: Option<&Path>) -> Result<String> {
    match file {
        Some(file) => crypto::read_password_file(file),
        None => {
            if std::env::var_os("DIGEST_SITE_PASSWORD_FILE").is_none() {
                if let Ok(password) = std::env::var("DIGEST_SITE_PASSWORD") {
                    ensure!(password.chars().count() >= 16, "site password is too short");
                    return Ok(password);
                }
            }
            crypto::read_password_file(&crypto::password_file_path()?)
        }
    }
}

const LIVE_VERIFY_CONCURRENCY: usize = 8;

async fn verify_targets(
    pairs: Vec<Target>,
    encrypted: bool,
    password: Option<&str>,
    verbose: bool,
    client: &SafeHttpClient,
) -> Result<usize> {
    let check = std::sync::Mutex::new(Compare::new(encrypted, password));
    let mut failed = 0;
    let total = pairs.len();
    let mut results = stream::iter(&pairs)
        .map(|pair| {
            let check = &check;
            async move {
                let outcome: Result<usize> = async {
                    let bytes = match &pair.published {
                        Published::File(path) => fs::read(path)?,
                        Published::Url(url) => {
                            let resp = client.fetch_exact_200_no_redirect(url).await?;
                            read_bytes_limited(resp, MAX_DECOMPRESSED_BYTES).await?
                        }
                    };
                    check.lock().unwrap().page(pair, &bytes)
                }
                .await;
                (pair, outcome)
            }
        })
        .buffered(LIVE_VERIFY_CONCURRENCY);
    while let Some((pair, result)) = results.next().await {
        match result {
            Ok(size) if verbose => println!("OK  {}  ({size} bytes, exact match)", pair.published),
            Ok(_) => {}
            Err(e) if verbose => {
                failed += 1;
                eprintln!("FAIL  {}: {e:#}", pair.published);
            }
            Err(e) => return Err(e).with_context(|| format!("verify {}", pair.published)),
        }
    }
    ensure!(failed == 0, "{failed} page(s) failed");
    if verbose {
        println!(
            "all {total} page(s) {}matched plaintext",
            if encrypted { "decrypted and " } else { "" }
        );
    }
    Ok(total)
}

struct Compare<'a> {
    encrypted: bool,
    password: Option<&'a str>,
    keys: HashMap<String, [u8; KEY_LEN]>,
}

impl<'a> Compare<'a> {
    fn new(encrypted: bool, password: Option<&'a str>) -> Self {
        Self {
            encrypted,
            password,
            keys: HashMap::new(),
        }
    }

    fn page(&mut self, target: &Target, body: &[u8]) -> Result<usize> {
        let expected = fs::read(&target.plaintext)
            .with_context(|| format!("read plaintext {}", target.plaintext.display()))?;
        let (pw, rm) = prompt_ids(std::str::from_utf8(body)?);
        let decrypted;
        let encrypted = self.encrypted && !target.control;
        let actual = if encrypted {
            ensure!(pw && rm, "body is missing the password prompt");
            let html = std::str::from_utf8(body)?;
            let envelope = crypto::extract_envelope(html)?;
            let password = self.password.context("verification password is missing")?;
            decrypted = if envelope.iter == PBKDF2_ITERATIONS {
                let key = match self.keys.get(&envelope.salt) {
                    Some(key) => *key,
                    None => {
                        let salt = STANDARD
                            .decode(&envelope.salt)
                            .context("invalid encryption salt")?;
                        ensure!(
                            salt.len() == crypto::SALT_LEN,
                            "invalid encryption salt length"
                        );
                        let key = crypto::derive_key(password, &salt);
                        self.keys.insert(envelope.salt.clone(), key);
                        key
                    }
                };
                crypto::decrypt_envelope_with_key(&envelope, &key)?
            } else {
                crypto::decrypt_envelope(&envelope, password)?
            };
            decrypted.as_slice()
        } else {
            ensure!(
                !pw && !rm,
                "public page unexpectedly contains a password prompt"
            );
            body
        };
        if actual != expected {
            let diff = actual
                .iter()
                .zip(&expected)
                .position(|(a, b)| a != b)
                .unwrap_or(actual.len().min(expected.len()));
            anyhow::bail!("{} content does not match plaintext (got {} bytes, plain {} bytes, first diff at {diff})",
                if encrypted { "decrypted" } else { "published" }, actual.len(), expected.len());
        }
        Ok(expected.len())
    }
}

fn prompt_ids(html: &str) -> (bool, bool) {
    let mut pw = false;
    let mut rm = false;
    for node in html_tokens(html) {
        if let Token::StartTag(tag) = node {
            if let Some(id) = tag.attributes.get(b"id".as_slice()) {
                pw |= id.as_slice() == b"pw";
                rm |= id.as_slice() == b"rm";
            }
        }
    }
    (pw, rm)
}

#[cfg(test)]
mod verify_tests {
    use super::*;

    #[test]
    fn live_targets_orders_priority_pages_first() {
        let td = tempfile::tempdir().unwrap();
        let paths = DigestPaths::at(td.path(), chrono_tz::UTC);
        fs::create_dir_all(paths.plain.join("daily")).unwrap();
        fs::create_dir_all(paths.plain.join("zh/daily")).unwrap();
        fs::write(paths.plain.join("daily/2026-01-01.html"), "<p>a</p>").unwrap();
        fs::write(paths.plain.join("daily/2026-01-02.html"), "<p>b</p>").unwrap();
        fs::write(paths.plain.join("zh/daily/2026-01-02.html"), "<p>c</p>").unwrap();

        let base = Url::parse("https://example.org/").unwrap();
        let mut prio = BTreeSet::new();
        prio.insert(PathBuf::from("zh/daily/2026-01-02.html"));
        let targets = live_targets(&paths, &base, Some(&prio)).unwrap();
        let urls: Vec<String> = targets
            .iter()
            .map(|t| match &t.published {
                Published::Url(u) => u.path().to_owned(),
                Published::File(_) => unreachable!(),
            })
            .collect();
        assert_eq!(urls[0], "/zh/daily/2026-01-02");
        assert_eq!(urls.len(), 3);
    }
}
