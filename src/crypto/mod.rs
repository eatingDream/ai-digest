pub mod csp;
pub mod privacy;

pub use csp::{
    assert_csp_policy_matches, collect_script_hashes, expected_security_headers, extract_envelope,
    finalize_csp_headers, script_hash, ScriptAllowlist,
};
pub use privacy::{
    assert_encrypted_shell, assert_no_plaintext_leak, assert_public_is_encrypted,
    assert_public_is_encrypted_with, assert_public_matches_plain, iter_plain_files,
    iter_unencrypted_public, matches_shell_template, privacy_scan, privacy_scan_with_patterns,
    PRIVACY_PATTERNS,
};

pub(crate) use csp::{
    collect_page_csp_hashes, finalize_csp_headers_cached, is_header_route_line,
    validate_header_removal,
};
pub(crate) use privacy::{assert_public_matches_plain_subset, matching_pages, PrivacyScanner};

use std::{
    collections::{BTreeMap, BTreeSet},
    env, fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::LazyLock,
};

use aes_gcm::{
    aead::{Aead, KeyInit},
    Aes256Gcm, Nonce,
};
use anyhow::{anyhow, bail, ensure, Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use flate2::{bufread::GzDecoder, Compression, GzBuilder};
use rand::{rngs::OsRng, RngCore};
use regex::Regex;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

use crate::{
    assets,
    i18n::{self, Lang},
    model::{
        atomic_write_text, escape_json_for_script, html_escape as esc, normalized_safe_url,
        parallel_try_map, sha256_hex, stage_write_text, strip_marked, DigestPaths, FileLock,
        LangAlt,
    },
};
use csp::{control_page, html_files};

pub const PBKDF2_ITERATIONS: u32 = 600_000;
const _: () = assert!(PBKDF2_ITERATIONS == 600_000);

pub const SALT_LEN: usize = 16;
pub const NONCE_LEN: usize = 12;
pub const KEY_LEN: usize = 32;
pub const MAX_INLINE_JS_BYTES: usize = 30 * 1024;
pub const MAX_DECOMPRESSED_BYTES: usize = 32 * 1024 * 1024;
pub(super) const ENVELOPE_SLOT: &str = "__ENCRYPT_CFG_JSON__";
pub(super) const EXECUTABLE_ASSETS: &[&str] = &[
    assets::BOOT_JS,
    assets::READER_JS,
    assets::INDEX_JS,
    assets::UNLOCK_JS,
    assets::LOCK_JS,
];

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Envelope {
    pub v: u8,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub z: Option<String>,
    pub iter: u32,
    pub salt: String,
    pub iv: String,
    pub ct: String,
}

pub fn derive_key(password: &str, salt: &[u8]) -> [u8; KEY_LEN] {
    derive(password, salt, PBKDF2_ITERATIONS)
}

fn derive(password: &str, salt: &[u8], iterations: u32) -> [u8; KEY_LEN] {
    let mut key = [0; KEY_LEN];
    pbkdf2::pbkdf2_hmac::<Sha256>(password.as_bytes(), salt, iterations, &mut key);
    key
}

pub fn encrypt_payload(plain: &[u8], key: &[u8; KEY_LEN], salt: &[u8]) -> Result<Envelope> {
    let mut nonce = [0; NONCE_LEN];
    OsRng
        .try_fill_bytes(&mut nonce)
        .map_err(|_| anyhow!("cannot generate encryption nonce"))?;
    encrypt_payload_with_nonce(plain, key, salt, nonce)
}

pub fn encrypt_payload_with_nonce(
    plain: &[u8],
    key: &[u8; KEY_LEN],
    salt: &[u8],
    nonce: [u8; NONCE_LEN],
) -> Result<Envelope> {
    ensure!(salt.len() == SALT_LEN, "invalid encryption salt length");
    let mut encoder = GzBuilder::new()
        .mtime(0)
        .write(Vec::new(), Compression::best());
    encoder.write_all(plain)?;
    let compressed = encoder.finish()?;
    let cipher = Aes256Gcm::new(key.into());
    let ct = cipher
        .encrypt(&Nonce::from(nonce), compressed.as_slice())
        .map_err(|_| anyhow!("AES-GCM encryption failed"))?;
    Ok(Envelope {
        v: 2,
        z: Some("gzip".into()),
        iter: PBKDF2_ITERATIONS,
        salt: STANDARD.encode(salt),
        iv: STANDARD.encode(nonce),
        ct: STANDARD.encode(ct),
    })
}

pub(super) fn check_envelope(envelope: &Envelope) -> Result<(Vec<u8>, [u8; NONCE_LEN], Vec<u8>)> {
    match (envelope.v, envelope.z.as_deref()) {
        (1, None) | (2, Some("gzip")) => {}
        (1, Some(_)) => bail!("unexpected compression field in v1 encryption envelope"),
        (2, _) => bail!("unexpected encryption compression"),
        _ => bail!("unsupported encryption envelope version"),
    }
    ensure!(
        envelope.iter == PBKDF2_ITERATIONS,
        "unexpected PBKDF2 iteration count"
    );
    let salt = STANDARD
        .decode(&envelope.salt)
        .context("invalid encryption salt")?;
    ensure!(salt.len() == SALT_LEN, "invalid encryption salt length");
    let iv = STANDARD
        .decode(&envelope.iv)
        .context("invalid encryption nonce")?
        .try_into()
        .map_err(|_| anyhow!("invalid encryption nonce length"))?;
    let ct = STANDARD
        .decode(&envelope.ct)
        .context("invalid ciphertext")?;
    ensure!(ct.len() >= 16, "ciphertext is too short");
    Ok((salt, iv, ct))
}

pub fn decrypt_envelope(envelope: &Envelope, passphrase: &str) -> Result<Vec<u8>> {
    let (salt, iv, ct) = check_envelope(envelope)?;
    decrypt_payload(
        envelope.v,
        &derive(passphrase, &salt, envelope.iter),
        iv,
        &ct,
    )
}

pub fn decrypt_envelope_with_key(envelope: &Envelope, key: &[u8; KEY_LEN]) -> Result<Vec<u8>> {
    let (_, iv, ct) = check_envelope(envelope)?;
    decrypt_payload(envelope.v, key, iv, &ct)
}

fn decrypt_payload(
    version: u8,
    key: &[u8; KEY_LEN],
    iv: [u8; NONCE_LEN],
    ct: &[u8],
) -> Result<Vec<u8>> {
    let packed = Aes256Gcm::new(key.into())
        .decrypt(&Nonce::from(iv), ct)
        .map_err(|_| anyhow!("AES-GCM authentication failed"))?;
    if version == 1 {
        ensure!(
            packed.len() <= MAX_DECOMPRESSED_BYTES,
            "decrypted payload exceeds size limit"
        );
        return Ok(packed);
    }
    let mut decoder = GzDecoder::new(packed.as_slice());
    let mut plain = Vec::new();
    (&mut decoder)
        .take((MAX_DECOMPRESSED_BYTES as u64) + 1)
        .read_to_end(&mut plain)
        .context("invalid v2 gzip payload")?;
    ensure!(
        plain.len() <= MAX_DECOMPRESSED_BYTES,
        "decompressed payload exceeds size limit"
    );
    ensure!(
        decoder.into_inner().is_empty(),
        "trailing bytes in gzip payload"
    );
    Ok(plain)
}

fn secret_path(var: &str, basename: &str) -> Result<PathBuf> {
    if let Some(path) = env::var_os(var).filter(|value| !value.is_empty()) {
        return Ok(path.into());
    }
    let home = env::var_os("HOME")
        .or_else(|| env::var_os("USERPROFILE"))
        .context("home directory unavailable")?;
    Ok(PathBuf::from(home).join(".config/ai-digest").join(basename))
}

pub fn password_file_path() -> Result<PathBuf> {
    secret_path("DIGEST_SITE_PASSWORD_FILE", "site-password")
}

pub fn salt_file_path() -> Result<PathBuf> {
    secret_path("DIGEST_SITE_SALT_FILE", "site-salt")
}

fn read_secret_file(path: &Path) -> Result<String> {
    let metadata = fs::symlink_metadata(path)?;
    ensure!(metadata.is_file(), "secret path must be a regular file");
    let mut file = fs::File::open(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        ensure!(
            file.metadata()?.permissions().mode() & 0o777 == 0o600,
            "secret file must have mode 0600"
        );
    }
    let mut contents = String::new();
    file.read_to_string(&mut contents)
        .context("secret file is not readable UTF-8")?;
    Ok(contents)
}

pub fn write_secret_file(path: &Path, data: &str) -> Result<()> {
    let dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    fs::create_dir_all(dir)?;
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.as_file()
            .set_permissions(fs::Permissions::from_mode(0o600))?;
    }
    file.write_all(data.as_bytes())?;
    file.as_file().sync_all()?;
    file.persist(path)?;
    Ok(())
}

