//! The raw vault: byte-exact copies of every source file, kept forever.
//!
//! Guarantees:
//! - Nothing in the vault is deleted by agentlog. A rewritten source keeps the previous copy as
//!   `<key>.v<N>` (or `<key>.v<N>.zst`).
//! - Constant memory: sources are streamed. An append is detected by hashing the source's first
//!   `vault_size` bytes and comparing with the vault's recorded SHA-256, then only the tail is copied.
//! - Cold files (no change for a configurable period) are zstd-compressed in place; a compressed
//!   copy is transparently decompressed if its source grows again.
//! - Crash safety: new files are written to a temp file, fsynced, then renamed. If both `<key>` and
//!   `<key>.zst` exist after a crash, the plain file is authoritative.

use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use anyhow::{Context, Result};
use sha2::{Digest, Sha256};

const BUF: usize = 1 << 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MirrorOutcome {
    Unchanged,
    New,
    Appended,
    /// The source was rewritten; the previous copy was kept as a numbered version.
    Rotated,
}

#[derive(Debug, Clone)]
pub struct MirrorResult {
    pub outcome: MirrorOutcome,
    pub size: u64,
    pub sha256: String,
}

pub struct Vault {
    root: PathBuf,
}

impl Vault {
    pub fn open(root: PathBuf) -> Result<Self> {
        fs::create_dir_all(&root)
            .with_context(|| format!("creating vault at {}", root.display()))?;
        restrict_permissions(&root);
        Ok(Self { root })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    fn plain(&self, key: &str) -> PathBuf {
        self.root.join(key)
    }

    fn zst(&self, key: &str) -> PathBuf {
        self.root.join(format!("{key}.zst"))
    }

    /// The file currently holding `key`'s content, and whether it is compressed.
    pub fn locate(&self, key: &str) -> Option<(PathBuf, bool)> {
        let plain = self.plain(key);
        if plain.is_file() {
            return Some((plain, false));
        }
        let zst = self.zst(key);
        zst.is_file().then_some((zst, true))
    }

    /// A buffered reader over `key`'s content starting at byte `offset`.
    pub fn reader_at(&self, key: &str, offset: u64) -> Result<Box<dyn BufRead + Send>> {
        let (path, compressed) = self
            .locate(key)
            .with_context(|| format!("{key} is not in the vault"))?;
        let mut file = File::open(&path)?;
        if compressed {
            let mut dec = zstd::Decoder::new(file)?;
            io::copy(&mut (&mut dec).take(offset), &mut io::sink())?;
            Ok(Box::new(BufReader::with_capacity(BUF, dec)))
        } else {
            file.seek(SeekFrom::Start(offset))?;
            Ok(Box::new(BufReader::with_capacity(BUF, file)))
        }
    }

    /// Bytes `[start, start+len)` of `key`'s content (short if the content is shorter).
    pub fn read_range(&self, key: &str, start: u64, len: u64) -> Result<Vec<u8>> {
        let mut out = Vec::with_capacity(len as usize);
        self.reader_at(key, start)?
            .take(len)
            .read_to_end(&mut out)?;
        Ok(out)
    }

    pub fn read_all(&self, key: &str) -> Result<Vec<u8>> {
        let mut out = Vec::new();
        self.reader_at(key, 0)?.read_to_end(&mut out)?;
        Ok(out)
    }

    /// Size and SHA-256 of what the vault holds for `key`, by streaming it.
    pub fn measure(&self, key: &str) -> Result<(u64, String)> {
        let mut hasher = Sha256::new();
        let n = io::copy(&mut self.reader_at(key, 0)?, &mut HashWriter(&mut hasher))?;
        Ok((n, hex::encode(hasher.finalize().as_slice())))
    }

    /// Bring `key` up to date with `src`. `known` is the vault size and SHA-256 recorded at the
    /// last sync; when absent it is measured from the vault itself.
    pub fn mirror(
        &self,
        src: &Path,
        src_compressed: bool,
        key: &str,
        known: Option<(u64, &str)>,
    ) -> Result<MirrorResult> {
        if self.locate(key).is_none() {
            let (size, sha256) = self.write_fresh(src, src_compressed, key)?;
            return Ok(MirrorResult {
                outcome: MirrorOutcome::New,
                size,
                sha256,
            });
        }
        let measured;
        let (prev_size, prev_sha) = match known {
            Some((size, sha)) => (size, sha),
            None => {
                measured = self.measure(key)?;
                (measured.0, measured.1.as_str())
            }
        };

        let mut source = open_source(src, src_compressed)?;
        let mut hasher = Sha256::new();
        let prefix = io::copy(
            &mut (&mut source).take(prev_size),
            &mut HashWriter(&mut hasher),
        )?;
        let prefix_matches =
            prefix == prev_size && hex::encode(hasher.clone().finalize().as_slice()) == prev_sha;

        if !prefix_matches {
            drop(source);
            self.rotate(key)?;
            let (size, sha256) = self.write_fresh(src, src_compressed, key)?;
            return Ok(MirrorResult {
                outcome: MirrorOutcome::Rotated,
                size,
                sha256,
            });
        }

        // Peek before touching the vault, so an unchanged source never decompresses or opens it.
        let mut buf = vec![0u8; BUF];
        let first = read_full(&mut source, &mut buf)?;
        if first == 0 {
            return Ok(MirrorResult {
                outcome: MirrorOutcome::Unchanged,
                size: prev_size,
                sha256: prev_sha.to_string(),
            });
        }
        let plain = self.ensure_plain(key)?;
        let mut file = OpenOptions::new().append(true).open(&plain)?;
        let mut total = prev_size;
        let mut n = first;
        while n > 0 {
            file.write_all(&buf[..n])?;
            hasher.update(&buf[..n]);
            total += n as u64;
            n = read_full(&mut source, &mut buf)?;
        }
        fsync(&file)?;
        Ok(MirrorResult {
            outcome: MirrorOutcome::Appended,
            size: total,
            sha256: hex::encode(hasher.finalize().as_slice()),
        })
    }

    fn write_fresh(&self, src: &Path, src_compressed: bool, key: &str) -> Result<(u64, String)> {
        let dst = self.plain(key);
        if let Some(parent) = dst.parent() {
            fs::create_dir_all(parent)?;
        }
        let tmp = tmp_path(&dst);
        let mut hasher = Sha256::new();
        let size = {
            let mut out = File::create(&tmp)?;
            let mut source = open_source(src, src_compressed)?;
            let mut buf = vec![0u8; BUF];
            let mut size = 0u64;
            loop {
                let n = read_full(&mut source, &mut buf)?;
                if n == 0 {
                    break;
                }
                out.write_all(&buf[..n])?;
                hasher.update(&buf[..n]);
                size += n as u64;
            }
            fsync(&out)?;
            size
        };
        fs::rename(&tmp, &dst)?;
        let _ = fs::remove_file(self.zst(key));
        Ok((size, hex::encode(hasher.finalize().as_slice())))
    }

    /// Move the current copy aside as the next numbered version.
    fn rotate(&self, key: &str) -> Result<()> {
        let n = (1..)
            .find(|n| {
                !self.root.join(format!("{key}.v{n}")).exists()
                    && !self.root.join(format!("{key}.v{n}.zst")).exists()
            })
            .expect("an unused version number exists");
        if let Some((path, compressed)) = self.locate(key) {
            let suffix = if compressed { ".zst" } else { "" };
            fs::rename(&path, self.root.join(format!("{key}.v{n}{suffix}")))?;
        }
        // A stale compressed copy next to a plain one is superseded.
        let _ = fs::remove_file(self.zst(key));
        Ok(())
    }

    /// Make sure `key` is stored uncompressed (needed before appending).
    fn ensure_plain(&self, key: &str) -> Result<PathBuf> {
        let plain = self.plain(key);
        if plain.is_file() {
            return Ok(plain);
        }
        let zst = self.zst(key);
        let tmp = tmp_path(&plain);
        {
            let mut out = File::create(&tmp)?;
            io::copy(&mut zstd::Decoder::new(File::open(&zst)?)?, &mut out)?;
            fsync(&out)?;
        }
        fs::rename(&tmp, &plain)?;
        fs::remove_file(&zst)?;
        Ok(plain)
    }

    /// Compress every plain file not modified for `older_than`. Returns (files, bytes saved).
    pub fn compress_cold(&self, older_than: Duration) -> Result<(usize, u64)> {
        use rayon::prelude::*;
        let now = SystemTime::now();
        let mut candidates = Vec::new();
        for entry in walkdir::WalkDir::new(&self.root)
            .into_iter()
            .filter_map(Result::ok)
        {
            if !entry.file_type().is_file() {
                continue;
            }
            let name = entry.file_name().to_string_lossy();
            if name.ends_with(".tmp") {
                // Callers hold the sync lock, so any temp file is debris from a crashed run.
                let _ = fs::remove_file(entry.path());
                continue;
            }
            if name.ends_with(".zst") {
                continue;
            }
            let meta = entry.metadata()?;
            let idle = meta
                .modified()
                .ok()
                .and_then(|m| now.duration_since(m).ok())
                .unwrap_or_default();
            if idle >= older_than {
                candidates.push((entry.into_path(), meta.len()));
            }
        }
        let saved: Vec<u64> = candidates
            .par_iter()
            .map(|(path, len)| compress_file(path).map(|c| len.saturating_sub(c)))
            .collect::<Result<_>>()?;
        Ok((saved.len(), saved.iter().sum()))
    }

    /// Bytes on disk and number of kept old versions.
    pub fn disk_usage(&self) -> (u64, usize) {
        let mut bytes = 0;
        let mut versions = 0;
        for entry in walkdir::WalkDir::new(&self.root)
            .into_iter()
            .filter_map(Result::ok)
        {
            if entry.file_type().is_file() {
                bytes += entry.metadata().map(|m| m.len()).unwrap_or(0);
                let name = entry.file_name().to_string_lossy();
                let base = name.trim_end_matches(".zst");
                if base
                    .rsplit_once(".v")
                    .is_some_and(|(_, n)| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
                {
                    versions += 1;
                }
            }
        }
        (bytes, versions)
    }
}

/// Replace `path` with `path.zst`; returns the compressed size.
fn compress_file(path: &Path) -> Result<u64> {
    let zst = PathBuf::from(format!("{}.zst", path.display()));
    let tmp = tmp_path(&zst);
    {
        let mut out = File::create(&tmp)?;
        let mut enc = zstd::Encoder::new(&mut out, 9)?;
        io::copy(&mut File::open(path)?, &mut enc)?;
        enc.finish()?;
        fsync(&out)?;
    }
    let compressed = fs::metadata(&tmp)?.len();
    fs::rename(&tmp, &zst)?;
    fs::remove_file(path)?;
    Ok(compressed)
}

fn open_source(src: &Path, compressed: bool) -> Result<Box<dyn Read>> {
    let file = File::open(src).with_context(|| format!("opening {}", src.display()))?;
    Ok(if compressed {
        Box::new(zstd::Decoder::new(file)?)
    } else {
        Box::new(BufReader::with_capacity(BUF, file))
    })
}

/// Fill `buf` as far as possible; returns 0 only at end of input.
fn read_full(r: &mut impl Read, buf: &mut [u8]) -> io::Result<usize> {
    let mut filled = 0;
    while filled < buf.len() {
        match r.read(&mut buf[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(filled)
}

fn tmp_path(p: &Path) -> PathBuf {
    PathBuf::from(format!("{}.{}.tmp", p.display(), std::process::id()))
}

struct HashWriter<'a>(&'a mut Sha256);

impl Write for HashWriter<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.update(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub fn sha256_hex(data: &[u8]) -> String {
    hex::encode(Sha256::digest(data).as_slice())
}

/// Durable write. On macOS, Rust's `sync_all` issues F_FULLFSYNC (a full drive-cache flush that
/// costs tens of milliseconds); plain fsync matches SQLite's default durability and is far cheaper.
fn fsync(file: &File) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::fd::AsRawFd;
        if unsafe { libc::fsync(file.as_raw_fd()) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
    #[cfg(not(unix))]
    {
        file.sync_data()
    }
}

#[cfg(unix)]
fn restrict_permissions(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    // Transcripts can contain secrets; keep the vault private to this user.
    let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o700));
}

#[cfg(not(unix))]
fn restrict_permissions(_path: &Path) {}
