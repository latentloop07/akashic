//! Where encrypted shares are stored, and the share code that points at them.
//!
//! Share link: `https://<landing page>/#<token>`, where the token is the base58 of `v1 | gist id |
//! key seed`. The token sits after `#`, which browsers never send to a server, so the landing page
//! (a static GitHub Pages site) never sees the key. Also accepted: `akashic://<token>`, the older
//! `akashic://open/g/<gist>#<key>` and `ak1.g.<gist>.<key>`.
//! - `g` = a secret GitHub gist (created with the sharer's `gh` login; anyone with the code can
//!   download it, nobody without the key can read it).
//!
//! The key is base64url, which never contains `.`, so the code splits unambiguously.

use std::process::Command;

use anyhow::{Context, Result, bail};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde_json::Value;

use super::crypto::ShareKey;

/// Gist files are kept well under GitHub's per-file display/API limits.
const CHUNK: usize = 4 << 20;
const MAX_DOWNLOAD: u64 = 512 << 20;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShareCode {
    pub gist_id: String,
    pub key: ShareKey,
}

/// Version byte of the compact link payload.
const LINK_V1: u8 = 1;

/// Landing page that share links point at (static; it only reads the part after `#`).
pub const DEFAULT_LINK_BASE: &str = "https://luna-prompts.github.io/akashic/";

/// Earlier landing pages; links made with them still open (that page now redirects here).
pub const LEGACY_LINK_BASES: &[&str] = &["https://latentloop07.github.io/akashic-links/"];

/// The landing page for new links: `AKASHIC_LINK_BASE` if set (empty = `akashic://` links).
pub fn link_base() -> Option<String> {
    match std::env::var("AKASHIC_LINK_BASE") {
        Ok(v) if v.trim().is_empty() => None,
        Ok(v) => Some(v.trim().to_string()),
        Err(_) => Some(DEFAULT_LINK_BASE.to_string()),
    }
}

fn strip_wrapping(text: &str) -> &str {
    let mut t = text;
    loop {
        let next = t
            .trim()
            .trim_matches(|c| matches!(c, '<' | '>' | '"' | '\'' | '`' | '(' | ')' | '[' | ']'))
            .trim_end_matches(['.', ',', ';', ':', '!', '?']);
        if next.len() == t.len() {
            return next;
        }
        t = next;
    }
}

impl ShareCode {
    /// The link people paste or click.
    ///
    /// Compact form: `akashic://<base58>` where the payload is `v1 | gist id (16 bytes) | seed
    /// (16 bytes)`. Gists with non-standard ids, or keys from older shares, use the long form
    /// `akashic://open/g/<gist>#<key>`.
    pub fn to_link(&self) -> String {
        format!("akashic://{}", self.token())
    }

    /// The link to hand out: the web landing page when there is one, else `akashic://`.
    pub fn to_share_link(&self) -> String {
        match link_base() {
            Some(base) => self.to_web_link(&base),
            None => self.to_link(),
        }
    }

    /// `<base>#<token>`: clickable in chat apps and mail; the browser keeps the token local.
    pub fn to_web_link(&self, base: &str) -> String {
        format!("{base}#{}", self.token())
    }

    /// The command to send: pasted into any terminal, it installs akashic if needed (or updates
    /// it), then opens this share. Only for the official page, which serves the script at `open`;
    /// with another landing page, falls back to `akashic open <link>`.
    pub fn open_command(&self) -> String {
        let token = self.token();
        match link_base().filter(|b| b == DEFAULT_LINK_BASE) {
            Some(base) if token.chars().all(|c| c.is_ascii_alphanumeric()) => {
                format!("curl -fsSL {base}open | sh -s {token}")
            }
            Some(base) => format!("curl -fsSL {base}open | sh -s '{}'", self.to_link()),
            None => format!("akashic open '{}'", self.to_share_link()),
        }
    }

