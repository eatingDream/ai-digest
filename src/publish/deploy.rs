use std::{
    collections::{BTreeMap, BTreeSet},
    env, fs,
    future::Future,
    io::Read as _,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

use anyhow::{anyhow, ensure, Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use reqwest::{
    multipart::{Form, Part},
    Client, Method, StatusCode,
};
use serde_json::{json, Value};
use sha2::{Digest as _, Sha256};
use url::Url;

use super::{source::read_if_present, Trace};
use crate::{
    assets, geo,
    model::{files_under, SiteConfig, SiteContext},
    net, verify, version,
};

const CF_API: &str = "https://api.cloudflare.com/client/v4/";
const WRANGLER_VERSION: &str = "4.166.0";
const CONTROL_FILES: &[(&str, &str)] = &[
    ("_headers", "text/plain"),
    ("_redirects", "text/plain"),
    ("_worker.js", "application/javascript"),
    ("_routes.json", "application/json"),
];
const MAX_UPLOAD_BATCH_FILES: usize = 20;
const MAX_UPLOAD_BATCH_BYTES: usize = 40 * 1024 * 1024;
const MAX_PAGES_ASSET_BYTES: usize = 25 * 1024 * 1024;
const INDEXNOW_DEFAULT_ENDPOINT: &str = "https://api.indexnow.org/indexnow";
pub(super) const INDEXNOW_MAX_URLS: usize = 10_000;
const LIVE_VERIFY_INITIAL_SETTLE: Duration = Duration::from_secs(6);
const LIVE_VERIFY_BACKOFF: [Duration; 4] = [
    Duration::from_secs(5),
    Duration::from_secs(8),
    Duration::from_secs(12),
    Duration::from_secs(18),
];

pub(super) fn token() -> Result<Option<String>> {
    if let Some(token) = env::var("CLOUDFLARE_API_TOKEN")
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
    {
        return Ok(Some(token));
    }
    let path = env::var_os("CLOUDFLARE_API_TOKEN_FILE")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    let default = env::var_os("HOME")
        .or_else(|| env::var_os("USERPROFILE"))
        .map(|home| PathBuf::from(home).join(".config/ai-digest/cloudflare_token"));
    for path in path.into_iter().chain(default) {
        if let Some(contents) = read_if_present(&path)? {
            let token = contents.trim();
            if !token.is_empty() {
                return Ok(Some(token.into()));
            }
        }
    }
    Ok(None)
}

struct PagesApi<'a> {
    client: Client,
    base: Url,
    token: &'a str,
}

#[derive(Debug, thiserror::Error)]
#[error("Cloudflare Pages {method} {route} returned HTTP {status}")]
struct PagesStatus {
    method: Method,
    route: String,
    status: StatusCode,
}

impl<'a> PagesApi<'a> {
    fn new(mut base: Url, token: &'a str) -> Result<Self> {
        let loopback = loopback_base(&base);
        ensure!(
            (base.scheme() == "https" || (base.scheme() == "http" && loopback))
                && base.has_host()
                && base.username().is_empty()
                && base.password().is_none()
                && base.query().is_none()
                && base.fragment().is_none(),
            "invalid Cloudflare Pages API base"
        );
        if !base.path().ends_with('/') {
            base.set_path(&format!("{}/", base.path()));
        }
        let client = Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(120))
            .user_agent(format!("ai-digest/{}", version::VERSION))
            .build()?;
        Ok(Self {
            client,
            base,
            token,
        })
    }

    fn request(&self, method: Method, route: &str, token: &str) -> Result<reqwest::RequestBuilder> {
        Ok(self
            .client
            .request(method, self.base.join(route)?)
            .bearer_auth(token))
    }

    async fn send(
        &self,
        request: reqwest::RequestBuilder,
        method: Method,
        route: &str,
    ) -> Result<Value> {
        let res = request.send().await?;
        if !res.status().is_success() {
            return Err(PagesStatus {
                method,
                route: route.into(),
                status: res.status(),
            }
            .into());
        }
        let text = res.text().await?;
        let body = if text.trim().is_empty() {
            json!({})
        } else {
            serde_json::from_str(&text).context("invalid Cloudflare Pages API response")?
        };
        ensure!(
            body.get("success").and_then(Value::as_bool) != Some(false),
            "Cloudflare Pages API rejected {route}"
        );
        Ok(body)
    }

    async fn json(
        &self,
        method: Method,
        route: &str,
        token: &str,
        value: Option<Value>,
    ) -> Result<Value> {
        let mut request = self.request(method.clone(), route, token)?;
        if let Some(value) = value {
            request = request.json(&value);
        }
        self.send(request, method, route).await
    }
}

