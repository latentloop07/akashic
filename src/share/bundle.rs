//! The share bundle: a manifest plus files, packed as zstd-compressed tar.
//!
//! Layout inside the archive:
//! - `manifest.json`
//! - `session/...`  the session in its source harness's native format (lossless). Conversion to
//!   another harness happens when the bundle is opened, so one share serves every harness.
//! - `code/...`     repository state: `commits.bundle`, `changes.patch`, `untracked/<path>`.

use std::collections::BTreeMap;
use std::io::Read;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

pub const FORMAT: u32 = 1;
/// Refuse bundles that inflate beyond this (defends against decompression bombs).
const MAX_UNPACKED: u64 = 4 << 30;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Manifest {
    pub format: u32,
    pub created_at: String,
    pub akashic_version: String,
    /// `claude` or `codex`.
    pub source: String,
    pub native_id: String,
    pub title: Option<String>,
    pub model: Option<String>,
    pub tool_version: Option<String>,
    pub started_at: Option<String>,
    pub updated_at: Option<String>,
    pub message_count: i64,
    /// Where the session ran on the sharer's machine. Rewritten to the opener's paths on open.
    pub origin: Origin,
    pub git: Option<GitState>,
    #[serde(default)]
    pub permissions: Permissions,
    /// Secrets replaced before packing, by kind.
    #[serde(default)]
    pub redactions: BTreeMap<String, usize>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Origin {
    pub cwd: Option<String>,
    pub home: Option<String>,
    /// The Claude Code config dir the session lived in (for rewriting tool-result paths).
    pub claude_home: Option<String>,
    pub codex_home: Option<String>,
    pub project_name: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct GitState {
    /// `origin` remote, with any credentials stripped.
    pub remote: Option<String>,
    pub branch: Option<String>,
    /// HEAD when the session was shared.
    pub head: String,
    /// The newest commit of HEAD's history that the remote already has (if known).
    pub remote_base: Option<String>,
    /// `code/commits.bundle` holds the commits after `remote_base` (or the whole history).
    pub has_commits_bundle: bool,
    /// `code/changes.patch` holds uncommitted changes to tracked files (binary-safe).
    pub has_patch: bool,
    /// Untracked, non-ignored files shipped under `code/untracked/`.
    #[serde(default)]
    pub untracked: Vec<String>,
    /// Paths left out (too large, or ignored-but-sensitive), with the reason.
    #[serde(default)]
    pub skipped: Vec<(String, String)>,
    /// Path of the session's cwd relative to the repository root (`""` = root).
    #[serde(default)]
    pub subdir: String,
}

/// Permission state that let the session run without prompts. Never applied silently.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Permissions {
    /// Claude Code allow rules, e.g. `Bash(npm test:*)`, `Edit`.
    #[serde(default)]
    pub allow: Vec<String>,
    #[serde(default)]
    pub deny: Vec<String>,
    /// Claude Code permission mode in effect (`default`, `acceptEdits`, `plan`, ...).
    pub claude_mode: Option<String>,
    /// Codex approval policy / sandbox mode in effect.
    pub codex_approval: Option<String>,
    pub codex_sandbox: Option<String>,
}

impl Permissions {
    pub fn is_empty(&self) -> bool {
        self.allow.is_empty()
            && self.deny.is_empty()
            && self.claude_mode.is_none()
            && self.codex_approval.is_none()
            && self.codex_sandbox.is_none()
    }
}

#[derive(Debug, Clone, Default)]
pub struct Bundle {
    pub manifest: Manifest,
    /// Archive path -> bytes.
    pub files: BTreeMap<String, Vec<u8>>,
}

impl Bundle {
    pub fn session_files(&self) -> impl Iterator<Item = (&str, &Vec<u8>)> {
        self.files
            .iter()
            .filter_map(|(k, v)| k.strip_prefix("session/").map(|rel| (rel, v)))
    }

    pub fn file(&self, path: &str) -> Option<&Vec<u8>> {
        self.files.get(path)
    }

    pub fn pack(&self) -> Result<Vec<u8>> {
        let mut tar = tar::Builder::new(Vec::new());
        let manifest = serde_json::to_vec_pretty(&self.manifest)?;
        append(&mut tar, "manifest.json", &manifest)?;
        for (path, data) in &self.files {
            append(&mut tar, path, data)?;
        }
        let raw = tar.into_inner()?;
        Ok(zstd::encode_all(raw.as_slice(), 12)?)
    }

    pub fn unpack(packed: &[u8]) -> Result<Self> {
        let decoder = zstd::Decoder::new(packed)?;
        let mut archive = tar::Archive::new(decoder.take(MAX_UNPACKED + 1));
        let mut manifest = None;
        let mut files = BTreeMap::new();
        let mut total = 0u64;
        for entry in archive.entries()? {
            let mut entry = entry?;
            if !entry.header().entry_type().is_file() {
                continue;
            }
            let path = entry.path()?.to_string_lossy().replace('\\', "/");
            check_path(&path)?;
            let mut data = Vec::with_capacity(entry.size() as usize);
            entry.read_to_end(&mut data)?;
            total += data.len() as u64;
            if total > MAX_UNPACKED {
                bail!("bundle is too large to open");
            }
            if path == "manifest.json" {
                manifest = Some(
                    serde_json::from_slice::<Manifest>(&data)
                        .context("bundle manifest is invalid")?,
                );
            } else {
                files.insert(path, data);
            }
        }
        let manifest = manifest.context("bundle has no manifest")?;
        if manifest.format > FORMAT {
            bail!(
                "this share was made by a newer akashic (format {}); please upgrade",
                manifest.format
            );
        }
        Ok(Self { manifest, files })
    }
}

fn append(tar: &mut tar::Builder<Vec<u8>>, path: &str, data: &[u8]) -> Result<()> {
    check_path(path)?;
    let mut header = tar::Header::new_gnu();
    header.set_size(data.len() as u64);
    header.set_mode(0o600);
    header.set_mtime(0);
    header.set_cksum();
    tar.append_data(&mut header, path, data)?;
    Ok(())
}

/// Archive paths must be relative and stay inside the archive.
pub fn check_path(path: &str) -> Result<()> {
    let bad = path.is_empty()
        || path.starts_with('/')
        || path.contains(['\\', '\0', ':'])
        || path
            .split('/')
            .any(|c| c.is_empty() || c == "." || c == "..");
    if bad {
        bail!("unsafe path in bundle: {path}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pack_unpack() {
        let mut b = Bundle::default();
        b.manifest.format = FORMAT;
        b.manifest.source = "claude".into();
        b.files
            .insert("session/transcript.jsonl".into(), b"{}\n".to_vec());
        let packed = b.pack().unwrap();
        let back = Bundle::unpack(&packed).unwrap();
        assert_eq!(back.manifest.source, "claude");
        assert_eq!(back.files.len(), 1);
    }

    #[test]
    fn rejects_traversal() {
        assert!(check_path("../etc/passwd").is_err());
        assert!(check_path("/abs").is_err());
        assert!(check_path("session/../../x").is_err());
        assert!(check_path("C:/x").is_err());
        assert!(check_path("session/C:/Users/x").is_err());
        assert!(check_path("a//b").is_err());
        assert!(check_path("./a").is_err());
        assert!(check_path("session/ok.jsonl").is_ok());
    }
}
