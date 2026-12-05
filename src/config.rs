use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, Result};

/// Default idle time before a vault file is zstd-compressed (matches Codex's own 7 days).
pub const DEFAULT_COMPRESS_AFTER_DAYS: u64 = 7;

/// Where agentlog keeps its data and where it looks for each agent's files.
#[derive(Debug, Clone)]
pub struct Config {
    /// agentlog's own directory (vault + index). Default: ~/.agentlog
    pub home: PathBuf,
    /// Claude Code config directory. Default: $CLAUDE_CONFIG_DIR or ~/.claude
    pub claude_home: PathBuf,
    /// Codex home. Default: $CODEX_HOME or ~/.codex
    pub codex_home: PathBuf,
    /// Compress vault files idle for this long; `None` disables compression.
    pub compress_after: Option<Duration>,
}

impl Config {
    pub fn resolve(
        home: Option<PathBuf>,
        claude_home: Option<PathBuf>,
        codex_home: Option<PathBuf>,
        compress_after_days: Option<u64>,
    ) -> Result<Self> {
        let user = dirs::home_dir().context("cannot determine the user's home directory")?;
        let env = |key: &str| std::env::var_os(key).map(PathBuf::from);
        let days = compress_after_days.unwrap_or(DEFAULT_COMPRESS_AFTER_DAYS);
        Ok(Self {
            home: home
                .or_else(|| env("AGENTLOG_HOME"))
                .unwrap_or_else(|| user.join(".agentlog")),
            claude_home: claude_home
                .or_else(|| env("CLAUDE_CONFIG_DIR"))
                .unwrap_or_else(|| user.join(".claude")),
            codex_home: codex_home
                .or_else(|| env("CODEX_HOME"))
                .unwrap_or_else(|| user.join(".codex")),
            compress_after: (days > 0).then(|| Duration::from_secs(days * 86_400)),
        })
    }

    pub fn vault_dir(&self) -> PathBuf {
        self.home.join("vault")
    }

    pub fn db_path(&self) -> PathBuf {
        self.home.join("index.sqlite")
    }
}