fn loopback_base(base: &Url) -> bool {
    matches!(base.host(), Some(url::Host::Ipv4(ip)) if ip.is_loopback())
        || matches!(base.host(), Some(url::Host::Ipv6(ip)) if ip.is_loopback())
}

fn project_route(cfg: &SiteConfig) -> Result<String> {
    ensure!(
        !cfg.account_id.is_empty()
            && cfg
                .account_id
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_')),
        "invalid or missing Cloudflare account ID"
    );
    ensure!(
        !cfg.project.is_empty()
            && cfg
                .project
                .bytes()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-'),
        "invalid or missing Cloudflare Pages project"
    );
    Ok(format!(
        "accounts/{}/pages/projects/{}",
        cfg.account_id, cfg.project
    ))
}

fn asset_mime(path: &Path) -> &'static str {
    match path.file_name().and_then(|s| s.to_str()) {
        Some("feed.xml") => return "application/atom+xml; charset=utf-8",
        Some("rss.xml") => return "application/rss+xml; charset=utf-8",
        Some("feed.json") => return "application/feed+json; charset=utf-8",
        Some("api-catalog") => {
            return r#"application/linkset+json; profile="https://www.rfc-editor.org/info/rfc9727""#
        }
        _ => {}
    }
    match path.extension().and_then(|s| s.to_str()) {
        Some("html") => "text/html; charset=utf-8",
        Some("md") => "text/markdown; charset=utf-8",
        Some("xml") => "application/xml; charset=utf-8",
        Some("json") => "application/json; charset=utf-8",
        Some("svg") => "image/svg+xml",
        Some("txt") => "text/plain; charset=utf-8",
        Some("js") => "application/javascript",
        Some("css") => "text/css; charset=utf-8",
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("webp") => "image/webp",
        _ => "application/octet-stream",
    }
}

pub fn pages_asset_key(bytes: &[u8], content_type: &str) -> String {
    let digest = Sha256::digest(bytes);
    pages_asset_key_from_digest(&digest, content_type)
}

fn pages_asset_key_from_digest(content_digest: &[u8], content_type: &str) -> String {
    let mut keyed = Sha256::new();
    keyed.update(content_digest);
    keyed.update([0u8]);
    keyed.update(content_type.as_bytes());
    hex::encode(&keyed.finalize()[..16])
}

struct AssetEntry {
    key: String,
    path: PathBuf,
    content_type: &'static str,
}

fn encoded_upload_item_bytes(encoded_len: usize, key_len: usize, content_type_len: usize) -> usize {
    encoded_len
        .saturating_add(key_len)
        .saturating_add(content_type_len)
        .saturating_add(128)
}

fn validate_upload_item_fit(raw_len: usize, item_bytes: usize, batch_limit: usize) -> Result<()> {
    ensure!(
        raw_len <= MAX_PAGES_ASSET_BYTES,
        "Pages asset exceeds 25 MiB"
    );
    ensure!(
        item_bytes.saturating_add(2) <= batch_limit,
        "Pages upload item ({item_bytes} encoded bytes) exceeds batch byte limit ({batch_limit})"
    );
    Ok(())
}

