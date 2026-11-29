use std::{fmt::Write, sync::LazyLock};

use sha2::{Digest, Sha256};

include!(concat!(env!("OUT_DIR"), "/web_assets.rs"));

pub static FAVICON_HREF: LazyLock<String> = LazyLock::new(|| {
    let digest = Sha256::digest(FAVICON_SVG.as_bytes());
    let mut short = String::with_capacity(8);
    for byte in &digest[..4] {
        let _ = write!(short, "{byte:02x}");
    }
    format!("/favicon.svg?v={short}")
});
