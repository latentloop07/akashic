//! Terminal presentation: color only on a real terminal (and never with NO_COLOR), relative
//! times, `~` paths, aligned rows.

use std::io::IsTerminal;
use std::sync::OnceLock;

fn color_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        std::io::stderr().is_terminal()
            && std::env::var_os("NO_COLOR").is_none()
            && std::env::var("TERM").map(|t| t != "dumb").unwrap_or(true)
    })
}

fn paint(code: &str, s: &str) -> String {
    if color_on() {
        format!("\x1b[{code}m{s}\x1b[0m")
    } else {
        s.to_string()
    }
}

pub fn bold(s: &str) -> String {
    paint("1", s)
}
pub fn dim(s: &str) -> String {
    paint("2", s)
}
pub fn green(s: &str) -> String {
    paint("32", s)
}
pub fn yellow(s: &str) -> String {
    paint("33", s)
}
pub fn red(s: &str) -> String {
    paint("31", s)
}
pub fn accent(s: &str) -> String {
    paint("38;5;141", s)
}
pub fn link(s: &str) -> String {
    paint("4;38;5;117", s)
}

/// One line of untrusted text with control characters (terminal escapes included) removed.
pub fn plain(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

/// Untrusted multi-line text: keeps newlines and tabs, drops other control characters.
pub fn plain_keep_lines(s: &str) -> String {
    s.chars()
        .filter(|c| !c.is_control() || *c == '\n' || *c == '\t')
        .collect()
}

/// The brand line that opens every screen.
pub fn header(what: &str) {
    eprintln!();
    eprintln!("  {} {}  {}", accent("◆"), bold("akashic"), dim(what));
    eprintln!();
}

pub fn ok(msg: &str) {
    eprintln!("  {} {msg}", green("✓"));
}
pub fn warn(msg: &str) {
    eprintln!("  {} {msg}", yellow("!"));
}
pub fn note(msg: &str) {
    eprintln!("    {}", dim(msg));
}
pub fn fail(msg: &str) {
    eprintln!("  {} {msg}", red("✗"));
}

/// `/Users/me/x` -> `~/x`.
pub fn tilde(path: &str) -> String {
    if let Some(home) = dirs::home_dir() {
        let h = home.to_string_lossy();
        if let Some(rest) = path.strip_prefix(h.as_ref())
            && (rest.is_empty() || rest.starts_with('/'))
        {
            return format!("~{rest}");
        }
    }
    path.to_string()
}

/// 7073 -> "7,073".
pub fn num(n: i64) -> String {
    let s = n.abs().to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    if n < 0 { format!("-{out}") } else { out }
}

pub fn bytes(n: usize) -> String {
    match n {
        n if n >= 1 << 20 => format!("{:.1} MB", n as f64 / (1 << 20) as f64),
        n if n >= 1 << 10 => format!("{:.0} KB", n as f64 / 1024.0),
        n => format!("{n} B"),
    }
}

fn epoch_secs(iso: &str) -> Option<i64> {
    let b = iso.as_bytes();
    if b.len() < 19 {
        return None;
    }
    let p = |r: std::ops::Range<usize>| iso.get(r)?.parse::<i64>().ok();
    let (y, mo, d) = (p(0..4)?, p(5..7)?, p(8..10)?);
    let (h, mi, s) = (p(11..13)?, p(14..16)?, p(17..19)?);
    // Days from civil (Howard Hinnant).
    let y2 = if mo <= 2 { y - 1 } else { y };
    let era = y2.div_euclid(400);
    let yoe = y2 - era * 400;
    let mp = (mo + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(days * 86_400 + h * 3600 + mi * 60 + s)
}

/// "just now", "12 min ago", "3 hours ago", "yesterday", "5 days ago", or the date.
pub fn ago(iso: &str) -> String {
    let Some(t) = epoch_secs(iso) else {
        return iso.to_string();
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(t);
    let d = (now - t).max(0);
    match d {
        0..60 => "just now".into(),
        60..3600 => format!("{} min ago", d / 60),
        3600..7200 => "an hour ago".into(),
        7200..86_400 => format!("{} hours ago", d / 3600),
        86_400..172_800 => "yesterday".into(),
        172_800..2_592_000 => format!("{} days ago", d / 86_400),
        _ => iso.get(..10).unwrap_or(iso).to_string(),
    }
}

pub fn short_sha(sha: &str) -> &str {
    &sha[..7.min(sha.len())]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formatting() {
        assert_eq!(num(7073), "7,073");
        assert_eq!(num(1_234_567), "1,234,567");
        assert_eq!(num(12), "12");
        assert_eq!(bytes(2765), "3 KB");
        assert_eq!(epoch_secs("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(epoch_secs("2026-01-02T03:04:05.123Z"), Some(1_767_323_045));
        assert_eq!(ago("1999-03-04T00:00:00Z"), "1999-03-04");
        assert_eq!(plain("a\x1b]52;c;ZXZpbA==\x07b"), "a ]52;c;ZXZpbA== b");
        assert_eq!(plain_keep_lines("x\n\x1b[2Jy"), "x\n[2Jy");
    }
}