fn hash_file_bounded(path: &Path, rel: &str) -> Result<([u8; 32], usize)> {
    let mut file = fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    let mut total = 0usize;
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        total = total.saturating_add(n);
        ensure!(
            total <= MAX_PAGES_ASSET_BYTES,
            "Pages asset exceeds 25 MiB: {rel}"
        );
        hasher.update(&buf[..n]);
    }
    Ok((hasher.finalize().into(), total))
}

fn build_manifest(
    public: &Path,
) -> Result<(BTreeMap<String, String>, BTreeMap<String, AssetEntry>)> {
    let mut manifest = BTreeMap::new();
    let mut dedup = BTreeMap::<([u8; 32], &'static str), String>::new();
    let mut assets = BTreeMap::new();
    for path in files_under(public)? {
        let relative = path.strip_prefix(public)?;
        let rel = relative.to_str().context("invalid Pages asset path")?;
        if CONTROL_FILES.iter().any(|(name, _)| rel == *name) {
            continue;
        }
        let (digest, byte_len) = hash_file_bounded(&path, rel)?;
        let content_type = asset_mime(relative);
        let key = match dedup.get(&(digest, content_type)) {
            Some(existing) => existing.clone(),
            None => {
                let key = pages_asset_key_from_digest(&digest, content_type);
                let estimated_encoded = byte_len.div_ceil(3).saturating_mul(4);
                let estimated_item =
                    encoded_upload_item_bytes(estimated_encoded, key.len(), content_type.len());
                validate_upload_item_fit(byte_len, estimated_item, MAX_UPLOAD_BATCH_BYTES)
                    .with_context(|| format!("Pages asset {rel}"))?;
                assets.insert(
                    key.clone(),
                    AssetEntry {
                        key: key.clone(),
                        path: path.clone(),
                        content_type,
                    },
                );
                dedup.insert((digest, content_type), key.clone());
                key
            }
        };
        manifest.insert(format!("/{rel}"), key);
    }
    ensure!(!manifest.is_empty(), "no Pages assets to upload");
    ensure!(
        manifest.len() <= 20_000,
        "Pages asset manifest exceeds 20000 entries"
    );
    Ok((manifest, assets))
}

pub async fn deploy_via_pages_api(
    base: Url,
    cfg: &SiteConfig,
    public: &Path,
    token: &str,
    message: &str,
) -> Result<Value> {
    let api = PagesApi::new(base, token)?;
    direct_deploy(&api, cfg, public, message).await
}

async fn direct_deploy(
    api: &PagesApi<'_>,
    cfg: &SiteConfig,
    public: &Path,
    message: &str,
) -> Result<Value> {
    let project = project_route(cfg)?;
    let (manifest, assets) = build_manifest(public)?;
    let token_route = format!("{project}/upload-token");
    let result = match api.json(Method::GET, &token_route, api.token, None).await {
        Ok(result) => result,
        Err(error)
            if error
                .downcast_ref::<PagesStatus>()
                .is_some_and(|e| e.status == StatusCode::NOT_FOUND) =>
        {
            let create = format!("accounts/{}/pages/projects", cfg.account_id);
            api.json(
                Method::POST,
                &create,
                api.token,
                Some(json!({"name": cfg.project, "production_branch": "main"})),
            )
            .await?;
            api.json(Method::GET, &token_route, api.token, None).await?
        }
        Err(error) => return Err(error),
    };
    let result = &result["result"];
    let upload_token = result["jwt"]
        .as_str()
        .or_else(|| result["token"].as_str())
        .or_else(|| result.as_str())
        .filter(|s| !s.is_empty())
        .context("Pages API did not return an upload credential")?;
    let hashes: Vec<_> = assets.keys().cloned().collect();
    let result = api
        .json(
            Method::POST,
            "pages/assets/check-missing",
            upload_token,
            Some(json!({"hashes": hashes})),
        )
        .await;
    let missing: Vec<_> = result
        .ok()
        .and_then(|body| {
            let result = body.get("result").unwrap_or(&body);
            let list = result.as_array().or_else(|| result["hashes"].as_array())?;
            Some(
                list.iter()
                    .filter_map(|v| v.as_str().or_else(|| v["hash"].as_str()).map(str::to_owned))
                    .collect(),
            )
        })
        .unwrap_or_else(|| hashes.clone());
    let mut uploaded = BTreeSet::new();
    let mut batch = Vec::new();
    let mut batch_bytes = 2usize;
    for key in &missing {
        if !uploaded.insert(key.as_str()) {
            continue;
        }
        let Some(spec) = assets.get(key) else {
            continue;
        };
        let bytes = fs::read(&spec.path)?;
        let encoded = STANDARD.encode(&bytes);
        let item_bytes =
            encoded_upload_item_bytes(encoded.len(), spec.key.len(), spec.content_type.len());
        validate_upload_item_fit(bytes.len(), item_bytes, MAX_UPLOAD_BATCH_BYTES)?;
        if !batch.is_empty()
            && (batch.len() >= MAX_UPLOAD_BATCH_FILES
                || batch_bytes.saturating_add(item_bytes) > MAX_UPLOAD_BATCH_BYTES)
        {
            api.json(
                Method::POST,
                "pages/assets/upload",
                upload_token,
                Some(json!(batch)),
            )
            .await?;
            batch.clear();
            batch_bytes = 2;
        }
        batch_bytes = batch_bytes.saturating_add(item_bytes);
        batch.push(json!({
            "key": spec.key,
            "value": encoded,
            "base64": true,
            "metadata": {"contentType": spec.content_type}
        }));
    }
    if !batch.is_empty() {
        api.json(
            Method::POST,
            "pages/assets/upload",
            upload_token,
            Some(json!(batch)),
        )
        .await?;
    }
    let _ = api
        .json(
            Method::POST,
            "pages/assets/upsert-hashes",
            upload_token,
            Some(json!({"hashes": hashes})),
        )
        .await;
    let manifest = Part::text(serde_json::to_string(&manifest)?).mime_str("application/json")?;
    let mut form = Form::new()
        .part("manifest", manifest)
        .text("branch", "main")
        .text("commit_message", message.to_owned());
    for (name, mime) in CONTROL_FILES {
        let path = public.join(name);
        if path.is_file() {
            let file = Part::bytes(fs::read(path)?)
                .file_name(*name)
                .mime_str(mime)?;
            form = form.part(*name, file);
        } else {
            ensure!(*name != "_headers", "missing finalized _headers");
        }
    }
    let route = format!("{project}/deployments");
    let request = api
        .request(Method::POST, &route, api.token)?
        .multipart(form);
    let mut result = api.send(request, Method::POST, &route).await?;
    if let Some(data) = result.as_object_mut() {
        data.insert("via".into(), json!("pages-api"));
    }
    Ok(result)
}

async fn wrangler(ctx: &SiteContext, token: &str, message: &str, log: &mut Trace) -> Result<Value> {
    let version = env::var("WRANGLER_VERSION").unwrap_or_else(|_| WRANGLER_VERSION.into());
    ensure!(
        !version.is_empty()
            && version
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'.')),
        "invalid WRANGLER_VERSION"
    );
    let out = ctx.paths.public.canonicalize()?;
    let mut command = tokio::process::Command::new("npx");
    command
        .args(["--yes", &format!("wrangler@{version}"), "pages", "deploy"])
        .arg(out)
        .args([
            "--project-name",
            &ctx.config.project,
            "--branch",
            "main",
            "--commit-dirty=true",
            "--commit-message",
            message,
        ])
        .current_dir(&ctx.root)
        .env("CLOUDFLARE_API_TOKEN", token)
        .env("CLOUDFLARE_ACCOUNT_ID", &ctx.config.account_id)
        .env("WRANGLER_SEND_METRICS", "false")
        .env("CI", "true")
        .stdin(Stdio::null())
        .kill_on_drop(true);
    let result = tokio::time::timeout(Duration::from_secs(420), command.output())
        .await
        .context("Wrangler deploy timed out")??;
    let trace = format!(
        "{}\n{}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    )
    .replace(token, "***");
    log.detail(&trace)?;
    let low = trace.to_ascii_lowercase();
    let uploaded = (low.contains("success! uploaded") || low.contains("deployment complete"))
        && (low.contains("cache/wrangler") || low.contains("permission error occurred"));
    ensure!(
        result.status.success() || uploaded,
        "Wrangler Pages deploy exited {}",
        result.status
    );
    let url = trace.split_whitespace().rfind(|s| {
        s.starts_with("https://") && (s.contains("pages.dev") || s.contains(&ctx.config.domain))
    });
    Ok(json!({"via": "wrangler", "result": {"url": url}}))
}

