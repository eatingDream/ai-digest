use std::{
    collections::BTreeMap,
    fs,
    io::{self, Read as _},
    path::Path,
};

use anyhow::Result;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

use super::{atomic_write_text, stage_write_text, ParsedIssue};

pub const IR_SCHEMA_VERSION: u32 = 1;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct DigestBuildState {
    pub schema: u32,
    #[serde(default)]
    pub sources: BTreeMap<String, CachedSourceIr>,
    #[serde(default)]
    pub pages: BTreeMap<String, CachedPageArtifact>,
    #[serde(default)]
    pub markdowns: BTreeMap<String, CachedMarkdownArtifact>,
    #[serde(default)]
    pub privacy_patterns_hash: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CachedSourceIr {
    pub raw_sha256: String,
    pub parsed: ParsedIssue,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CachedPageArtifact {
    pub dep_key: String,
    pub plain_sha256: String,
    pub public_sha256: String,
    #[serde(default)]
    pub enc_fingerprint: String,
    #[serde(default)]
    pub script_hashes: Vec<String>,
    #[serde(default)]
    pub privacy_clean: bool,
    #[serde(default)]
    pub verified: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CachedMarkdownArtifact {
    pub dep_key: String,
    pub md_sha256: String,
    #[serde(default)]
    pub privacy_clean: bool,
}

pub fn sha256_hex(data: &[u8]) -> String {
    hex::encode(Sha256::digest(data))
}

pub fn sha256_file_hex(path: &Path) -> io::Result<Option<String>> {
    let meta = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    if !meta.file_type().is_file() {
        return Ok(None);
    }
    let mut file = fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 32 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(Some(hex::encode(hasher.finalize())))
}

pub fn load_build_state(path: &Path) -> DigestBuildState {
    let Ok(raw) = fs::read_to_string(path) else {
        return DigestBuildState {
            schema: IR_SCHEMA_VERSION,
            ..DigestBuildState::default()
        };
    };
    match serde_json::from_str::<DigestBuildState>(&raw) {
        Ok(state) if state.schema == IR_SCHEMA_VERSION => state,
        _ => DigestBuildState {
            schema: IR_SCHEMA_VERSION,
            ..DigestBuildState::default()
        },
    }
}

pub fn save_build_state(path: &Path, state: &DigestBuildState, atomic: bool) -> Result<()> {
    let text = serde_json::to_string(state)?;
    if atomic {
        atomic_write_text(path, &text)?;
    } else {
        stage_write_text(path, &text)?;
    }
    Ok(())
}
