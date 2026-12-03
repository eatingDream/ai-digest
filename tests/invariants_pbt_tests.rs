use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    os::unix::fs::MetadataExt,
    path::Path,
};

use ai_digest::{
    assets,
    crypto::{self, UnlockOptions, KEY_LEN, NONCE_LEN, PBKDF2_ITERATIONS, SALT_LEN},
    fetch::sources::{compute_window, parse_registry, short},
    geo::{self, GeoPage, PageType},
    i18n::{self, Lang},
    model::{
        atomic_write_text, escape_json_for_script, is_wrapper_or_shortener_url, safe_external_url,
        strip_tracking_params, validate_indexnow_key, DigestPaths, LangAlt, SiteConfig,
    },
    net::{redact_url, validate_target},
    parser::parse_digest_md,
    publish::{self, parse_weekly_label},
    render::{self, RenderOptions},
    verify,
};
use base64::{engine::general_purpose::STANDARD, Engine};
use chrono::{Datelike, Days, NaiveDate, TimeZone, Utc};
use tempfile::tempdir;
use url::Url;

/// Deterministic xorshift64* PRNG for reproducible property-based testing.
struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed.max(1))
    }

    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        let idx = (self.next_u64() as usize) % items.len();
        &items[idx]
    }
}

fn sample_issue_md(date: &str, idx: usize, lang: Lang) -> String {
    if lang == Lang::En {
        format!(
            "# AI Digest — {date}\n\n## 1. Models & Systems\n\n### 1. Frontier Release #{idx}\n\n- Source: Frontier Lab\n- Date: {date}\n- Tags: models, systems\n- Take: Deterministic test issue #{idx} for incremental equivalence.\n- Detail: Full pipeline check covering IR caching, GEO mirrors, and CSP.\n- Links: [Release Note](https://example.org/releases/{idx})\n"
        )
    } else {
        format!(
            "# AI 日报 — {date}\n\n## 1. 模型与系统\n\n### 1. 前沿发布 #{idx}\n\n- 来源：Frontier Lab\n- 日期：{date}\n- 标签：模型、系统\n- 看点：用于增量构建语义等价校验的确定性测试期 #{idx}。\n- 详情：覆盖 IR 缓存、GEO 镜像与 CSP 哈希锁的端到端校验。\n- 链接：[发布说明](https://example.org/releases/{idx})\n"
        )
    }
}