pub(super) fn deploy_preconditions(cfg: &SiteConfig) -> Result<Url> {
    ensure!(
        cfg.platform.eq_ignore_ascii_case("pages"),
        "unsupported publish platform: {}",
        cfg.platform
    );
    project_route(cfg)?;
    let base: Url = env::var("DIGEST_CF_API_BASE")
        .unwrap_or_else(|_| CF_API.into())
        .parse()?;
    ensure!(
        !assets::USING_WEB_STUBS || loopback_base(&base),
        "live deployments require built web assets"
    );
    let _ = PagesApi::new(base.clone(), "check")?;
    Ok(base)
}

pub(super) async fn deploy(
    ctx: &SiteContext,
    token: &str,
    message: &str,
    bind_domain: bool,
    log: &mut Trace,
) -> Result<Value> {
    let cfg = &ctx.config;
    let base = deploy_preconditions(cfg)?;
    let api = PagesApi::new(base, token)?;
    let result = match direct_deploy(&api, cfg, &ctx.paths.public, message).await {
        Ok(response) => Ok(response),
        Err(error) => {
            log.line(format!("Pages API failed: {error:#}. Trying Wrangler."))?;
            wrangler(ctx, token, message, log)
                .await
                .with_context(|| format!("direct upload also failed: {error:#}"))
        }
    }?;
    if bind_domain && cfg.domain != SiteConfig::default().domain {
        if let Err(error) = attach_domain(&api, cfg).await {
            log.line(format!("custom domain attachment: {error:#}"))?;
        }
    }
    Ok(result)
}

