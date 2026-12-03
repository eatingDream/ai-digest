use std::sync::LazyLock;

use regex::Regex;

const TRACKING_PARAMS: &[&str] = &[
    "ref", "ref_src", "source", "rss", "src", "fbclid", "gclid", "mc_cid", "mc_eid", "smid",
    "cmpid", "sr_share",
];

fn extract_arxiv_id(url: &url::Url) -> Option<String> {
    static ARXIV_ID: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^(\d{4}\.\d{4,5})(?:v\d+)?(?:\.pdf)?$").unwrap());
    let host = url.host_str()?.trim_end_matches('.').to_ascii_lowercase();
    let host = host.strip_prefix("www.").unwrap_or(&host);
    let segs: Vec<&str> = url
        .path()
        .trim_matches('/')
        .split('/')
        .filter(|s| !s.is_empty())
        .collect();
    let candidate = match (host, segs.as_slice()) {
        ("arxiv.org", ["abs" | "pdf" | "html", id]) => *id,
        ("huggingface.co", ["papers", id]) => *id,
        _ => return None,
    };
    ARXIV_ID.captures(candidate).map(|m| m[1].to_owned())
}

pub fn strip_tracking_params(input: &str) -> String {
    let Ok(mut parsed) = url::Url::parse(input) else {
        return input.to_owned();
    };
    if parsed.query().is_none() {
        return parsed.to_string();
    }
    let kept: Vec<(String, String)> = parsed
        .query_pairs()
        .filter(|(k, _)| {
            let low = k.to_ascii_lowercase();
            !low.starts_with("utm_") && !TRACKING_PARAMS.contains(&low.as_str())
        })
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    if kept.is_empty() {
        parsed.set_query(None);
    } else {
        let mut ser = url::form_urlencoded::Serializer::new(String::new());
        for (k, v) in kept {
            ser.append_pair(&k, &v);
        }
        parsed.set_query(Some(&ser.finish()));
    }
    parsed.to_string()
}

pub fn is_wrapper_or_shortener_url(input: &str) -> bool {
    let Ok(parsed) = url::Url::parse(input) else {
        return false;
    };
    let Some(host) = parsed.host_str() else {
        return false;
    };
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    let host = host.strip_prefix("www.").unwrap_or(&host);
    if matches!(
        host,
        "t.co" | "bit.ly" | "tinyurl.com" | "lnkd.in" | "ow.ly" | "is.gd" | "buff.ly" | "goo.gl"
    ) {
        return true;
    }
    host == "google.com" && (parsed.path() == "/url" || parsed.path().starts_with("/url/"))
}

pub fn full_width_len(text: &str) -> f32 {
    text.chars()
        .map(|c| if c.is_ascii() { 0.5 } else { 1.0 })
        .sum()
}

pub fn canon_url(input: &str) -> String {
    let input = input.trim();
    if input.is_empty() {
        return String::new();
    }
    let cleaned = input.replace(['\t', '\n', '\r'], "");
    if let Ok(parsed) = url::Url::parse(&cleaned) {
        if let Some(aid) = extract_arxiv_id(&parsed) {
            return format!("arxiv:{aid}");
        }
    }
    let (scheme, rest) = cleaned
        .split_once(':')
        .filter(|(prefix, _)| has_scheme(&format!("{prefix}:")))
        .unwrap_or(("", &cleaned));
    let (host, rest) = if let Some(authority) = rest.strip_prefix("//") {
        let end = authority.find(['/', '?', '#']).unwrap_or(authority.len());
        (&authority[..end], &authority[end..])
    } else {
        ("", rest)
    };
    let host = host.to_lowercase();
    let host = host.strip_prefix("www.").unwrap_or(&host);
    let host = host.strip_prefix("m.").unwrap_or(host);
    let rest = rest.split('#').next().unwrap_or("");
    let (path, query) = rest.split_once('?').unwrap_or((rest, ""));
    let path = if matches!(
        scheme.to_ascii_lowercase().as_str(),
        "http" | "https" | "ftp" | ""
    ) {
        let last_segment = path.rfind('/').map_or(0, |i| i + 1);
        path[last_segment..]
            .find(';')
            .map_or(path, |i| &path[..i + last_segment])
    } else {
        path
    }
    .trim_end_matches('/');
    let query = url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(
            url::form_urlencoded::parse(query.as_bytes()).filter(|(key, val)| {
                let key = key.to_ascii_lowercase();
                !val.is_empty()
                    && !key.starts_with("utm_")
                    && !TRACKING_PARAMS.contains(&key.as_str())
            }),
        )
        .finish()
        .replace('*', "%2A")
        .replace("%7E", "~");
    let path = if path.starts_with('/') {
        path.into()
    } else {
        format!("/{path}")
    };
    if query.is_empty() {
        format!("https://{host}{path}")
    } else {
        format!("https://{host}{path}?{query}")
    }
}