pub fn read_password_file(path: &Path) -> Result<String> {
    let raw = read_secret_file(path)?;
    let password = raw
        .strip_suffix("\r\n")
        .or_else(|| raw.strip_suffix('\n'))
        .unwrap_or(&raw);
    ensure!(password.chars().count() >= 16, "password file is too short");
    Ok(password.into())
}

pub fn load_or_create_salt(path: &Path) -> Result<Vec<u8>> {
    let mut lock_path = path.as_os_str().to_owned();
    lock_path.push(".lock");
    let _lock = FileLock::acquire(Path::new(&lock_path))?;
    match fs::symlink_metadata(path) {
        Ok(_) => {
            let raw = read_secret_file(path)?;
            let salt = hex::decode(raw.split_ascii_whitespace().collect::<String>())
                .context("invalid hex in salt file")?;
            ensure!(salt.len() == SALT_LEN, "invalid salt file length");
            Ok(salt)
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            let mut salt = vec![0; SALT_LEN];
            OsRng
                .try_fill_bytes(&mut salt)
                .map_err(|_| anyhow!("cannot generate encryption salt"))?;
            write_secret_file(path, &format!("{}\n", hex::encode(&salt)))?;
            Ok(salt)
        }
        Err(e) => Err(e.into()),
    }
}