async fn attach_domain(api: &PagesApi<'_>, cfg: &SiteConfig) -> Result<()> {
    let origin = Url::parse(&geo::site_origin(&cfg.domain))?;
    let domain = origin
        .domain()
        .context("Pages custom domain requires a DNS name")?;
    let route = format!("{}/domains", project_route(cfg)?);
    let existing = api.json(Method::GET, &route, api.token, None).await?;
    let attached = existing["result"]
        .as_array()
        .context("invalid Pages custom domain listing")?
        .iter()
        .any(|row| row["name"].as_str().or_else(|| row["domain"].as_str()) == Some(domain));
    if !attached {
        api.json(
            Method::POST,
            &route,
            api.token,
            Some(json!({"name": domain})),
        )
        .await?;
    }
    Ok(())
}

pub(super) async fn submit_indexnow(
    cfg: &SiteConfig,
    origin: &str,
    canonical_urls: &[String],
) -> Result<u16> {
    let endpoint_raw = env::var("DIGEST_INDEXNOW_ENDPOINT")
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| INDEXNOW_DEFAULT_ENDPOINT.to_owned());
    let endpoint = Url::parse(&endpoint_raw).context("invalid DIGEST_INDEXNOW_ENDPOINT")?;
    submit_indexnow_to(cfg, endpoint, origin, canonical_urls).await
}

