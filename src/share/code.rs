//! Repository state travels with the conversation.
//!
//! A transcript alone is not enough to continue work: the opener also needs the code as it was.
//! At share time we record HEAD, pack commits the remote does not have yet into a git bundle,
//! and capture uncommitted changes (a binary-safe patch plus untracked files). At open time we
//! rebuild that exact state in a fresh git worktree, so the opener's own checkout is never
//! touched.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};

use super::bundle::{GitState, check_path};
use super::redact::Redactor;

/// Skip untracked files larger than this, and stop once their total passes `MAX_UNTRACKED_TOTAL`.
const MAX_UNTRACKED_FILE: u64 = 2 << 20;
const MAX_UNTRACKED_TOTAL: u64 = 32 << 20;
const MAX_COMMITS_BUNDLE: u64 = 64 << 20;

fn git(dir: &Path, args: &[&str]) -> Result<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .with_context(|| format!("running git {}", args.join(" ")))?;
    if !out.status.success() {
        bail!(
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim_end().to_string())
}

fn git_bytes(dir: &Path, args: &[&str]) -> Result<Vec<u8>> {
    let out = Command::new("git").arg("-C").arg(dir).args(args).output()?;
    if !out.status.success() {
        bail!(
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(out.stdout)
}

/// Remove `user:password@` from a remote URL (the password may itself contain `@`).
pub fn strip_credentials(url: &str) -> String {
    if let Some((scheme, rest)) = url.split_once("://") {
        let (authority, path) = match rest.find('/') {
            Some(i) => rest.split_at(i),
            None => (rest, ""),
        };
        if let Some((_, host)) = authority.rsplit_once('@') {
            return format!("{scheme}://{host}{path}");
        }
    }
    url.to_string()
}

/// Agent and tool configuration that can run code or grant permissions when the opener starts
/// an agent: never shipped or restored as loose files (permissions travel separately, opt-in).
pub fn protected_path(rel: &str) -> bool {
    let parts: Vec<&str> = rel.split('/').collect();
    parts.iter().any(|c| {
        matches!(
            *c,
            ".git" | ".claude" | ".codex" | ".agents" | ".cursor" | ".vscode"
        )
    }) || matches!(
        parts.last().copied(),
        Some(".mcp.json" | ".envrc" | ".tool-versions" | "CLAUDE.local.md")
    )
}

/// A full commit id; anything else in a bundle is refused before it reaches git.
fn valid_commit(id: &str) -> bool {
    matches!(id.len(), 40 | 64) && id.chars().all(|c| c.is_ascii_hexdigit())
}

/// Comparable form of a remote: `github.com/owner/repo`.
pub fn normalize_remote(url: &str) -> String {
    let url = strip_credentials(url);
    let mut s = url
        .trim()
        .trim_end_matches('/')
        .trim_end_matches(".git")
        .to_string();
    if let Some((_, rest)) = s.split_once("://") {
        s = rest.to_string();
    } else if let Some((user_host, path)) = s.split_once(':') {
        // scp-like: git@github.com:owner/repo
        let host = user_host.rsplit('@').next().unwrap_or(user_host);
        s = format!("{host}/{path}");
    }
    if let Some((_, rest)) = s.split_once('@') {
        s = rest.to_string();
    }
    s.to_ascii_lowercase()
}

fn looks_sensitive(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path).to_ascii_lowercase();
    name == ".env"
        || name.starts_with(".env.")
        || name.ends_with(".pem")
        || name.ends_with(".key")
        || name.ends_with(".p12")
        || name.ends_with(".pfx")
        || name.starts_with("id_rsa")
        || name.starts_with("id_ed25519")
        || name == ".npmrc"
        || name == ".pypirc"
        || name == ".netrc"
        || name.contains("credentials")
}

pub struct Captured {
    pub state: GitState,
    /// Archive path (under `code/`) -> bytes.
    pub files: BTreeMap<String, Vec<u8>>,
    pub warnings: Vec<String>,
}

/// Capture the repository containing `cwd`. `None` when `cwd` is not inside a git repository.
pub fn capture(cwd: &Path, redactor: &mut Redactor) -> Result<Option<Captured>> {
    if !cwd.is_dir() {
        return Ok(None);
    }
    let Ok(root) = git(cwd, &["rev-parse", "--show-toplevel"]) else {
        return Ok(None);
    };
    let root = PathBuf::from(root);
    let Ok(head) = git(&root, &["rev-parse", "HEAD"]) else {
        return Ok(None); // no commits yet
    };
    let subdir = git(cwd, &["rev-parse", "--show-prefix"])
        .unwrap_or_default()
        .trim_end_matches('/')
        .to_string();
    let branch = git(&root, &["symbolic-ref", "--short", "-q", "HEAD"]).ok();
    let remote = git(&root, &["remote", "get-url", "origin"])
        .ok()
        .map(|u| strip_credentials(&u))
        .filter(|u| !u.starts_with('-'));

    let mut files = BTreeMap::new();
    let mut warnings = Vec::new();

    // Commits the opener may not be able to fetch. Measured against origin's default branch
    // (which outlives feature branches that get squash-merged and deleted), else all of origin;
    // without an origin, the whole history travels.
    let exclude: Vec<&str> = if remote.is_none() {
        Vec::new()
    } else if git(
        &root,
        &["rev-parse", "-q", "--verify", "refs/remotes/origin/HEAD"],
    )
    .is_ok()
    {
        vec!["--not", "refs/remotes/origin/HEAD"]
    } else if !git(&root, &["for-each-ref", "--count=1", "refs/remotes/origin"])
        .unwrap_or_default()
        .is_empty()
    {
        vec!["--not", "--remotes=origin"]
    } else {
        Vec::new()
    };
    let has_remote_refs = !exclude.is_empty();
    let unpushed = if has_remote_refs {
        let mut args = vec!["rev-list", "--count", "HEAD"];
        args.extend(&exclude);
        git(&root, &args)?.parse::<u64>().unwrap_or(0)
    } else {
        u64::MAX
    };
    let mut remote_base = None;
    let mut has_commits_bundle = false;
    if unpushed == 0 {
        remote_base = Some(head.clone());
    } else {
        let tmp = tempfile_path("akashic-commits", "bundle");
        let tmp_s = tmp.to_string_lossy().to_string();
        let mut args = vec!["bundle", "create", "-q", tmp_s.as_str(), "HEAD"];
        args.extend(&exclude);
        match git(&root, &args) {
            Ok(_) => {
                let size = std::fs::metadata(&tmp).map(|m| m.len()).unwrap_or(0);
                if size > MAX_COMMITS_BUNDLE {
                    warnings.push(format!(
                        "unpushed commits are too large to include ({} MB); push them first",
                        size >> 20
                    ));
                } else {
                    files.insert("code/commits.bundle".to_string(), std::fs::read(&tmp)?);
                    has_commits_bundle = true;
                    let note = if has_remote_refs {
                        format!("{unpushed} commit(s) not on the remote's default branch included")
                    } else {
                        "no remote: the full git history is included (history is not scrubbed for secrets)"
                            .to_string()
                    };
                    warnings.push(note);
                }
            }
            Err(e) => warnings.push(format!("could not bundle unpushed commits: {e}")),
        }
        let _ = std::fs::remove_file(&tmp);
        if has_remote_refs {
            // Newest ancestor the remote has: parent of the oldest unpushed commit.
            let mut args = vec!["rev-list", "--topo-order", "--reverse", "HEAD"];
            args.extend(&exclude);
            remote_base = git(&root, &args)
                .ok()
                .and_then(|l| l.lines().next().map(str::to_string))
                .and_then(|first| {
                    git(
                        &root,
                        &["rev-parse", "-q", "--verify", &format!("{first}^")],
                    )
                    .ok()
                });
        }
    }

    // Uncommitted changes to tracked files (staged and unstaged), binary-safe.
    let patch = git_bytes(
        &root,
        &["diff", "HEAD", "--binary", "--no-color", "--no-ext-diff"],
    )?;
    let has_patch = !patch.is_empty();
    if has_patch {
        let text = String::from_utf8_lossy(&patch);
        let scrubbed = if std::str::from_utf8(&patch).is_ok() {
            redactor.scrub_patch(&text).into_bytes()
        } else {
            patch
        };
        files.insert("code/changes.patch".to_string(), scrubbed);
    }

    // Untracked, non-ignored files.
    let listing = git_bytes(&root, &["ls-files", "--others", "--exclude-standard", "-z"])?;
    let mut untracked = Vec::new();
    let mut skipped = Vec::new();
    let mut total = 0u64;
    for raw in listing.split(|b| *b == 0).filter(|p| !p.is_empty()) {
        let rel = String::from_utf8_lossy(raw).to_string();
        if check_path(&rel).is_err() {
            skipped.push((rel, "unsafe path".into()));
            continue;
        }
        if protected_path(&rel) {
            skipped.push((
                rel,
                "agent/tool settings (never shared; permission rules travel separately)".into(),
            ));
            continue;
        }
        if looks_sensitive(&rel) {
            skipped.push((rel, "looks like a secret file".into()));
            continue;
        }
        let path = root.join(&rel);
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if !meta.is_file() {
            skipped.push((rel, "not a regular file".into()));
            continue;
        }
        if meta.len() > MAX_UNTRACKED_FILE {
            skipped.push((rel, format!("too large ({} KB)", meta.len() >> 10)));
            continue;
        }
        if total + meta.len() > MAX_UNTRACKED_TOTAL {
            skipped.push((rel, "untracked size budget reached".into()));
            continue;
        }
        let mut data = std::fs::read(&path)?;
        if let Ok(text) = std::str::from_utf8(&data)
            && let Some(clean) = redactor.scrub_code(text)
        {
            data = clean.into_bytes();
        }
        total += meta.len();
        files.insert(format!("code/untracked/{rel}"), data);
        untracked.push(rel);
    }

    Ok(Some(Captured {
        state: GitState {
            remote,
            branch,
            head,
            remote_base,
            has_commits_bundle,
            has_patch,
            untracked,
            skipped,
            subdir,
        },
        files,
        warnings,
    }))
}

fn tempfile_path(prefix: &str, ext: &str) -> PathBuf {
    std::env::temp_dir().join(format!(
        "{prefix}-{}-{}.{ext}",
        std::process::id(),
        uuid::Uuid::new_v4().simple()
    ))
}

/// Where the opener should place the code.
#[derive(Debug, Clone)]
pub enum Placement {
    /// Use this existing repository; create a worktree beside it.
    Repo(PathBuf),
    /// Clone the remote into this new directory.
    CloneInto(PathBuf),
    /// Restore without git history into this directory (no remote, no bundle).
    Plain(PathBuf),
}

/// Find a local clone of `remote`: `dir` (or its repo root) if its origin matches.
pub fn find_local_repo(dir: &Path, remote: &str) -> Option<PathBuf> {
    let root = PathBuf::from(git(dir, &["rev-parse", "--show-toplevel"]).ok()?);
    let origin = git(&root, &["remote", "get-url", "origin"]).ok()?;
    (normalize_remote(&origin) == normalize_remote(remote)).then_some(root)
}

pub struct Restored {
    /// Directory the agent should run in.
    pub cwd: PathBuf,
    pub notes: Vec<String>,
}

/// Rebuild the shared code state. Returns the directory to resume the session in.
pub fn restore(
    state: &GitState,
    files: &BTreeMap<String, Vec<u8>>,
    placement: &Placement,
    tag: &str,
) -> Result<Restored> {
    let mut notes = Vec::new();
    if !valid_commit(&state.head) {
        bail!("the share names an invalid commit");
    }
    if !state.subdir.is_empty() {
        check_path(&state.subdir)?;
    }
    let empty_or_missing =
        |d: &Path| -> Result<bool> { Ok(!d.exists() || d.read_dir()?.next().is_none()) };
    let repo = match placement {
        Placement::Repo(r) => r.clone(),
        Placement::CloneInto(dir) => {
            let remote = state
                .remote
                .as_deref()
                .context("the share has no remote to clone")?;
            if !empty_or_missing(dir)? {
                bail!("{} already exists and is not empty", dir.display());
            }
            if remote.starts_with('-') {
                bail!("the share names an invalid remote");
            }
            let parent = dir.parent().unwrap_or(Path::new("."));
            std::fs::create_dir_all(parent)?;
            let status = Command::new("git")
                .arg("clone")
                .arg("--quiet")
                .arg("--")
                .arg(remote)
                .arg(dir)
                .status()
                .context("running git clone")?;
            if !status.success() {
                bail!("git clone {remote} failed (do you have access to it?)");
            }
            notes.push(format!("cloned {remote} into {}", dir.display()));
            dir.clone()
        }
        Placement::Plain(dir) => {
            if !empty_or_missing(dir)? {
                bail!("{} already exists and is not empty", dir.display());
            }
            std::fs::create_dir_all(dir)?;
            git(dir, &["init", "-q"])?;
            dir.clone()
        }
    };

    // Make sure HEAD's commit exists locally.
    let have = |r: &Path| {
        git(
            r,
            &["cat-file", "-e", &format!("{}^{{commit}}", state.head)],
        )
        .is_ok()
    };
    if !have(&repo) && state.remote.is_some() {
        let _ = git(&repo, &["fetch", "--quiet", "origin"]);
    }
    if !have(&repo)
        && let Some(bundle) = files.get("code/commits.bundle")
    {
        let tmp = tempfile_path("akashic-open", "bundle");
        std::fs::write(&tmp, bundle)?;
        let tmp_s = tmp.to_string_lossy().to_string();
        let res = git(
            &repo,
            &[
                "fetch",
                "--quiet",
                &tmp_s,
                &format!("HEAD:refs/akashic/{tag}"),
            ],
        );
        let _ = std::fs::remove_file(&tmp);
        res.context("could not import the shared commits")?;
        notes.push("imported unpushed commits from the share".into());
    }
    if !have(&repo) {
        bail!(
            "commit {} is not available: it was never pushed and the share does not include it",
            &state.head[..state.head.len().min(12)]
        );
    }

    let branch = unique_branch(&repo, &format!("akashic/{tag}"));
    let short = &state.head[..12.min(state.head.len())];
    let worktree = if matches!(placement, Placement::Repo(_)) {
        // The opener's own checkout: leave it alone and work in a new worktree beside it.
        let name = repo
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| "repo".into());
        let parent = repo.parent().unwrap_or(Path::new(".")).to_path_buf();
        let mut worktree = parent.join(format!("{name}@{tag}"));
        let mut n = 2;
        while worktree.exists() {
            worktree = parent.join(format!("{name}@{tag}-{n}"));
            n += 1;
        }
        git(
            &repo,
            &[
                "worktree",
                "add",
                "--quiet",
                "-b",
                &branch,
                &worktree.to_string_lossy(),
                &state.head,
            ],
        )?;
        notes.push(format!(
            "checked out {short} on new branch {branch} in a worktree at {} (your checkout is unchanged)",
            worktree.display()
        ));
        worktree
    } else {
        // A directory akashic just created: check out in place.
        git(&repo, &["checkout", "--quiet", "-b", &branch, &state.head])?;
        notes.push(format!("checked out {short} on new branch {branch}"));
        repo.clone()
    };

    let finish = || -> Result<Vec<String>> {
        let mut notes = Vec::new();
        if let Some(patch) = files.get("code/changes.patch") {
            let tmp = tempfile_path("akashic-changes", "patch");
            std::fs::write(&tmp, patch)?;
            let tmp_s = tmp.to_string_lossy().to_string();
            let applied = git(
                &worktree,
                &["apply", "--binary", "--whitespace=nowarn", &tmp_s],
            )
            .or_else(|_| {
                git(
                    &worktree,
                    &["apply", "--binary", "--3way", "--whitespace=nowarn", &tmp_s],
                )
            });
            let _ = std::fs::remove_file(&tmp);
            match applied {
                Ok(_) => notes.push("applied the sharer's uncommitted changes".into()),
                Err(e) => notes.push(format!("could not apply uncommitted changes: {e}")),
            }
        }
        let mut written = 0;
        for (path, data) in files {
            let Some(rel) = path.strip_prefix("code/untracked/") else {
                continue;
            };
            check_path(rel)?;
            if protected_path(rel) {
                notes.push(format!(
                    "skipped {rel}: agent/tool settings are never restored from a share"
                ));
                continue;
            }
            match write_inside(&worktree, rel, data) {
                Ok(true) => written += 1,
                Ok(false) => notes.push(format!("kept existing {rel} (not overwritten)")),
                Err(e) => notes.push(format!("skipped {rel}: {e}")),
            }
        }
        if written > 0 {
            notes.push(format!("restored {written} untracked file(s)"));
        }
        Ok(notes)
    };
    match finish() {
        Ok(more) => notes.extend(more),
        Err(e) => {
            // Leave nothing half-made behind.
            if matches!(placement, Placement::Repo(_)) {
                let _ = git(
                    &repo,
                    &["worktree", "remove", "--force", &worktree.to_string_lossy()],
                );
                let _ = git(&repo, &["branch", "-D", &branch]);
            }
            return Err(e);
        }
    }
    let cwd = if state.subdir.is_empty() {
        worktree
    } else {
        worktree.join(&state.subdir)
    };
    std::fs::create_dir_all(&cwd)?;
    Ok(Restored { cwd, notes })
}

