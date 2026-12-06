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

/// The LunaPrompts "LP" monogram in braille, drawn from the logo (see `scripts/` history).
const LOGO: [&str; 7] = [
    "⢤⣤⢠⣤⠄   ⢤⣤⣤⣤⣤⣤⣤⣤⡀",
    "⢸⣿⠸⡃    ⢸⣿⢰⡶⠶⠶⠶⣮⡻⣧",
    "⠘⣫⡾⠇    ⢸⣿⢸⡇   ⣸⡇⣿⠇",
    "⠸⢟⣴⠇    ⢸⣿⢸⡇⠶⠶⠾⣛⣴⠟",
    "⢰⠟⢡⡆    ⠸⠟⢸⡇⠛⠛⠛⠉⠁",
    "⢠⣿⠸⠷⠶⠶⠶⠶⢶⣿⢸⡇",
    "⠚⠛⠛⠛⠛⠛⠛⠛⠛⠛⠘⠓⠂",
];

/// Columns of the terminal stderr is on (80 when unknown).
pub fn term_width() -> usize {
    // SAFETY: TIOCGWINSZ fills a winsize struct for a terminal fd; failure leaves zeros.
    let mut ws: libc::winsize = unsafe { std::mem::zeroed() };
    let ok = unsafe { libc::ioctl(2, libc::TIOCGWINSZ, &mut ws) } == 0;
    if ok && ws.ws_col > 0 {
        ws.ws_col as usize
    } else {
        80
    }
}

/// Display width of text, ignoring color codes.
pub fn width(s: &str) -> usize {
    use unicode_width::UnicodeWidthStr;
    let mut plain = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            for c in chars.by_ref() {
                if c.is_ascii_alphabetic() {
                    break;
                }
            }
        } else {
            plain.push(c);
        }
    }
    plain.width()
}

/// Cut plain text to `max` columns, ending in "…" when cut.
pub fn fit(s: &str, max: usize) -> String {
    use unicode_width::UnicodeWidthChar;
    if width(s) <= max {
        return s.to_string();
    }
    let mut out = String::new();
    let mut w = 0;
    for c in s.chars() {
        let cw = c.width().unwrap_or(0);
        if w + cw + 1 > max {
            break;
        }
        out.push(c);
        w += cw;
    }
    out.push('…');
    out
}

/// The opening screen: the LunaPrompts monogram with the product name beside it, in the
/// terminal's own text color (it works on dark and light themes). Narrow terminals and plain
/// output get one line instead.
pub fn brand(subtitle: &str) {
    eprintln!();
    if !color_on() || term_width() < 64 {
        eprintln!(
            "  {} {} {}  {}",
            accent("◆"),
            bold("akashic"),
            dim("by LunaPrompts"),
            dim(subtitle)
        );
        eprintln!();
        return;
    }
    let side = [
        String::new(),
        bold("akashic"),
        dim("by LunaPrompts"),
        String::new(),
        subtitle.to_string(),
        String::new(),
        String::new(),
    ];
    let logo_w = LOGO.iter().map(|l| width(l)).max().unwrap_or(0);
    for (logo, text) in LOGO.iter().zip(side.iter()) {
        let pad = logo_w - width(logo);
        let line = format!("  {logo}{}    {text}", " ".repeat(pad));
        eprintln!("{}", line.trim_end());
    }
    eprintln!();
}

/// A rounded panel, like Codex's session header. `rows` are already styled; each is cut to fit.
pub fn panel(rows: &[String]) {
    let inner = term_width().saturating_sub(8).clamp(36, 74);
    let edge = |l: &str, r: &str| format!("  {}", dim(&format!("{l}{}{r}", "─".repeat(inner + 2))));
    eprintln!("{}", edge("╭", "╮"));
    for row in rows {
        let shown = if width(row) > inner {
            // Styled text can't be cut safely; fall back to the plain characters.
            fit(&strip(row), inner)
        } else {
            row.clone()
        };
        let pad = inner.saturating_sub(width(&shown));
        eprintln!("  {} {shown}{} {}", dim("│"), " ".repeat(pad), dim("│"));
    }
    eprintln!("{}", edge("╰", "╯"));
}