async fn submit_indexnow_to(
    cfg: &SiteConfig,
    endpoint: Url,
    origin: &str,
    canonical_urls: &[String],
) -> Result<u16> {
    let loopback = loopback_base(&endpoint);
    ensure!(
        (endpoint.scheme() == "https" || (endpoint.scheme() == "http" && loopback))
            && endpoint.has_host()
            && endpoint.username().is_empty()
            && endpoint.password().is_none()
            && endpoint.fragment().is_none(),
        "invalid IndexNow endpoint"
    );
    let mut builder = Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(10))
        .user_agent(format!("ai-digest/{}", version::VERSION));
    if !loopback {
        net::validate_target(&endpoint)?;
        if let Some(url::Host::Domain(host)) = endpoint.host() {
            let port = endpoint
                .port_or_known_default()
                .context("missing IndexNow endpoint port")?;
            let addrs = tokio::time::timeout(
                Duration::from_secs(5),
                tokio::net::lookup_host((host, port)),
            )
            .await
            .context("IndexNow DNS lookup timed out")??;
            let mut selected = None;
            for addr in addrs {
                ensure!(
                    net::is_public_ip(addr.ip()),
                    "IndexNow endpoint resolved to a non-public IP"
                );
                selected.get_or_insert(addr);
            }
            let pinned = selected.context("IndexNow DNS returned no addresses")?;
            builder = builder.resolve(host, pinned);
        }
    }
    let origin_url = Url::parse(origin).context("invalid site origin")?;
    let host = origin_url
        .host_str()
        .context("missing host in site origin")?;
    let urls: Vec<&str> = canonical_urls
        .iter()
        .take(INDEXNOW_MAX_URLS)
        .map(String::as_str)
        .collect();
    let payload = json!({
        "host": host,
        "key": cfg.indexnow_key,
        "keyLocation": format!("{origin}/{}.txt", cfg.indexnow_key),
        "urlList": urls,
    });
    let res = builder
        .build()?
        .post(endpoint)
        .json(&payload)
        .send()
        .await
        .map_err(|e| anyhow::anyhow!("IndexNow request failed: {}", e.without_url()))?;
    let status = res.status();
    ensure!(
        status.is_success(),
        "IndexNow endpoint returned HTTP {}",
        status.as_u16()
    );
    Ok(status.as_u16())
}

pub(super) async fn verify_live(
    ctx: &SiteContext,
    deployment: &Value,
    password: Option<&str>,
    changed: &BTreeSet<PathBuf>,
    log: &mut Trace,
) -> Result<usize> {
    let result = &deployment["result"];
    let host = if ctx.config.domain == SiteConfig::default().domain {
        result["url"]
            .as_str()
            .or_else(|| result["aliases"].get(0)?.as_str())
            .map(str::to_owned)
            .unwrap_or_else(|| geo::site_origin(&ctx.config.domain))
    } else {
        geo::site_origin(&ctx.config.domain)
    };
    let base = Url::parse(&host)?;
    let priority = (!changed.is_empty()).then_some(changed);
    verify_live_with_retry(
        LIVE_VERIFY_INITIAL_SETTLE,
        &LIVE_VERIFY_BACKOFF,
        log,
        |_attempt| {
            verify::verify_url_base_prioritized(
                &ctx.paths,
                &base,
                ctx.config.encrypt,
                password,
                priority,
            )
        },
        tokio::time::sleep,
    )
    .await
}

async fn verify_live_with_retry<Probe, ProbeFut, Sleep, SleepFut>(
    initial_settle: Duration,
    backoff: &[Duration],
    log: &mut Trace,
    mut probe: Probe,
    mut sleep: Sleep,
) -> Result<usize>
where
    Probe: FnMut(usize) -> ProbeFut,
    ProbeFut: Future<Output = Result<usize>>,
    Sleep: FnMut(Duration) -> SleepFut,
    SleepFut: Future<Output = ()>,
{
    if !initial_settle.is_zero() {
        log.detail(format!(
            "live verify: waiting {initial_settle:?} for edge propagation"
        ))?;
        sleep(initial_settle).await;
    }
    let total_attempts = backoff.len() + 1;
    let mut last = anyhow!("live verification did not start");
    for attempt in 1..=total_attempts {
        match probe(attempt).await {
            Ok(count) => return Ok(count),
            Err(e) => {
                log.detail(format!("live verify attempt {attempt}: {e:#}"))?;
                last = e;
            }
        }
        if let Some(&delay) = backoff.get(attempt - 1) {
            if !delay.is_zero() {
                sleep(delay).await;
            }
        }
    }
    Err(last).context("live verification failed")
}