pub fn inject_lock_ui_html(html: &str, lang: Lang) -> String {
    static TARGET: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?i)<button\b[^>]*class\s*=\s*["'][^"']*\btheme-btn\b[^"']*["'][^>]*>|</nav\s*>|</header\s*>|</body\s*>"#).unwrap()
    });
    static LEGACY_BUTTON: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?is)<button\b[^>]*\bdata-lock\b[^>]*>.*?</button>").unwrap()
    });
    static TOP: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?is)<nav\b[^>]*class=["']issue-nav\s+top["'][^>]*>.*?</nav\s*>"#).unwrap()
    });
    static DOC_LANG: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"(?i)<html\b[^>]*\blang=["']([^"']+)"#).unwrap());
    static PANE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"(?i)<div\s+class="lang-pane\s+lang-(zh|en)""#).unwrap());
    static BODY: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)</body\s*>").unwrap());

    let mut clean = ["digest-lock", "digest-lock-btn", "digest-lock-js"]
        .iter()
        .fold(html.to_owned(), |doc, mark| strip_marked(&doc, mark));
    clean = LEGACY_BUTTON.replace_all(&clean, "").into_owned();
    let lang = DOC_LANG
        .captures(&clean)
        .and_then(|m| i18n::normalize_lang(&m[1]).ok())
        .unwrap_or(lang);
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
    let mut positions = Vec::new();
    if panes.len() == 2 {
        let split = panes[1].0;
        for (fragment, offset, lg) in [
            (&clean[..split], 0, panes[0].1),
            (&clean[split..], split, panes[1].1),
        ] {
            if let Some(pos) = lock_button_pos(fragment, &TARGET, &TOP) {
                positions.push((pos + offset, lg));
            }
        }
    } else if let Some(pos) = lock_button_pos(&clean, &TARGET, &TOP) {
        positions.push((pos, lang));
    }
    for (pos, lg) in positions.into_iter().rev() {
        let button = format!(
            r#"<!-- digest-lock-btn:start --><button type="button" class="ctrl-btn lock-btn" data-lock aria-label="{}" title="{}">{}</button><!-- digest-lock-btn:end -->"#,
            esc(i18n::t(lg, "lock_title")),
            esc(i18n::t(lg, "lock_title")),
            esc(i18n::t(lg, "lock"))
        );
        clean.insert_str(pos, &button);
    }
    let script = format!(
        "<!-- digest-lock:start --><script>{}</script><!-- digest-lock:end -->",
        assets::LOCK_JS
    );
    if let Some(pos) = BODY.find(&clean).map(|m| m.start()) {
        clean.insert_str(pos, &script);
    } else {
        clean.push_str(&script);
    }
    clean
}