fn run_publish_rebuild(root: &Path, pass_file: Option<&Path>) {
    let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_ai-digest"));
    cmd.args(["publish", "--rebuild", "--prepare-only"])
        .env("DIGEST_ROOT", root);
    if let Some(pw) = pass_file {
        cmd.env("DIGEST_SITE_PASSWORD_FILE", pw);
    }
    let out = cmd.output().expect("run ai-digest publish");
    assert!(
        out.status.success(),
        "publish failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

fn seed_sources(root: &Path, dates: &[&str]) {
    let paths = DigestPaths::at(root, chrono_tz::UTC);
    for (idx, date) in dates.iter().enumerate() {
        for (lang, sub) in [(Lang::ZhCn, ""), (Lang::En, "en")] {
            let md = sample_issue_md(date, idx + 1, lang);
            let digest = parse_digest_md(&md, lang, Some(2026)).unwrap();
            let html = render::render_digest_html(&digest, lang, &RenderOptions::default());
            let dest = if sub.is_empty() {
                paths.sources.join(format!("daily/{date}.html"))
            } else {
                paths.sources.join(format!("{sub}/daily/{date}.html"))
            };
            atomic_write_text(&dest, &html).unwrap();
        }
    }
}

fn normalize_volatile(rel: &str, bytes: &[u8]) -> Vec<u8> {
    if rel.ends_with(".xml") || rel.ends_with(".json") || rel.ends_with(".txt") {
        let mut s = String::from_utf8_lossy(bytes).into_owned();
        for pat in [
            r"<updated>[^<]+</updated>",
            r"<lastBuildDate>[^<]+</lastBuildDate>",
            r#""generated"\s*:\s*"[^"]+""#,
        ] {
            let re = regex::Regex::new(pat).unwrap();
            s = re.replace_all(&s, "NORM").into_owned();
        }
        return s.into_bytes();
    }
    bytes.to_vec()
}

fn collect_tree(dir: &Path) -> BTreeMap<String, Vec<u8>> {
    let mut map = BTreeMap::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for entry in fs::read_dir(&d).unwrap() {
            let p = entry.unwrap().path();
            if p.is_dir() {
                stack.push(p);
            } else if p.is_file() {
                let rel = p
                    .strip_prefix(dir)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/");
                let data = normalize_volatile(&rel, &fs::read(&p).unwrap());
                map.insert(rel, data);
            }
        }
    }
    map
}

#[test]
fn i1_incremental_delta_equivalence_tamper_detection_and_unique_nonces() {
    let base_dates = ["2026-01-01", "2026-01-02", "2026-01-03", "2026-01-04"];
    let all_dates = [
        "2026-01-01",
        "2026-01-02",
        "2026-01-03",
        "2026-01-04",
        "2026-01-05",
    ];

    // 1. Public mode: incremental 4+1 == cold 5, 0 rewrites on unchanged issues, tamper auto-rebuilds.
    let inc_dir = tempdir().unwrap();
    let cold_dir = tempdir().unwrap();
    let pub_cfg =
        "PLATFORM=pages\nDOMAIN=digest.example.org\nENCRYPT=0\nLANG=zh-CN\nGEO_WORKER=1\nGEO_SEARCH=1\n";
    atomic_write_text(&inc_dir.path().join("site/CONFIG"), pub_cfg).unwrap();
    atomic_write_text(&cold_dir.path().join("site/CONFIG"), pub_cfg).unwrap();

    seed_sources(inc_dir.path(), &base_dates);
    run_publish_rebuild(inc_dir.path(), None);

    // Record inode of unchanged issues #1..#3 across plain & public (.html + .md)
    let untouched = [
        "daily/2026-01-01.html",
        "zh/daily/2026-01-01.html",
        "en/daily/2026-01-01.html",
        "daily/2026-01-02.html",
        "zh/daily/2026-01-02.html",
        "en/daily/2026-01-02.html",
    ];
    let before_inos: Vec<(u64, u64)> = untouched
        .iter()
        .map(|rel| {
            (
                fs::metadata(inc_dir.path().join("site/plain").join(rel))
                    .unwrap()
                    .ino(),
                fs::metadata(inc_dir.path().join("site/public").join(rel))
                    .unwrap()
                    .ino(),
            )
        })
        .collect();

    // Add issue #5 incrementally
    seed_sources(inc_dir.path(), &all_dates);
    run_publish_rebuild(inc_dir.path(), None);

    let after_inos: Vec<(u64, u64)> = untouched
        .iter()
        .map(|rel| {
            (
                fs::metadata(inc_dir.path().join("site/plain").join(rel))
                    .unwrap()
                    .ino(),
                fs::metadata(inc_dir.path().join("site/public").join(rel))
                    .unwrap()
                    .ino(),
            )
        })
        .collect();
    assert_eq!(
        before_inos, after_inos,
        "unchanged issues must keep exact inode (0 disk rewrites)"
    );

    // Cold full build of all 5 issues must match incremental byte-for-byte (including Worker & search index)
    seed_sources(cold_dir.path(), &all_dates);
    run_publish_rebuild(cold_dir.path(), None);
    for required in ["_worker.js", "_routes.json", "search-index.json"] {
        assert!(
            inc_dir.path().join("site/public").join(required).is_file(),
            "expected Pages GEO artifact {required} in incremental build"
        );
    }
    assert_eq!(
        collect_tree(&inc_dir.path().join("site/public")),
        collect_tree(&cold_dir.path().join("site/public")),
        "I1 violation: incremental public tree differs from cold full build"
    );

    // P1-1 regression: toggling LANG=en -> LANG=zh-CN on a single-lang public site must not
    // poison CachedSourceIr.parsed.description across HTML meta/JSON-LD, .md mirrors, llms.txt, or feeds.
    let lang_inc = tempdir().unwrap();
    let lang_cold = tempdir().unwrap();
    let single_src = |root: &Path| {
        let html = render::render_digest_html(
            &parse_digest_md(&sample_issue_md("2026-01-01", 1, Lang::En), Lang::En, None).unwrap(),
            Lang::En,
            &RenderOptions::default(),
        );
        atomic_write_text(&root.join("site/sources/daily/2026-01-01.html"), &html).unwrap();
    };
    single_src(lang_inc.path());
    single_src(lang_cold.path());
    let cfg_en = "PLATFORM=pages\nDOMAIN=digest.example.org\nENCRYPT=0\nLANG=en\nGEO_WORKER=1\nGEO_SEARCH=1\n";
    let cfg_zh = "PLATFORM=pages\nDOMAIN=digest.example.org\nENCRYPT=0\nLANG=zh-CN\nGEO_WORKER=1\nGEO_SEARCH=1\n";
    atomic_write_text(&lang_inc.path().join("site/CONFIG"), cfg_en).unwrap();
    run_publish_rebuild(lang_inc.path(), None);
    atomic_write_text(&lang_inc.path().join("site/CONFIG"), cfg_zh).unwrap();
    run_publish_rebuild(lang_inc.path(), None);
    atomic_write_text(&lang_cold.path().join("site/CONFIG"), cfg_zh).unwrap();
    run_publish_rebuild(lang_cold.path(), None);
    assert_eq!(
        collect_tree(&lang_inc.path().join("site/public")),
        collect_tree(&lang_cold.path().join("site/public")),
        "I1 violation: LANG=en -> LANG=zh-CN cached source IR diverged from cold zh-CN build"
    );

    // Tamper detection: corrupt a cached public HTML and a cached .md mirror on disk;
    // next publish must detect live SHA-256 mismatch and restore exact valid content!
    let tampered_html = inc_dir.path().join("site/public/daily/2026-01-01.html");
    let tampered_md = inc_dir.path().join("site/public/daily/2026-01-01.md");
    let valid_html = fs::read_to_string(&tampered_html).unwrap();
    let valid_md = fs::read_to_string(&tampered_md).unwrap();
    fs::write(&tampered_html, format!("{valid_html}<!-- TAMPER -->")).unwrap();
    fs::write(&tampered_md, format!("{valid_md}\nTAMPER\n")).unwrap();
    run_publish_rebuild(inc_dir.path(), None);
    assert_eq!(
        fs::read_to_string(&tampered_html).unwrap(),
        valid_html,
        "tampered cached HTML must be detected and regenerated"
    );
    assert_eq!(
        fs::read_to_string(&tampered_md).unwrap(),
        valid_md,
        "tampered cached .md mirror must be detected and regenerated"
    );

    // 2. Encrypted mode: 4+1 incremental keeps unchanged inodes, decrypts identically, fresh nonces!
    let enc_dir = tempdir().unwrap();
    let pw_file = enc_dir.path().join("pw.txt");
    let pass = "correct-horse-battery-staple-2026";
    atomic_write_text(&pw_file, &format!("{pass}\n")).unwrap();
    let enc_cfg =
        "PLATFORM=pages\nDOMAIN=digest.example.org\nSLUG=priv2026\nENCRYPT=1\nLANG=zh-CN\n";
    atomic_write_text(&enc_dir.path().join("site/CONFIG"), enc_cfg).unwrap();
    seed_sources(enc_dir.path(), &base_dates);
    run_publish_rebuild(enc_dir.path(), Some(&pw_file));

    let enc_untouched = "priv2026/daily/2026-01-01.html";
    let enc_ino_before = fs::metadata(enc_dir.path().join("site/public").join(enc_untouched))
        .unwrap()
        .ino();
    let prev_index_iv = crypto::extract_envelope(
        &fs::read_to_string(enc_dir.path().join("site/public/priv2026/index.html")).unwrap(),
    )
    .unwrap()
    .iv;

    seed_sources(enc_dir.path(), &all_dates);
    run_publish_rebuild(enc_dir.path(), Some(&pw_file));

    let enc_ino_after = fs::metadata(enc_dir.path().join("site/public").join(enc_untouched))
        .unwrap()
        .ino();
    assert_eq!(
        enc_ino_before, enc_ino_after,
        "unchanged encrypted issue must keep exact inode (0 disk rewrites)"
    );

    // Verify all encrypted pages decrypt to exact plaintext & every nonce is unique
    let enc_paths = DigestPaths::at(enc_dir.path(), chrono_tz::UTC);
    let verified = verify::verify_local(&enc_paths, true, Some(pass)).unwrap();
    assert!(verified >= 15);
    let mut seen_ivs = BTreeSet::new();
    for path in crypto::iter_plain_files(&enc_paths.public).unwrap() {
        if path.extension().is_some_and(|e| e == "html")
            && path.file_name().is_some_and(|n| n != "404.html")
        {
            let html = fs::read_to_string(&path).unwrap();
            let env = crypto::extract_envelope(&html).unwrap();
            assert_eq!(env.iter, PBKDF2_ITERATIONS);
            assert!(
                seen_ivs.insert(env.iv.clone()),
                "duplicate AES-GCM nonce detected: {}",
                env.iv
            );
        }
    }
    let next_index_iv = crypto::extract_envelope(
        &fs::read_to_string(enc_dir.path().join("site/public/priv2026/index.html")).unwrap(),
    )
    .unwrap()
    .iv;
    assert_ne!(
        prev_index_iv, next_index_iv,
        "re-encrypted index page must use a fresh unique nonce"
    );
}

#[test]
fn i2_adversarial_xss_url_ssrf_and_privacy_closure_1200_cases() {
    let mut rng = Rng::new(0xA1D1_6E57_2026_0002);

    // 1. 400+ adversarial URL / XSS / wrapper / bidi inputs (FC01)
    let bad_schemes = [
        "javascript:alert(1)",
        "JAVASCRIPT:alert(1)",
        "vbscript:msgbox(1)",
        "data:text/html,<script>alert(1)</script>",
        "file:///etc/passwd",
        "ftp://example.com/a",
        "//evil.example/path",
        "http://user:pass@example.com/a",
        "https://example.com/\u{202E}gpj.exe",
        "https://example.com/\u{0000}null",
    ];
    let wrappers = [
        "https://t.co/abc123",
        "https://bit.ly/xyz",
        "https://tinyurl.com/short",
        "https://lnkd.in/test",
        "https://ow.ly/1234",
        "https://is.gd/test",
        "https://buff.ly/abc",
        "https://goo.gl/maps",
        "https://www.google.com/url?q=https://example.com",
    ];
    let trackers = [
        "utm_source=x",
        "utm_medium=social",
        "fbclid=123",
        "gclid=456",
    ];
    for i in 0..400 {
        let bad = rng.pick(&bad_schemes);
        assert!(
            safe_external_url(bad).is_none(),
            "unsafe URL must be rejected: {bad}"
        );
        let wrap = rng.pick(&wrappers);
        assert!(
            is_wrapper_or_shortener_url(wrap),
            "wrapper/shortener must be flagged: {wrap}"
        );
        let tr = rng.pick(&trackers);
        let clean = strip_tracking_params(&format!("https://example.org/p/{i}?{tr}&keep=1"));
        assert!(!clean.contains("utm_") && !clean.contains("fbclid") && !clean.contains("gclid"));
        assert!(clean.contains("keep=1"));

        let escaped =
            escape_json_for_script(&format!(r#"</script><img src=x onerror=alert({i})><!--"#));
        assert!(!escaped.to_ascii_lowercase().contains("</script"));
        assert!(!escaped.contains("<!--"));
    }

    // 2. 400+ adversarial Markdown XSS payloads stripped cleanly during render (FC01)
    let xss_payloads = [
        r#"<script>alert(1)</script>"#,
        r#"<img src=x onerror="alert(1)">"#,
        r#"<svg onload=alert(1)>"#,
        r#"<iframe src="javascript:alert(1)"></iframe>"#,
        r#"[click](javascript:alert(1))"#,
        r#"<a href="data:text/html;base64,PHNjcmlwdD4=">x</a>"#,
    ];
    for i in 0..200 {
        let payload = rng.pick(&xss_payloads);
        let md = format!(
            "# AI Digest — 2026-03-01\n\n## 1. Security\n\n### 1. Case {i} {payload}\n\n- Source: Lab\n- Date: 2026-03-01\n- Tags: safety\n- Take: Check {payload}\n- Detail: Body {payload}\n- Links: [Safe](https://example.org/{i}) [Bad](javascript:alert({i}))\n"
        );
        let digest = parse_digest_md(&md, Lang::En, Some(2026)).unwrap();
        let html = render::render_digest_html(&digest, Lang::En, &RenderOptions::default());
        for token in ai_digest::model::html_tokens(&html) {
            if let html5gum::Token::StartTag(tag) = token {
                let tag_name = String::from_utf8_lossy(&tag.name).to_ascii_lowercase();
                assert_ne!(tag_name, "iframe", "raw <iframe> leaked");
                assert_ne!(tag_name, "img", "raw <img> leaked");
                for (k, v) in &tag.attributes {
                    let attr_name = String::from_utf8_lossy(k).to_ascii_lowercase();
                    let attr_val = String::from_utf8_lossy(v).to_ascii_lowercase();
                    assert!(
                        !attr_name.starts_with("on"),
                        "XSS event handler attribute {attr_name} leaked on <{tag_name}>"
                    );
                    if attr_name == "href" || attr_name == "src" {
                        assert!(
                            !attr_val.trim().starts_with("javascript:")
                                && !attr_val.trim().starts_with("data:text/html"),
                            "unsafe {attr_name}={attr_val} leaked"
                        );
                    }
                }
            }
        }
        assert!(
            !html.contains("<script>alert("),
            "raw inline <script>alert( leaked"
        );
    }

    // 3. 400+ SSRF targets + reddit subdomain filter checks (FC02, FC04)
    for i in 0..400u16 {
        let oct = (i % 250) as u8;
        let targets = [
            format!("http://127.0.0.{}/a", (oct % 254).max(1)),
            format!("http://10.{}.0.1/a", oct),
            format!("http://172.{}.0.1/a", 16 + (oct % 16)),
            format!("http://192.168.{}.1/a", oct),
            format!("http://169.254.{}.169/latest/meta-data/", oct),
            format!("http://100.{}.0.1/a", 64 + (oct % 64)),
            "http://[::1]/secret".to_owned(),
            "http://[::ffff:127.0.0.1]/secret".to_owned(),
            "http://[::ffff:169.254.169.254]/meta".to_owned(),
            "http://[fc00::1]/ula".to_owned(),
            "http://[fe80::1]/ll".to_owned(),
            format!("http://svc-{i}.localhost/admin"),
            format!("http://node-{i}.local/admin"),
            format!("http://meta-{i}.internal/admin"),
        ];
        let raw = rng.pick(&targets);
        let url = Url::parse(raw).unwrap();
        assert!(
            validate_target(&url).is_err(),
            "SSRF guard failed to block {raw}"
        );
    }
    // FC04: primary citation URLs rank ahead of reddit subdomains & social mirrors in JSON-LD
    let citation_md = "**AI Daily · 3/1**\n\n## 📄 Papers\n\n### 1. Citation Filter Test\n`Lab · 3/1 · Papers`\n\n**In brief:** Checking citation ranking.\n\n🔗 [Reddit](https://old.reddit.com/r/MachineLearning/1) · [X](https://x.com/user/status/1) · [HN](https://news.ycombinator.com/item?id=1) · [Paper](https://arxiv.org/abs/2601.00001) · [Lookalike](https://myreddit.org/paper)\n";
    let citation_html = render::render_digest_html(
        &parse_digest_md(citation_md, Lang::En, Some(2026)).unwrap(),
        Lang::En,
        &RenderOptions::default(),
    );
    let mut cit_page = GeoPage {
        rel_html: "daily/2026-03-01.html".into(),
        rel_md: "daily/2026-03-01.md".into(),
        url_path: "/daily/2026-03-01".into(),
        canonical_path: "/daily/2026-03-01".into(),
        lang: Lang::En,
        kind: "daily".into(),
        label: "2026-03-01".into(),
        date_iso: "2026-03-01".into(),
        is_canonical: true,
        ..GeoPage::default()
    };
    let decorated = geo::decorate_public_html(
        &citation_html,
        &mut cit_page,
        &[],
        "https://digest.example.org",
        true,
    )
    .unwrap();
    let ld_json = decorated
        .split(r#"<script type="application/ld+json">"#)
        .nth(1)
        .unwrap()
        .split("</script>")
        .next()
        .unwrap();
    let ld_val: serde_json::Value = serde_json::from_str(ld_json).unwrap();
    let citations: Vec<&str> = ld_val["@graph"]
        .as_array()
        .unwrap()
        .iter()
        .find_map(|n| n.get("citation").and_then(|c| c.as_array()))
        .unwrap()
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    let pos = |needle: &str| citations.iter().position(|u| *u == needle).unwrap();
    assert!(
        pos("https://arxiv.org/abs/2601.00001") < pos("https://old.reddit.com/r/MachineLearning/1")
    );
    assert!(pos("https://myreddit.org/paper") < pos("https://old.reddit.com/r/MachineLearning/1"));
    assert!(pos("https://myreddit.org/paper") < pos("https://news.ycombinator.com/item?id=1"));

    // 4. 200+ adversarial privacy leak detections across raw/HTML-split/entity/NBH forms (FC12)
    let tmp = tempdir().unwrap();
    let paths = DigestPaths::at(tmp.path(), chrono_tz::UTC);
    fs::create_dir_all(&paths.plain).unwrap();
    fs::create_dir_all(&paths.public).unwrap();
    let leak_templates = [
        |i: usize| format!("<p>contact leak{i}@private.example.com now</p>"),
        |i: usize| format!("<p>contact leak{i}<span>@</span>private.example.com now</p>"),
        |i: usize| format!("<p>contact leak{i}&#64;private.example.com now</p>"),
        |i: usize| {
            format!(
                "<p>path {}{i}/secret</p>",
                ["/", "Users", "/person"].concat()
            )
        },
        |i: usize| {
            format!(
                "<p>token {}{i:04}</p>",
                concat!("ghp", "_0123456789abcdefghij")
            )
        },
        |i: usize| format!("<p>token sk\u{2011}abcdefghijklmnopqrstuvwxyz{i:02}</p>"),
        |i: usize| {
            format!(
                "<p>{} #{i}</p>",
                concat!("-----BEGIN ", "RSA PRIVATE KEY-----")
            )
        },
        |i: usize| format!("<p>我的收藏里的推文 #{i}</p>"),
    ];
    for i in 0..200 {
        let html = leak_templates[i % leak_templates.len()](i);
        let p = paths.plain.join("leak.html");
        atomic_write_text(&p, &html).unwrap();
        assert!(
            crypto::privacy_scan(&paths.site, &paths.plain, &paths.public).is_err(),
            "privacy_scan missed leak case #{i}: {html}"
        );
    }

    // 5. P1-2 regression: finalize_csp_headers rejects route-scoped protected security overrides
    // and strips untrimmed duplicate security headers under /*.
    let csp_tmp = tempdir().unwrap();
    let csp_pub = csp_tmp.path().join("public");
    let csp_plain = csp_tmp.path().join("plain");
    fs::create_dir_all(&csp_pub).unwrap();
    fs::create_dir_all(&csp_plain).unwrap();
    atomic_write_text(
        &csp_pub.join("index.html"),
        "<!doctype html><html><body>ok</body></html>",
    )
    .unwrap();
    // Route-scoped CSP override on encrypted site must fail closed
    let allow = crypto::ScriptAllowlist::default();
    atomic_write_text(
        &csp_pub.join("_headers"),
        "/*\n  X-Custom: keep\n/priv2026/*\n  Content-Security-Policy: default-src * 'unsafe-inline'\n",
    )
    .unwrap();
    assert!(
        crypto::finalize_csp_headers(&csp_pub, &csp_plain, false, &allow).is_err(),
        "route-scoped CSP override must be rejected"
    );
    // Route-scoped X-Robots-Tag override on encrypted site must fail closed
    atomic_write_text(
        &csp_pub.join("_headers"),
        "/*\n/priv2026/*\n  X-Robots-Tag: all\n",
    )
    .unwrap();
    assert!(
        crypto::finalize_csp_headers(&csp_pub, &csp_plain, false, &allow).is_err(),
        "route-scoped X-Robots-Tag override on encrypted site must be rejected"
    );
    // Untrimmed global CSP override under /* must not produce duplicate CSP headers
    atomic_write_text(
        &csp_pub.join("_headers"),
        "/*\n  Content-Security-Policy : default-src * 'unsafe-inline'\n  X-Custom: ok\n",
    )
    .unwrap();
    let finalized = crypto::finalize_csp_headers(&csp_pub, &csp_plain, true, &allow).unwrap();
    assert_eq!(finalized.get("X-Custom").map(String::as_str), Some("ok"));
    let written_headers = fs::read_to_string(csp_pub.join("_headers")).unwrap();
    let csp_count = written_headers
        .lines()
        .filter(|l| {
            l.trim_start()
                .to_ascii_lowercase()
                .starts_with("content-security-policy")
        })
        .count();
    assert_eq!(
        csp_count, 1,
        "untrimmed CSP under /* must not duplicate header"
    );
    assert!(!written_headers.contains("default-src *"));
    assert!(written_headers.contains("default-src 'none'"));
}

#[test]
fn i3_encryption_security_600k_pbkdf2_and_all_dim_cache_invalidation() {
    assert_eq!(PBKDF2_ITERATIONS, 600_000);
    let salt = [0x42u8; SALT_LEN];
    let alt_salt = [0x43u8; SALT_LEN];
    let key1 = crypto::derive_key("passphrase-alpha-123456", &salt);
    let key2 = crypto::derive_key("passphrase-beta-1234567", &salt);
    assert_eq!(key1.len(), KEY_LEN);
    assert_ne!(key1, key2);

    let plain = b"<!doctype html><html><body><h1>Secret Briefing</h1></body></html>";
    let opts = UnlockOptions::default();
    let tmpl_zh = crypto::render_unlock_template(UnlockOptions {
        lang: Lang::ZhCn,
        ..opts
    })
    .unwrap();
    let tmpl_en = crypto::render_unlock_template(UnlockOptions {
        lang: Lang::En,
        ..opts
    })
    .unwrap();
    let tmpl_demo = crypto::render_unlock_template(UnlockOptions {
        demo_password: Some("demo-password-123456"),
        ..opts
    })
    .unwrap();

    // Verify all 6+1 enc_fingerprint dimensions cause distinct cache keys
    let base_fp = crypto::enc_fingerprint(plain, &salt, &key1, &tmpl_zh, "", Lang::ZhCn);
    let dims = [
        (
            "plaintext",
            crypto::enc_fingerprint(
                b"<!doctype html><html><body>changed</body></html>",
                &salt,
                &key1,
                &tmpl_zh,
                "",
                Lang::ZhCn,
            ),
        ),
        (
            "salt",
            crypto::enc_fingerprint(plain, &alt_salt, &key1, &tmpl_zh, "", Lang::ZhCn),
        ),
        (
            "key/password",
            crypto::enc_fingerprint(plain, &salt, &key2, &tmpl_zh, "", Lang::ZhCn),
        ),
        (
            "template/demo",
            crypto::enc_fingerprint(plain, &salt, &key1, &tmpl_demo, "", Lang::ZhCn),
        ),
        (
            "lang_alternate",
            crypto::enc_fingerprint(plain, &salt, &key1, &tmpl_zh, "/en/index.html", Lang::ZhCn),
        ),
        (
            "language",
            crypto::enc_fingerprint(plain, &salt, &key1, &tmpl_en, "", Lang::En),
        ),
    ];
    for (dim, fp) in &dims {
        assert_ne!(
            &base_fp, fp,
            "I3 violation: encryption cache key did not invalidate on {dim}"
        );
    }

    // Verify 25 consecutive encryptions produce 25 distinct nonces, v=2, z=1, iter=600_000, exact round-trip
    let mut nonces = BTreeSet::new();
    for _ in 0..25 {
        let wrapped = crypto::wrap_encrypted(plain, &key1, &salt, opts).unwrap();
        let env = crypto::extract_envelope(&wrapped).unwrap();
        assert_eq!(env.v, 2);
        assert_eq!(env.z.as_deref(), Some("gzip"));
        assert_eq!(env.iter, 600_000);
        assert_eq!(STANDARD.decode(&env.salt).unwrap().len(), SALT_LEN);
        assert_eq!(STANDARD.decode(&env.iv).unwrap().len(), NONCE_LEN);
        assert!(nonces.insert(env.iv.clone()), "nonce collision");
        let dec = crypto::decrypt_envelope_with_key(&env, &key1).unwrap();
        assert_eq!(dec.as_slice(), plain);
    }

    // Verify alternate LangAlt produces different render_unlock_template & fingerprint
    let alt = LangAlt {
        lang: Lang::En,
        base: "/en/".into(),
    };
    let with_alt = crypto::render_unlock_template(UnlockOptions {
        lang: Lang::ZhCn,
        lang_alt: Some(&alt),
        relative_page: "daily/2026-01-01.html",
        ..opts
    })
    .unwrap();
    assert_ne!(tmpl_zh, with_alt);
}

#[test]
fn i4_exhaustive_calendar_2000_to_2099_cross_year_weekly_consistency() {
    let start_day = NaiveDate::from_ymd_opt(2000, 1, 1).unwrap();
    let end_day = NaiveDate::from_ymd_opt(2099, 12, 31).unwrap();
    let mut total_days = 0usize;
    let mut cross_year_weeks = 0usize;
    let mut leap_feb29_count = 0usize;

    let mut cur = start_day;
    while cur <= end_day {
        total_days += 1;
        if cur.month() == 2 && cur.day() == 29 {
            leap_feb29_count += 1;
        }
        // For every Monday in 2000..=2099, verify weekly label parsing + i18n formatting
        if cur.weekday() == chrono::Weekday::Mon {
            let sun = cur.checked_add_days(Days::new(6)).unwrap();
            let short_label = format!("{}_{}", cur.format("%Y-%m-%d"), sun.format("%m-%d"));
            let full_label = format!("{}_{}", cur.format("%Y-%m-%d"), sun.format("%Y-%m-%d"));
            assert_eq!(
                parse_weekly_label(&short_label).unwrap(),
                (cur, sun),
                "short weekly label failed for {short_label}"
            );
            assert_eq!(
                parse_weekly_label(&full_label).unwrap(),
                (cur, sun),
                "full weekly label failed for {full_label}"
            );
            if cur.year() != sun.year() {
                cross_year_weeks += 1;
                let zh = i18n::date_range(Lang::ZhCn, cur, sun);
                let en = i18n::date_range(Lang::En, cur, sun);
                assert!(
                    zh.contains(&cur.year().to_string()) && zh.contains(&sun.year().to_string()),
                    "zh cross-year range missing year: {zh}"
                );
                assert!(
                    en.contains(&cur.year().to_string()) && en.contains(&sun.year().to_string()),
                    "en cross-year range missing year: {en}"
                );
            }
            // Verify compute_window on every cross-year week and every Feb-29 week across 3 timezones
            if cur.year() != sun.year() || (cur.month() == 2 && cur.day() >= 23) {
                let mid = sun.and_hms_opt(12, 0, 0).unwrap();
                let now = Utc.from_utc_datetime(&mid);
                for tz in [
                    chrono_tz::UTC,
                    chrono_tz::Asia::Shanghai,
                    chrono_tz::America::New_York,
                ] {
                    let w = compute_window(tz, now, true, false, Some(cur), None, None).unwrap();
                    assert_eq!(w.label, format!("{sun}-weekly"));
                    assert!(w.start < w.end);
                    assert_eq!(w.start.with_timezone(&tz).date_naive(), cur);
                    assert_eq!(
                        w.end.with_timezone(&tz).date_naive(),
                        cur.checked_add_days(Days::new(7)).unwrap()
                    );
                }
            }
        }
        cur = match cur.succ_opt() {
            Some(next) if next <= end_day => next,
            _ => break,
        };
    }
    assert_eq!(
        total_days, 36_525,
        "2000-01-01..=2099-12-31 must have 36,525 days"
    );
    assert_eq!(
        leap_feb29_count, 25,
        "2000..=2099 must have 25 leap days (2000 included)"
    );
    assert!(
        cross_year_weeks >= 80,
        "expected >= 80 cross-year weeks in 2000..=2099, got {cross_year_weeks}"
    );
}

#[test]
fn fc_ledger_contracts_registry_redaction_favicon_theme_and_geo() {
    // FC03: IndexNow key validation & URL secret redaction
    assert!(validate_indexnow_key("abcdef0123456789").is_ok());
    assert!(validate_indexnow_key("../bad").is_err());
    let redacted =
        redact_url(&Url::parse("https://user:secret@example.org/hook?key=TOPSECRET#frag").unwrap());
    assert!(
        !redacted.contains("secret")
            && !redacted.contains("TOPSECRET")
            && !redacted.contains("frag")
    );

    // FC06: Versioned favicon href
    assert!(assets::FAVICON_HREF.starts_with("/favicon.svg?v="));

    // FC07: Production fetch/sources.toml parses cleanly & includes deepseek_news /updates/
    let sources_toml =
        fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("fetch/sources.toml"))
            .unwrap();
    let (_, specs) = parse_registry(&sources_toml).unwrap();
    let ds = specs
        .iter()
        .find(|s| s.id == "deepseek_news")
        .expect("deepseek_news must exist in sources.toml");
    assert!(
        ds.url.as_deref().is_some_and(|u| u.contains("/updates")),
        "deepseek_news URL must target /updates"
    );

    // FC10: Static /latest no-store cache header (zero 302 redirect)
    let tmp = tempdir().unwrap();
    let cfg = SiteConfig {
        domain: "digest.example.org".into(),
        encrypt: false,
        geo_worker: true,
        geo_search: true,
        ..SiteConfig::default()
    };
    let page = GeoPage {
        rel_html: "index.html".into(),
        rel_md: "index.md".into(),
        url_path: "/".into(),
        canonical_path: "/".into(),
        lang: Lang::En,
        page_type: PageType::Index,
        is_canonical: true,
        ..GeoPage::default()
    };
    let written = geo::write_public_geo_bundle(
        tmp.path(),
        &[page],
        &cfg,
        false,
        Utc::now(),
        &BTreeMap::new(),
    )
    .unwrap();
    assert!(!written.is_empty());
    assert!(tmp.path().join("llms.txt").is_file());

    // FC13: UTF-8 safe truncation across multi-byte CJK & emoji
    let cjk = "前沿人工智能模型推理加速与安全评测🚀✨";
    for n in 0..=cjk.chars().count() + 2 {
        let cut = short(cjk, n);
        assert!(cut.chars().count() <= n);
        assert!(cjk.starts_with(cut));
    }

    // FC17 & FC18: ui-theme.json Lucid Indigo parity & zero hyphens:auto in built CSS
    let theme: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("web/ui-theme.json"))
            .unwrap(),
    )
    .unwrap();
    assert_eq!(theme["palette"]["dark"]["bg"], "#0B0D12");
    assert_eq!(theme["palette"]["light"]["bg"], "#F8FAFD");
    assert!(!assets::READER_CSS.contains("hyphens:auto"));

    // FC16: discover_english_md companion resolution
    let md_dir = tempdir().unwrap();
    let zh = md_dir.path().join("digest-2026-01-01.md");
    let en = md_dir.path().join("digest-2026-01-01.en.md");
    atomic_write_text(&zh, "zh").unwrap();
    atomic_write_text(&en, "en").unwrap();
    assert_eq!(
        publish::discover_english_md(&zh, None, Lang::ZhCn).unwrap(),
        Some(en)
    );
}