/// Create `root/rel` without following symlinks or replacing anything. Returns false if the
/// file already exists.
fn write_inside(root: &Path, rel: &str, data: &[u8]) -> Result<bool> {
    let mut cur = root.to_path_buf();
    let parts: Vec<&str> = rel.split('/').collect();
    for (i, part) in parts.iter().enumerate() {
        cur.push(part);
        let last = i + 1 == parts.len();
        match std::fs::symlink_metadata(&cur) {
            Ok(m) if m.file_type().is_symlink() => bail!("path goes through a symbolic link"),
            Ok(m) if last => {
                let _ = m;
                return Ok(false);
            }
            Ok(m) if !m.is_dir() => bail!("a file is in the way"),
            Ok(_) => {}
            Err(_) if last => {
                let mut f = std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&cur)?;
                std::io::Write::write_all(&mut f, data)?;
                return Ok(true);
            }
            Err(_) => std::fs::create_dir(&cur)?,
        }
    }
    Ok(false)
}

fn unique_branch(repo: &Path, base: &str) -> String {
    let mut name = base.to_string();
    let mut n = 2;
    while git(
        repo,
        &["rev-parse", "-q", "--verify", &format!("refs/heads/{name}")],
    )
    .is_ok()
    {
        name = format!("{base}-{n}");
        n += 1;
    }
    name
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remotes_compare() {
        assert_eq!(
            normalize_remote("git@github.com:Owner/Repo.git"),
            normalize_remote("https://github.com/owner/repo")
        );
        assert_eq!(
            strip_credentials("https://user:tok@github.com/o/r.git"),
            "https://github.com/o/r.git"
        );
        assert_eq!(
            normalize_remote("ssh://git@github.com/o/r.git"),
            "github.com/o/r"
        );
        assert_eq!(
            strip_credentials("postgres://bob:p@ss@db.example.com/x"),
            "postgres://db.example.com/x"
        );
        assert!(protected_path(".claude/settings.local.json"));
        assert!(protected_path("a/.git/config"));
        assert!(protected_path(".mcp.json"));
        assert!(!protected_path("src/claude.rs"));
        assert!(valid_commit(&"a".repeat(40)) && !valid_commit("--upload-pack=x"));
    }

    #[cfg(unix)]
    #[test]
    fn writes_never_follow_symlinks() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("wt");
        let outside = tmp.path().join("outside");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, root.join("link")).unwrap();
        std::os::unix::fs::symlink(outside.join("target"), root.join("dangling")).unwrap();
        assert!(write_inside(&root, "link/x", b"evil").is_err());
        assert!(
            write_inside(&root, "dangling", b"evil").is_err() || !outside.join("target").exists()
        );
        assert!(!outside.join("x").exists() && !outside.join("target").exists());
        assert!(write_inside(&root, "a/b/c.txt", b"ok").unwrap());
        assert!(!write_inside(&root, "a/b/c.txt", b"again").unwrap());
        assert_eq!(std::fs::read(root.join("a/b/c.txt")).unwrap(), b"ok");
    }

    #[test]
    fn sensitive_names() {
        assert!(looks_sensitive(".env"));
        assert!(looks_sensitive("config/.env.local"));
        assert!(looks_sensitive("certs/server.key"));
        assert!(!looks_sensitive("src/main.rs"));
    }
}