fn lock_button_pos(html: &str, target: &Regex, top: &Regex) -> Option<usize> {
    let mut fallback = None;
    for m in target.find_iter(html) {
        let text = m.as_str().to_ascii_lowercase();
        if text.starts_with("<button") {
            return html[m.end()..]
                .to_ascii_lowercase()
                .find("</button>")
                .map(|i| m.end() + i + "</button>".len())
                .or(Some(m.start()));
        }
        if fallback.is_none() && text.starts_with("</header") {
            fallback = Some(m.start());
        }
        if fallback.is_none() && text.starts_with("</body") {
            fallback = Some(m.start());
        }
    }
    top.find(html)
        .and_then(|m| {
            m.as_str()
                .to_ascii_lowercase()
                .rfind("</nav")
                .map(|n| n + m.start())
        })
        .or(fallback)
}

#[derive(Clone, Copy, Default)]
pub struct UnlockOptions<'a> {
    pub lang: Lang,
    pub legacy_template: Option<&'a str>,
    pub lang_alt: Option<&'a LangAlt>,
    pub relative_page: &'a str,
    pub demo_password: Option<&'a str>,
}

fn lang_switch(options: UnlockOptions<'_>) -> String {
    let Some(alt) = options.lang_alt else {
        return String::new();
    };
    let rel = options.relative_page.trim_matches('/');
    let rel = rel.strip_suffix(".html").unwrap_or(rel);
    let rel = if rel == "index" {
        ""
    } else {
        rel.strip_suffix("/index").unwrap_or(rel)
    };
    let Some(href) = normalized_safe_url(&format!("{}{rel}", alt.base)) else {
        return String::new();
    };
    let lang = alt.lang;
    format!(
        r#"<a class="lang-alt" href="{}" hreflang="{lang}" lang="{lang}">{}</a>"#,
        esc(&href),
        esc(i18n::t(lang, "lang_name"))
    )
}