#[cfg(test)]
mod upload_tests {
    use super::*;

    #[test]
    fn upload_item_fit_enforces_single_asset_and_batch_caps() {
        let max_encoded = MAX_PAGES_ASSET_BYTES.div_ceil(3) * 4;
        let max_item = encoded_upload_item_bytes(max_encoded, 32, 32);
        assert!(
            validate_upload_item_fit(MAX_PAGES_ASSET_BYTES, max_item, MAX_UPLOAD_BATCH_BYTES)
                .is_ok()
        );
        let over_raw = MAX_PAGES_ASSET_BYTES + 1;
        assert!(validate_upload_item_fit(over_raw, max_item, MAX_UPLOAD_BATCH_BYTES).is_err());
        assert!(validate_upload_item_fit(1024, 2048, 2048).is_err());
        assert!(validate_upload_item_fit(1024, 2046, 2048).is_ok());
    }

    #[tokio::test]
    async fn submit_indexnow_to_redacts_endpoint_url_on_transport_error() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);

        let cfg = SiteConfig {
            indexnow_key: "a".repeat(16),
            ..SiteConfig::default()
        };
        let secret_token = "supersecretquerytoken99";
        let endpoint = Url::parse(&format!(
            "http://127.0.0.1:{port}/indexnow?token={secret_token}"
        ))
        .unwrap();
        let err = submit_indexnow_to(
            &cfg,
            endpoint,
            "https://ai.example.org",
            &["https://ai.example.org/".to_owned()],
        )
        .await
        .unwrap_err();
        let msg = format!("{err:#}");
        assert!(
            msg.contains("IndexNow request failed:"),
            "unexpected error message: {msg}"
        );
        assert!(
            !msg.contains(secret_token) && !msg.contains("?token="),
            "IndexNow transport error must not leak endpoint URL/query: {msg}"
        );
    }
}

#[cfg(test)]
mod live_verify_tests {
    use std::{
        cell::RefCell,
        io::{Seek as _, SeekFrom},
    };

    use super::*;

    fn test_trace() -> Trace {
        Trace {
            file: Some(tempfile::tempfile().unwrap()),
            verbose: false,
        }
    }

    fn read_trace(log: &mut Trace) -> String {
        let file = log.file.as_mut().unwrap();
        file.seek(SeekFrom::Start(0)).unwrap();
        let mut out = String::new();
        file.read_to_string(&mut out).unwrap();
        out
    }

    #[test]
    fn live_verify_schedule_has_initial_settle_and_widened_propagation_window() {
        assert_eq!(LIVE_VERIFY_INITIAL_SETTLE, Duration::from_secs(6));
        assert_eq!(
            LIVE_VERIFY_BACKOFF,
            [
                Duration::from_secs(5),
                Duration::from_secs(8),
                Duration::from_secs(12),
                Duration::from_secs(18),
            ]
        );
        assert_eq!(LIVE_VERIFY_BACKOFF.len() + 1, 5);
        assert!(LIVE_VERIFY_BACKOFF.windows(2).all(|w| w[0] < w[1]));
        let total_window =
            LIVE_VERIFY_INITIAL_SETTLE + LIVE_VERIFY_BACKOFF.iter().copied().sum::<Duration>();
        assert_eq!(total_window, Duration::from_secs(49));
    }