    /// What follows `akashic://`.
    fn token(&self) -> String {
        if let (Some(seed), Ok(gist)) = (self.key.seed(), hex::decode(&self.gist_id))
            && gist.len() == 16
            && self.gist_id == self.gist_id.to_ascii_lowercase()
        {
            let mut payload = Vec::with_capacity(33);
            payload.push(LINK_V1);
            payload.extend_from_slice(&gist);
            payload.extend_from_slice(seed);
            return crate::util::base58_encode(&payload);
        }
        format!("open/g/{}#{}", self.gist_id, self.key.to_text())
    }

    /// Compact form, also accepted by `open`.
    pub fn to_text(&self) -> String {
        format!("ak1.g.{}.{}", self.gist_id, self.key.to_text())
    }

    /// Accepts every link form, also when a chat app wrapped it in quotes, brackets or added
    /// trailing punctuation.
    pub fn parse(text: &str) -> Option<Self> {
        let t = strip_wrapping(text);
        // Web form: any https page with the token after `#` (the landing page may move).
        if let Some(url) = t.strip_prefix("https://")
            && let Some((_, frag)) = url.split_once('#')
        {
            let frag = frag.trim_start_matches('/');
            if frag.starts_with("ak1.") || frag.starts_with("akashic://") {
                return Self::parse(frag);
            }
            return Self::parse(&format!("akashic://{frag}"));
        }
        // A bare compact token, as the one-line command passes it.
        if is_bare_token(t) {
            return Self::parse(&format!("akashic://{t}"));
        }
        let (gist_id, key) = if let Some(rest) = t.strip_prefix("akashic://") {
            let rest = rest.trim_end_matches('/');
            if let Some((path, key)) = rest.split_once('#') {
                let gist = path.trim_end_matches('/').strip_prefix("open/g/")?;
                (gist.to_string(), ShareKey::from_text(key).ok()?)
            } else {
                let payload = crate::util::base58_decode(rest)?;
                if payload.len() != 33 || payload[0] != LINK_V1 {
                    return None;
                }
                let seed: [u8; crate::share::crypto::SEED_LEN] = payload[17..].try_into().ok()?;
                (hex::encode(&payload[1..17]), ShareKey::from_seed(seed))
            }
        } else {
            let mut parts = t.split('.');
            if parts.next()? != "ak1" || parts.next()? != "g" {
                return None;
            }
            let gist = parts.next()?.to_string();
            let key = parts.next()?;
            if parts.next().is_some() {
                return None;
            }
            (gist, ShareKey::from_text(key).ok()?)
        };
        if gist_id.is_empty() || !gist_id.chars().all(|c| c.is_ascii_alphanumeric()) {
            return None;
        }
        Some(Self { gist_id, key })
    }

    /// True if `text` looks like a share (so `akashic <link>` can mean `akashic open <link>`).
    pub fn looks_like(text: &str) -> bool {
        let t = strip_wrapping(text);
        t.starts_with("akashic://")
            || t.starts_with("ak1.")
            || is_bare_token(t)
            || (t.starts_with("https://") && Self::parse(t).is_some())
            || known_page(t)
    }
}

/// Looks like a compact token (possibly damaged): base58, roughly the right length.
fn is_bare_token(t: &str) -> bool {
    (30..=60).contains(&t.len())
        && t.bytes()
            .all(|b| b.is_ascii_alphanumeric() && !matches!(b, b'0' | b'O' | b'I' | b'l'))
}

/// A link to one of akashic's landing pages, even if its token is damaged.
fn known_page(t: &str) -> bool {
    link_base()
        .into_iter()
        .chain([DEFAULT_LINK_BASE.to_string()])
        .chain(LEGACY_LINK_BASES.iter().map(|b| b.to_string()))
        .any(|b| t.starts_with(&b) && t.len() > b.len())
}