/// Text without color codes.
pub fn strip(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            for c in chars.by_ref() {
                if c.is_ascii_alphabetic() {
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out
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

/// One row of a [`select`] menu.
pub struct Choice {
    pub label: String,
    pub detail: String,
}

impl Choice {
    pub fn new(label: impl Into<String>, detail: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            detail: detail.into(),
        }
    }
}

/// A question with a menu, in the style of Codex's sign-in screen:
///
/// ```text
///   Where do you want to continue?
///
///   › 1. Claude Code
///        Native · picks up exactly where it left off
///
///     2. Codex
///        Converted from Claude Code
///
///   Press enter to continue · ↑/↓ to choose · esc to cancel
/// ```
///
/// Arrow keys (or j/k) move, Enter confirms, a number picks that row, Esc / q / Ctrl-C cancel
/// (`None`). Once answered, the menu folds into one line (`✓ question  answer`). Without a
/// capable terminal it falls back to typing the number.
pub fn select(
    question: &str,
    choices: &[Choice],
    default: usize,
    action: &str,
) -> std::io::Result<Option<usize>> {
    use std::io::Write;
    let two_line = choices.iter().any(|c| !c.detail.is_empty());
    let render = |sel: usize| -> Vec<String> {
        let mut lines = vec![format!("  {}", bold(question)), String::new()];
        for (i, c) in choices.iter().enumerate() {
            let on = i == sel;
            let number = format!("{}.", i + 1);
            lines.push(if on {
                format!(
                    "  {} {} {}",
                    accent("›"),
                    accent(&number),
                    bold(&accent(&c.label))
                )
            } else {
                format!("    {} {}", dim(&number), c.label)
            });
            if two_line {
                if !c.detail.is_empty() {
                    let detail = format!("       {}", c.detail);
                    lines.push(if on { accent(&detail) } else { dim(&detail) });
                }
                if i + 1 < choices.len() {
                    lines.push(String::new());
                }
            }
        }
        lines.push(String::new());
        lines.push(format!(
            "  {}{}{}{}{}{}{}",
            dim("Press "),
            "enter",
            dim(&format!(" to {action} · ")),
            "↑/↓",
            dim(" to choose · "),
            "esc",
            dim(" to cancel")
        ));
        lines
    };
    let answered = |sel: Option<usize>| -> String {
        match sel {
            Some(i) => format!("  {} {}  {}", green("✓"), question, bold(&choices[i].label)),
            None => format!("  {} {}  {}", dim("✗"), question, dim("cancelled")),
        }
    };

    let Some(_raw) = RawMode::enable() else {
        // Plain fallback: numbered rows, type a number.
        for line in render(default) {
            eprintln!("{line}");
        }
        loop {
            eprint!("  {} ", accent("›"));
            std::io::stderr().flush()?;
            let mut line = String::new();
            if std::io::stdin().read_line(&mut line)? == 0 {
                return Ok(None);
            }
            match line.trim() {
                "" => return Ok(Some(default)),
                "q" | "esc" => return Ok(None),
                n => match n.parse::<usize>() {
                    Ok(n) if (1..=choices.len()).contains(&n) => return Ok(Some(n - 1)),
                    _ => eprintln!("    {}", dim(&format!("type 1 to {}", choices.len()))),
                },
            }
        }
    };

    let mut err = std::io::stderr();
    let mut sel = default.min(choices.len().saturating_sub(1));
    let mut drawn = 0usize;
    let mut draw = |lines: &[String], err: &mut std::io::Stderr| -> std::io::Result<()> {
        if drawn > 0 {
            write!(err, "\x1b[{drawn}A\r\x1b[J")?;
        }
        for line in lines {
            write!(err, "{line}\r\n")?;
        }
        drawn = lines.len();
        err.flush()
    };
    write!(err, "\x1b[?25l")?; // hide the cursor while choosing
    draw(&render(sel), &mut err)?;
    let result = loop {
        match read_key() {
            Key::Up => sel = sel.checked_sub(1).unwrap_or(choices.len() - 1),
            Key::Down => sel = (sel + 1) % choices.len(),
            Key::Enter => break Some(sel),
            Key::Digit(d) if (1..=choices.len()).contains(&d) => break Some(d - 1),
            Key::Cancel => break None,
            Key::Digit(_) | Key::Other => continue,
        }
        draw(&render(sel), &mut err)?;
    };
    draw(&[answered(result)], &mut err)?;
    write!(err, "\x1b[?25h")?;
    err.flush()?;
    Ok(result)
}

enum Key {
    Up,
    Down,
    Enter,
    Digit(usize),
    Cancel,
    Other,
}

fn read_byte(timeout_ms: i32) -> Option<u8> {
    let mut pfd = libc::pollfd {
        fd: 0,
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: poll/read on stdin with a valid one-element buffer.
    unsafe {
        if timeout_ms >= 0 && libc::poll(&mut pfd, 1, timeout_ms) <= 0 {
            return None;
        }
        let mut b = 0u8;
        (libc::read(0, (&mut b as *mut u8).cast(), 1) == 1).then_some(b)
    }
}

fn read_key() -> Key {
    match read_byte(-1) {
        None | Some(3) | Some(4) | Some(b'q') => Key::Cancel, // EOF, Ctrl-C, Ctrl-D, q
        Some(b'\r') | Some(b'\n') => Key::Enter,
        Some(b'k') => Key::Up,
        Some(b'j') => Key::Down,
        Some(d @ b'1'..=b'9') => Key::Digit((d - b'0') as usize),
        Some(0x1b) => match read_byte(40) {
            None => Key::Cancel, // a lone Esc
            Some(b'[') | Some(b'O') => match read_byte(40) {
                Some(b'A') => Key::Up,
                Some(b'B') => Key::Down,
                _ => Key::Other,
            },
            Some(_) => Key::Other,
        },
        Some(_) => Key::Other,
    }
}

/// Raw keyboard input on stdin until dropped (also on panic). `None` when stdin is not a
/// terminal, the terminal is "dumb", or it can't be switched.
struct RawMode(libc::termios);

impl RawMode {
    fn enable() -> Option<Self> {
        use std::io::IsTerminal;
        if !std::io::stdin().is_terminal()
            || !std::io::stderr().is_terminal()
            || std::env::var("TERM").is_ok_and(|t| t == "dumb")
        {
            return None;
        }
        // SAFETY: termios calls on fd 0 with a zero-initialized struct filled by tcgetattr.
        unsafe {
            let mut original: libc::termios = std::mem::zeroed();
            if libc::tcgetattr(0, &mut original) != 0 {
                return None;
            }
            let mut raw = original;
            raw.c_lflag &= !(libc::ICANON | libc::ECHO | libc::ISIG);
            raw.c_cc[libc::VMIN] = 1;
            raw.c_cc[libc::VTIME] = 0;
            (libc::tcsetattr(0, libc::TCSANOW, &raw) == 0).then_some(Self(original))
        }
    }
}

impl Drop for RawMode {
    fn drop(&mut self) {
        // SAFETY: restores the attributes saved in `enable`.
        unsafe {
            libc::tcsetattr(0, libc::TCSANOW, &self.0);
        }
    }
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