    #[tokio::test]
    async fn live_verify_waits_initial_settle_before_first_attempt() {
        let mut log = test_trace();
        let events = RefCell::new(Vec::new());

        let count = verify_live_with_retry(
            LIVE_VERIFY_INITIAL_SETTLE,
            &LIVE_VERIFY_BACKOFF,
            &mut log,
            |attempt| {
                events.borrow_mut().push(format!("probe:{attempt}"));
                async { Ok(12) }
            },
            |delay| {
                events.borrow_mut().push(format!("sleep:{delay:?}"));
                async {}
            },
        )
        .await
        .unwrap();

        assert_eq!(count, 12);
        assert_eq!(*events.borrow(), vec!["sleep:6s", "probe:1"]);
        let trace = read_trace(&mut log);
        assert!(
            trace.contains("live verify: waiting 6s for edge propagation"),
            "missing settle trace line: {trace}"
        );
    }

    #[tokio::test]
    async fn live_verify_retries_with_widened_backoff_until_success() {
        let mut log = test_trace();
        let events = RefCell::new(Vec::new());

        let count = verify_live_with_retry(
            LIVE_VERIFY_INITIAL_SETTLE,
            &LIVE_VERIFY_BACKOFF,
            &mut log,
            |attempt| {
                events.borrow_mut().push(format!("probe:{attempt}"));
                async move {
                    if attempt < 4 {
                        Err(anyhow!("stale edge cache on attempt {attempt}"))
                    } else {
                        Ok(7)
                    }
                }
            },
            |delay| {
                events.borrow_mut().push(format!("sleep:{delay:?}"));
                async {}
            },
        )
        .await
        .unwrap();

        assert_eq!(count, 7);
        assert_eq!(
            *events.borrow(),
            vec![
                "sleep:6s",
                "probe:1",
                "sleep:5s",
                "probe:2",
                "sleep:8s",
                "probe:3",
                "sleep:12s",
                "probe:4",
            ]
        );
        let trace = read_trace(&mut log);
        assert!(trace.contains("live verify attempt 1: stale edge cache on attempt 1"));
        assert!(trace.contains("live verify attempt 3: stale edge cache on attempt 3"));
        assert!(!trace.contains("live verify attempt 4:"));
    }

    #[tokio::test]
    async fn live_verify_exhausts_attempts_without_trailing_sleep() {
        let mut log = test_trace();
        let events = RefCell::new(Vec::new());

        let err = verify_live_with_retry(
            LIVE_VERIFY_INITIAL_SETTLE,
            &LIVE_VERIFY_BACKOFF,
            &mut log,
            |attempt| {
                events.borrow_mut().push(format!("probe:{attempt}"));
                async move { Err(anyhow!("edge returned 404 on attempt {attempt}")) }
            },
            |delay| {
                events.borrow_mut().push(format!("sleep:{delay:?}"));
                async {}
            },
        )
        .await
        .unwrap_err();

        assert_eq!(
            *events.borrow(),
            vec![
                "sleep:6s",
                "probe:1",
                "sleep:5s",
                "probe:2",
                "sleep:8s",
                "probe:3",
                "sleep:12s",
                "probe:4",
                "sleep:18s",
                "probe:5",
            ]
        );
        let rendered = format!("{err:#}");
        assert!(
            rendered.contains("live verification failed")
                && rendered.contains("edge returned 404 on attempt 5"),
            "unexpected error chain: {rendered}"
        );
    }

    #[tokio::test]
    async fn live_verify_skips_initial_sleep_when_zero() {
        let mut log = test_trace();
        let events = RefCell::new(Vec::new());

        let count = verify_live_with_retry(
            Duration::ZERO,
            &[Duration::from_secs(2)],
            &mut log,
            |attempt| {
                events.borrow_mut().push(format!("probe:{attempt}"));
                async move {
                    if attempt == 1 {
                        Err(anyhow!("transient 404"))
                    } else {
                        Ok(3)
                    }
                }
            },
            |delay| {
                events.borrow_mut().push(format!("sleep:{delay:?}"));
                async {}
            },
        )
        .await
        .unwrap();

        assert_eq!(count, 3);
        assert_eq!(*events.borrow(), vec!["probe:1", "sleep:2s", "probe:2"]);
        let trace = read_trace(&mut log);
        assert!(
            !trace.contains("waiting"),
            "zero initial settle must not log a wait: {trace}"
        );
    }
}