fn has_scheme(input: &str) -> bool {
    input.split_once(':').is_some_and(|(before, _)| {
        before
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphabetic)
            && before
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"+.-".contains(&b))
    })
}

pub fn norm_title(title: &str) -> String {
    title
        .to_lowercase()
        .chars()
        .filter(|c| c.is_alphanumeric() || *c == '_')
        .take(80)
        .collect()
}

pub fn clean_text(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn has_bidi_or_control(s: &str) -> bool {
    s.chars().any(|c| {
        c.is_control()
            || matches!(
                c,
                '\u{061C}'
                    | '\u{200E}'
                    | '\u{200F}'
                    | '\u{202A}'..='\u{202E}'
                    | '\u{2066}'..='\u{2069}'
            )
    })
}

pub fn safe_internal_url(input: &str) -> Option<String> {
    let raw = html_unescape(input);
    if has_bidi_or_control(input) || has_bidi_or_control(&raw) {
        return None;
    }
    let cleaned = raw.trim();
    if cleaned.is_empty()
        || cleaned.chars().any(char::is_whitespace)
        || cleaned.starts_with("//")
        || cleaned.starts_with('\\')
        || cleaned
            .split(['?', '#'])
            .next()
            .unwrap_or("")
            .contains('\\')
        || has_scheme(cleaned)
    {
        return None;
    }
    Some(cleaned.to_owned())
}

pub fn safe_external_url(input: &str) -> Option<String> {
    let raw = html_unescape(input);
    if has_bidi_or_control(input) || has_bidi_or_control(&raw) {
        return None;
    }
    let cleaned = raw.trim();
    if cleaned.is_empty() || cleaned.chars().any(char::is_whitespace) {
        return None;
    }
    let parsed = url::Url::parse(cleaned).ok()?;
    if !matches!(parsed.scheme(), "https" | "http") {
        return None;
    }
    if !parsed.has_host() || !parsed.username().is_empty() || parsed.password().is_some() {
        return None;
    }
    Some(parsed.to_string())
}

pub fn is_safe_url(input: &str) -> bool {
    normalized_safe_url(input).is_some()
}

/// Return the same normalized value that was checked so the browser receives that value.
pub fn normalized_safe_url(input: &str) -> Option<String> {
    safe_external_url(input).or_else(|| safe_internal_url(input))
}

pub fn html_escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#x27;")
}

pub fn xml_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            '\t' | '\n' | '\r' => out.push(c),
            c if matches!(c as u32, 0x00..=0x1F | 0xFFFE | 0xFFFF) => {}
            _ => out.push(c),
        }
    }
    out
}

pub fn html_unescape(text: &str) -> String {
    if !text.contains('&') {
        return text.to_owned();
    }
    let input = text.replace('<', "&lt;");
    html_tokens(&input)
        .filter_map(|token| match token {
            html5gum::Token::String(s) => Some(String::from_utf8_lossy(&s.0).into_owned()),
            _ => None,
        })
        .collect()
}

pub fn escape_json_for_script(json: &str) -> String {
    json.replace('<', "\\u003c")
        .replace('>', "\\u003e")
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029")
}

pub fn html_tokens(html: &str) -> impl Iterator<Item = html5gum::Token> + '_ {
    let mut emitter = html5gum::DefaultEmitter::default();
    emitter.naively_switch_states(true);
    html5gum::Tokenizer::new_with_emitter(html, emitter)
        .map(|token| token.expect("string input is infallible"))
}

pub fn strip_marked(html: &str, marker: &str) -> String {
    let start = format!("<!-- {marker}:start -->");
    let end = format!("<!-- {marker}:end -->");
    let mut result = String::with_capacity(html.len());
    let mut rest = html;
    while let Some((before, block)) = rest.split_once(&start) {
        let Some((_, after)) = block.split_once(&end) else {
            break;
        };
        result.push_str(before);
        rest = after;
    }
    result.push_str(rest);
    result
}