fn gh_available() -> bool {
    Command::new("gh")
        .args(["auth", "status"])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

/// Upload an encrypted envelope as a secret gist. Returns the gist id.
pub fn upload(envelope: &[u8], description: &str) -> Result<String> {
    if !gh_available() {
        bail!(
            "sharing by code uses a secret GitHub gist and needs the GitHub CLI signed in \
             (`gh auth login`). Or share a file instead: akashic share --file chat.akashic"
        );
    }
    let dir = tempfile_dir()?;
    let mut paths = Vec::new();
    for (name, text) in to_parts(envelope) {
        let p = dir.join(name);
        std::fs::write(&p, text)?;
        paths.push(p);
    }
    let out = Command::new("gh")
        .args(["gist", "create", "--desc", description])
        .args(&paths)
        .output()
        .context("running gh gist create")?;
    let _ = std::fs::remove_dir_all(&dir);
    if !out.status.success() {
        bail!(
            "gh gist create failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    let url = String::from_utf8_lossy(&out.stdout);
    let id = url
        .lines()
        .rev()
        .find_map(|l| l.trim().rsplit('/').next().filter(|s| !s.is_empty()))
        .map(str::to_string)
        .context("could not read the gist id from gh's output")?;
    Ok(id)
}

fn get(url: &str) -> Result<Vec<u8>> {
    let mut resp = ureq::get(url)
        .header("User-Agent", concat!("akashic/", env!("CARGO_PKG_VERSION")))
        .header("Accept", "application/vnd.github+json")
        .call()
        .map_err(|e| match e {
            ureq::Error::StatusCode(404) => {
                anyhow::anyhow!("share not found: it may have been revoked or the code is wrong")
            }
            ureq::Error::StatusCode(403) => anyhow::anyhow!(
                "GitHub refused the request (rate limit?). Try again later, or sign in with `gh auth login`"
            ),
            other => anyhow::anyhow!("download failed: {other}"),
        })?;
    Ok(resp
        .body_mut()
        .with_config()
        .limit(MAX_DOWNLOAD)
        .read_to_vec()?)
}

/// GitHub API base; overridable so tests can serve gists locally.
fn api_base() -> String {
    std::env::var("AKASHIC_GITHUB_API")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "https://api.github.com".to_string())
}

/// Split an envelope into gist file contents (name, text), as `upload` stores it.
pub fn to_parts(envelope: &[u8]) -> Vec<(String, String)> {
    let text = STANDARD.encode(envelope);
    text.as_bytes()
        .chunks(CHUNK)
        .enumerate()
        .map(|(i, c)| {
            (
                format!("akashic-share.part{i:03}"),
                String::from_utf8_lossy(c).to_string(),
            )
        })
        .collect()
}

/// Download a share's envelope from its gist.
pub fn download(gist_id: &str) -> Result<Vec<u8>> {
    let meta: Value = serde_json::from_slice(&get(&format!(
        "{}/gists/{gist_id}",
        api_base().trim_end_matches('/')
    ))?)
    .context("unexpected response from GitHub")?;
    let files = meta
        .get("files")
        .and_then(Value::as_object)
        .context("the gist has no files")?;
    let mut names: Vec<&String> = files
        .keys()
        .filter(|n| n.starts_with("akashic-share.part"))
        .collect();
    if names.is_empty() {
        bail!("this gist is not an akashic share");
    }
    names.sort();
    let mut text = String::new();
    for name in names {
        let f = &files[name];
        let truncated = f.get("truncated").and_then(Value::as_bool).unwrap_or(false);
        match f.get("content").and_then(Value::as_str) {
            Some(c) if !truncated => text.push_str(c),
            _ => {
                let raw = f
                    .get("raw_url")
                    .and_then(Value::as_str)
                    .context("gist file has no raw url")?;
                if !raw.starts_with("https://gist.githubusercontent.com/") {
                    bail!("unexpected gist file location");
                }
                text.push_str(&String::from_utf8(get(raw)?).context("share is not text")?);
            }
        }
    }
    STANDARD
        .decode(text.trim().as_bytes())
        .context("the share data is damaged")
}

/// Delete the gist behind a share (only works for the account that created it).
pub fn revoke(gist_id: &str) -> Result<()> {
    let out = Command::new("gh")
        .args(["gist", "delete", gist_id, "--yes"])
        .output()
        .context("running gh gist delete")?;
    if !out.status.success() {
        bail!(
            "could not delete the share: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(())
}

fn tempfile_dir() -> Result<std::path::PathBuf> {
    let d = std::env::temp_dir().join(format!("akashic-up-{}", uuid::Uuid::new_v4().simple()));
    std::fs::create_dir_all(&d)?;
    Ok(d)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn code_round_trip() {
        // Standard 32-hex gist id + seed key: compact link.
        let c = ShareCode {
            gist_id: "6ba5d776fceebad13adc1b598ea3dfc8".into(),
            key: ShareKey::generate(),
        };
        let l = c.to_link();
        assert!(
            l.starts_with("akashic://") && !l.contains('#') && !l[10..].contains('/'),
            "{l}"
        );
        assert!(l.len() <= 10 + 46, "{} chars: {l}", l.len());
        assert_eq!(ShareCode::parse(&l), Some(c.clone()));
        for wrapped in [
            format!("<{l}>"),
            format!("'{l}'"),
            format!("({l})."),
            format!("  {l}\n"),
        ] {
            assert_eq!(ShareCode::parse(&wrapped), Some(c.clone()), "{wrapped}");
        }
        assert_eq!(ShareCode::parse(&c.to_text()), Some(c.clone()));
        assert!(ShareCode::looks_like(&l));

        // Older links keep working.
        let old_key = ShareKey::from_key([9; 32]);
        let old = ShareCode {
            gist_id: "6ba5d776fceebad13adc1b598ea3dfc8".into(),
            key: old_key,
        };
        let long = old.to_link();
        assert!(long.starts_with("akashic://open/g/6ba5d776fceebad13adc1b598ea3dfc8#"));
        assert_eq!(ShareCode::parse(&long), Some(old.clone()));
        // Non-standard gist ids fall back to the long form.
        let odd = ShareCode {
            gist_id: "abc123".into(),
            key: ShareKey::generate(),
        };
        assert_eq!(ShareCode::parse(&odd.to_link()), Some(odd.clone()));

        assert!(ShareCode::parse("akashic://open/g/../x#k").is_none());
        assert!(ShareCode::parse("akashic://notbase58!!").is_none());
        assert!(ShareCode::parse("hello").is_none());
        // Web links carry the same token after `#`, on any host.
        let web = c.to_web_link(DEFAULT_LINK_BASE);
        assert!(web.starts_with("https://") && web.contains("/#"), "{web}");
        assert_eq!(ShareCode::parse(&web), Some(c.clone()));
        assert_eq!(ShareCode::parse(&format!("<{web}>.")), Some(c.clone()));
        assert!(ShareCode::looks_like(&web));
        let cmd = c.open_command();
        assert!(
            cmd.starts_with("curl -fsSL https://") && cmd.contains("/open | sh -s "),
            "{cmd}"
        );
        let arg = cmd.rsplit(' ').next().unwrap();
        assert_eq!(
            ShareCode::parse(&format!("akashic://{arg}")),
            Some(c.clone())
        );
        assert!(old.open_command().ends_with('\''));
        for old in LEGACY_LINK_BASES {
            assert_eq!(ShareCode::parse(&c.to_web_link(old)), Some(c.clone()));
        }
        let moved = format!("https://example.org/s#/{}", &l["akashic://".len()..]);
        assert_eq!(ShareCode::parse(&moved), Some(c.clone()));
        let legacy_web = odd.to_web_link(DEFAULT_LINK_BASE);
        assert_eq!(ShareCode::parse(&legacy_web), Some(odd.clone()));
        assert!(!ShareCode::looks_like("https://example.org/page#section"));
        assert!(ShareCode::parse("https://example.org/").is_none());
        // Bare tokens (as the one-line command passes them) parse; damaged ones are recognized.
        let bare = &l["akashic://".len()..];
        assert_eq!(ShareCode::parse(bare), Some(c.clone()));
        assert!(ShareCode::parse(&bare[..bare.len() - 3]).is_none());
        assert!(ShareCode::looks_like(&bare[..bare.len() - 3]));
        assert!(ShareCode::looks_like(&format!(
            "{DEFAULT_LINK_BASE}#{}",
            &bare[..10]
        )));
        assert!(!ShareCode::looks_like("498068ab"));
        assert!(!ShareCode::looks_like(
            "498068ab-95de-4af8-8c6c-cca72149deb7"
        ));
        // A corrupted compact link is rejected, never mis-parsed.
        let mut bad = l.clone();
        bad.pop();
        assert!(ShareCode::parse(&bad).is_none());
    }
}