fn demo_hint(options: UnlockOptions<'_>) -> String {
    options.demo_password.map_or_else(String::new, |pass| {
        let label = esc(i18n::t(options.lang, "pw_demo_hint"))
            .replace("{pw}", &format!("<code>{}</code>", esc(pass)));
        format!(r#"<p class="demo-hint">{label}</p>"#)
    })
}

pub fn wrap_encrypted(
    plain: &[u8],
    key: &[u8; KEY_LEN],
    salt: &[u8],
    options: UnlockOptions<'_>,
) -> Result<String> {
    wrap_envelope(&encrypt_payload(plain, key, salt)?, options)
}

pub fn wrap_envelope(envelope: &Envelope, options: UnlockOptions<'_>) -> Result<String> {
    let envelope = escape_json_for_script(&serde_json::to_string(envelope)?);
    let localized = if let Some(template) = options.legacy_template {
        ensure!(
            template.matches(ENVELOPE_SLOT).count() == 1,
            "password template requires exactly one envelope placeholder"
        );
        localize_legacy_template(template, options)?
    } else {
        builtin_unlock(options)?
    };
    ensure!(
        localized.matches(ENVELOPE_SLOT).count() == 1,
        "password template requires exactly one localized envelope placeholder"
    );
    let shell = localized.replacen(ENVELOPE_SLOT, &envelope, 1);
    assert_encrypted_shell(&shell, options.lang)?;
    Ok(shell)
}

pub fn localize_legacy_template(template: &str, options: UnlockOptions<'_>) -> Result<String> {
    static PLACEHOLDERS: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\{\{(js:)?([A-Za-z0-9_]+)\}\}").unwrap());
    let mut out = String::new();
    let mut pos = 0;
    for m in PLACEHOLDERS.captures_iter(template) {
        let whole = m.get(0).unwrap();
        out.push_str(&template[pos..whole.start()]);
        let js = m.get(1).is_some();
        let key = &m[2];
        let value = match (js, key) {
            (false, "lang_switch") => lang_switch(options),
            (false, "demo_hint") => demo_hint(options),
            _ => {
                let value = i18n::string(options.lang, key)
                    .with_context(|| format!("unknown password template translation {key}"))?;
                if js {
                    escape_json_for_script(&serde_json::to_string(value)?)
                } else {
                    esc(value)
                }
            }
        };
        out.push_str(&value);
        pos = whole.end();
    }
    out.push_str(&template[pos..]);
    Ok(out)
}

pub fn unlock_config_script(options: UnlockOptions<'_>) -> Result<String> {
    let mut config = serde_json::Map::new();
    for key in [
        "pw_title",
        "pw_label",
        "pw_open",
        "pw_wrong",
        "pw_remember",
        "pw_opening",
        "pw_unsupported",
    ] {
        config.insert(
            key.into(),
            serde_json::Value::from(i18n::t(options.lang, key)),
        );
    }
    config.insert(
        "lang".into(),
        serde_json::Value::from(options.lang.as_str()),
    );
    Ok(escape_json_for_script(&serde_json::to_string(&config)?))
}

fn builtin_unlock(options: UnlockOptions<'_>) -> Result<String> {
    let lang = options.lang;
    let t = |key| esc(i18n::t(lang, key));
    let config = unlock_config_script(options)?;
    let alt = lang_switch(options);
    let alt = if alt.is_empty() {
        alt
    } else {
        format!(r#"<p class="lang-alt">{alt}</p>"#)
    };
    Ok(format!(
        r##"<!doctype html>
<html lang="{lang}"><head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1,viewport-fit=cover">
<meta name="theme-color" content="{theme_dark}">
<meta name="color-scheme" content="dark">
<script>{boot}</script>
<title>{title}</title>
<link rel="icon" href="{favicon_href}" type="image/svg+xml">
<meta name="robots" content="noindex,nofollow">
<!-- digest-geo-head:start --><!-- digest-geo-head:end -->
<style>{css}</style>
</head>
<body>
<main id="box"><p class="np"><span class="ai">AI</span> Digest</p><hr>
<p class="kicker">{kicker}</p><h1 id="pwTitle">{heading}</h1>
<noscript><p>{noscript}</p></noscript>
<form id="pwForm" novalidate>
<label for="pw">{label}</label><input id="pw" type="password" autocomplete="current-password" required>
<label class="rm-row"><input id="rm" type="checkbox"><span>{remember}</span></label>
<button id="go" type="submit"><span class="go-lbl">{open}</span><span class="spin" hidden aria-hidden="true"></span></button>
<p class="err" role="alert" aria-live="assertive"></p></form>
{hint}{alt}</main>
<script type="application/json" id="c">{ENVELOPE_SLOT}</script>
<script type="application/json" id="cfg">{config}</script>
<script>{unlock}</script>
</body></html>
"##,
        theme_dark = assets::THEME_DARK_BG,
        boot = assets::BOOT_JS,
        favicon_href = assets::FAVICON_HREF.as_str(),
        css = assets::UNLOCK_CSS,
        unlock = assets::UNLOCK_JS,
        title = t("pw_title"),
        kicker = lang.choose("Encrypted Edition", "加密刊"),
        heading = lang.choose("Enter passphrase to read", "输入口令阅读本期"),
        label = t("pw_label"),
        remember = t("pw_remember"),
        open = t("pw_open"),
        noscript = t("pw_noscript"),
        hint = demo_hint(options)
    ))
}

pub fn render_unlock_template(options: UnlockOptions<'_>) -> Result<String> {
    match options.legacy_template {
        Some(tmpl) => localize_legacy_template(tmpl, options),
        None => builtin_unlock(options),
    }
}

pub type EncryptionCache = BTreeMap<String, String>;

pub fn enc_fingerprint(
    plain: &[u8],
    salt: &[u8],
    key: &[u8; KEY_LEN],
    template: &str,
    alternate: &str,
    lang: Lang,
) -> String {
    let hash = |data: &[u8]| hex::encode(Sha256::digest(data));
    format!(
        "{}:{}:{}:{}:{}:{lang}",
        hash(plain),
        &hash(salt)[..16],
        &hash(key)[..16],
        &hash(template.as_bytes())[..16],
        &hash(alternate.as_bytes())[..8]
    )
}

pub fn load_enc_cache(path: &Path) -> Result<EncryptionCache> {
    match fs::read_to_string(path) {
        Ok(s) => Ok(serde_json::from_str(&s).unwrap_or_default()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(EncryptionCache::new()),
        Err(e) => Err(e.into()),
    }
}

pub fn save_enc_cache(path: &Path, cache: &EncryptionCache) -> Result<()> {
    atomic_write_text(path, &serde_json::to_string_pretty(cache)?)?;
    Ok(())
}

pub(crate) fn save_enc_cache_staged(path: &Path, cache: &EncryptionCache) -> Result<()> {
    stage_write_text(path, &serde_json::to_string_pretty(cache)?)?;
    Ok(())
}

pub(super) fn shell_lang(rel: &Path, default: Lang) -> Lang {
    if rel.starts_with("en") {
        Lang::En
    } else if rel.starts_with("zh") || rel.starts_with("zh-CN") {
        Lang::ZhCn
    } else {
        default
    }
}

pub fn encrypt_all_pages(
    paths: &DigestPaths,
    key: &[u8; KEY_LEN],
    salt: &[u8],
    options: UnlockOptions<'_>,
) -> Result<Vec<PathBuf>> {
    let languages = |rel: &Path| UnlockOptions {
        lang: shell_lang(rel, options.lang),
        relative_page: "",
        ..options
    };
    encrypt_all_pages_with(paths, key, salt, languages)
}

fn page_template_and_fp(
    plain: &str,
    salt: &[u8],
    key: &[u8; KEY_LEN],
    options: UnlockOptions<'_>,
) -> Result<(String, String)> {
    let tmpl = render_unlock_template(options)?;
    let fp = enc_fingerprint(
        plain.as_bytes(),
        salt,
        key,
        &tmpl,
        &lang_switch(options),
        options.lang,
    );
    Ok((tmpl, fp))
}

fn encrypt_checked_page(
    plain: &str,
    key: &[u8; KEY_LEN],
    salt: &[u8],
    options: UnlockOptions<'_>,
    tmpl: &str,
    rel: &Path,
) -> Result<String> {
    let wrapped = wrap_encrypted(plain.as_bytes(), key, salt, options)?;
    assert_no_plaintext_leak(plain, &wrapped, tmpl, options.lang)?;
    ensure!(
        matches_shell_template(&wrapped, tmpl),
        "encrypted shell does not match expected unlock template: {}",
        rel.display()
    );
    Ok(wrapped)
}

pub(crate) fn encrypt_all_pages_with<'a>(
    paths: &DigestPaths,
    key: &[u8; KEY_LEN],
    salt: &[u8],
    options_for: impl Fn(&Path) -> UnlockOptions<'a>,
) -> Result<Vec<PathBuf>> {
    let mut fallback_template = None;
    let pages = html_files(&paths.plain)?;
    ensure!(
        pages.iter().any(|path| path
            .strip_prefix(&paths.plain)
            .is_ok_and(|rel| !control_page(rel))),
        "no plaintext HTML to encrypt"
    );
    privacy_scan(&paths.site, &paths.plain, &paths.public)?;
    let old = load_enc_cache(&paths.enc_cache)?;
    let mut cache = EncryptionCache::new();
    let mut changed = Vec::new();
    for path in pages {
        let rel = path.strip_prefix(&paths.plain)?;
        if control_page(rel) {
            continue;
        }
        let name = rel.to_str().context("invalid HTML path")?;
        let options = options_for(rel);
        let lang = options.lang;
        if options.legacy_template.is_none() && fallback_template.is_none() {
            fallback_template = Some(
                match fs::read_to_string(paths.site.join("password_template.html")) {
                    Ok(template) => Some(template),
                    Err(error) if error.kind() == io::ErrorKind::NotFound => None,
                    Err(error) => return Err(error.into()),
                },
            );
        }
        let options = UnlockOptions {
            legacy_template: options
                .legacy_template
                .or_else(|| fallback_template.as_ref()?.as_deref()),
            relative_page: if options.relative_page.is_empty() {
                name
            } else {
                options.relative_page
            },
            ..options
        };
        let source = fs::read_to_string(&path)?;
        let plain = inject_lock_ui_html(&source, lang);
        let (tmpl, fingerprint) = page_template_and_fp(&plain, salt, key, options)?;
        let dest = paths.public.join(rel);
        if source != plain {
            atomic_write_text(&path, &plain)?;
        }
        let reused = old.get(name) == Some(&fingerprint)
            && fs::read_to_string(&dest).is_ok_and(|previous| {
                matches_shell_template(&previous, &tmpl)
                    && assert_no_plaintext_leak(&plain, &previous, &tmpl, lang).is_ok()
                    && extract_envelope(&previous)
                        .and_then(|env| decrypt_envelope_with_key(&env, key))
                        .is_ok_and(|bytes| bytes == plain.as_bytes())
            });
        if !reused {
            let wrapped = encrypt_checked_page(&plain, key, salt, options, &tmpl, rel)?;
            atomic_write_text(&dest, &wrapped)?;
            changed.push(rel.to_owned());
        }
        cache.insert(name.into(), fingerprint);
    }
    for dest in html_files(&paths.public)? {
        let relative = dest.strip_prefix(&paths.public)?;
        if !control_page(relative) && !paths.plain.join(relative).is_file() {
            fs::remove_file(&dest)?;
            changed.push(relative.to_owned());
        }
    }
    save_enc_cache(&paths.enc_cache, &cache)?;
    Ok(changed)
}

pub(crate) struct DirtyEncryptJob<'a> {
    pub rel: PathBuf,
    pub plain: String,
    pub options: UnlockOptions<'a>,
}

pub(crate) struct EncryptedPageOutcome {
    pub fingerprint: String,
    pub plain_sha256: String,
    pub public_sha256: String,
    pub script_hashes: Vec<String>,
}

/// Encrypts a batch of dirty pages in parallel with fresh `OsRng` nonces, verifies
/// shell integrity + no plaintext leaks + CSP script hashes, and writes to `public_dir`.
pub(crate) fn encrypt_dirty_pages_parallel(
    jobs: &[DirtyEncryptJob<'_>],
    key: &[u8; KEY_LEN],
    salt: &[u8],
    public_dir: &Path,
    allowlist: &ScriptAllowlist,
) -> Result<BTreeMap<PathBuf, EncryptedPageOutcome>> {
    if jobs.is_empty() {
        return Ok(BTreeMap::new());
    }
    let results = parallel_try_map(jobs, 3, |job| {
        let (tmpl, fingerprint) = page_template_and_fp(&job.plain, salt, key, job.options)?;
        let wrapped = encrypt_checked_page(&job.plain, key, salt, job.options, &tmpl, &job.rel)?;
        let mut hashes = BTreeSet::new();
        hashes.extend(collect_page_csp_hashes(&job.plain, allowlist)?);
        hashes.extend(collect_page_csp_hashes(&wrapped, allowlist)?);
        stage_write_text(&public_dir.join(&job.rel), &wrapped)?;
        Ok((
            job.rel.clone(),
            EncryptedPageOutcome {
                fingerprint,
                plain_sha256: sha256_hex(job.plain.as_bytes()),
                public_sha256: sha256_hex(wrapped.as_bytes()),
                script_hashes: hashes.into_iter().collect(),
            },
        ))
    })?;
    Ok(results.into_iter().collect())
}
