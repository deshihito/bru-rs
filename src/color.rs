//! Terminal coloring mirroring chalk 3 (the original CLI's
//! `chalk@^3.0.0`, bruno-cli/package.json) and its supports-color
//! detection, so colored output matches the original byte for byte on
//! a color-capable terminal and is completely absent otherwise.
//!
//! Detection (supports-color 7.2, as bundled with chalk 3 in
//! @usebruno/cli 1.16.0):
//! - `FORCE_COLOR`: `false` disables, `1`/`true`/empty forces
//!   level 1, `2` level 2, `3` level 3 — even when stdout is not a TTY.
//!   (`NO_COLOR` is not honored by supports-color 7.2.)
//! - `--no-color` / `--color` style flags in argv are honored.
//! - Otherwise color requires stdout to be a TTY and `TERM` != `dumb`.
//! - Level from the terminal: `COLORTERM=truecolor`/`24bit` -> 3,
//!   `TERM` containing `256` -> 2, any other TTY -> 1.
//!
//! When the level is 0 every function returns its input unchanged, so
//! piped output stays byte-identical to the uncolored form.
//!
//! Style codes are chalk's: foreground colors close with 39, bold and
//! dim close with 22. chalk converts hex colors to the nearest form
//! for the level: truecolor at level 3, ANSI 256 at level 2, ANSI 16
//! at level 1.

use std::sync::OnceLock;

fn detect_level() -> u8 {
    let args: Vec<String> = std::env::args().collect();
    let has = |names: &[&str]| args.iter().any(|a| names.contains(&a.as_str()));

    // supports-color 7.2 (chalk 3's, as bundled in @usebruno/cli
    // 1.16.0): FORCE_COLOR wins over everything; `true`/empty -> 1,
    // `false` -> 0, otherwise the parsed integer capped at 3.
    // Note: supports-color does NOT honor the NO_COLOR env var.
    if let Ok(fc) = std::env::var("FORCE_COLOR") {
        return match fc.as_str() {
            "false" => 0,
            "true" | "" => 1,
            _ => fc
                .parse::<i64>()
                .map(|n| n.clamp(0, 3) as u8)
                .unwrap_or(0),
        };
    }
    if has(&[
        "--no-color",
        "--no-colors",
        "--color=false",
        "--colors=false",
        "--color=never",
        "--colors=never",
    ]) {
        return 0;
    }
    if has(&["--color=256", "--colors=256"]) {
        return 2;
    }
    if has(&["--color=16m", "--color=full", "--color=truecolor"]) {
        return 3;
    }
    if has(&["--color", "--colors", "--color=true", "--color=always"]) {
        return 1;
    }
    if std::env::var("TERM").map(|t| t == "dumb").unwrap_or(false) {
        return 0;
    }
    use std::io::IsTerminal;
    if !std::io::stdout().is_terminal() {
        return 0;
    }
    match std::env::var("COLORTERM") {
        Ok(v) if v == "truecolor" || v == "24bit" => return 3,
        _ => {}
    }
    if std::env::var("TERM").map(|t| t.contains("256")).unwrap_or(false) {
        return 2;
    }
    1
}

pub fn level() -> u8 {
    static LEVEL: OnceLock<u8> = OnceLock::new();
    *LEVEL.get_or_init(detect_level)
}

pub fn enabled() -> bool {
    level() > 0
}

fn styled(opens: &[&str], closes: &[&str], s: &str) -> String {
    if !enabled() {
        return s.to_string();
    }
    let open_seq: String = opens.iter().map(|o| format!("\x1b[{o}m")).collect();
    let close_seq: String = closes.iter().map(|c| format!("\x1b[{c}m")).collect();
    // chalk closes and re-opens the style around embedded newlines.
    let body = s.replace('\n', &format!("{close_seq}\n{open_seq}"));
    format!("{open_seq}{body}{close_seq}")
}

fn wrap(open: &str, close: &str, s: &str) -> String {
    styled(&[open], &[close], s)
}

pub fn bold(s: &str) -> String {
    wrap("1", "22", s)
}
pub fn dim(s: &str) -> String {
    wrap("2", "22", s)
}
pub fn green(s: &str) -> String {
    wrap("32", "39", s)
}
pub fn red(s: &str) -> String {
    wrap("31", "39", s)
}
pub fn yellow(s: &str) -> String {
    wrap("33", "39", s)
}
pub fn magenta(s: &str) -> String {
    wrap("35", "39", s)
}
pub fn grey(s: &str) -> String {
    wrap("90", "39", s)
}

/// chalk.green.bold / chalk.red.bold: bold opens first, then the
/// color; closes run in reverse (color close, then bold close) —
/// chalk nests the styles in call order.
pub fn green_bold(s: &str) -> String {
    styled(&["32", "1"], &["22", "39"], s)
}
pub fn red_bold(s: &str) -> String {
    styled(&["31", "1"], &["22", "39"], s)
}

/// chalk.dim(chalk.grey(s)) as used for the trailing run lines.
pub fn dim_grey(s: &str) -> String {
    styled(&["2", "90"], &["39", "22"], s)
}

/// chalk.hex('#FFA500') (constants.COLORS.ORANGE), converted per level.
pub fn orange(s: &str) -> String {
    if !enabled() {
        return s.to_string();
    }
    match level() {
        3 => format!("\x1b[38;2;255;165;0m{s}\x1b[39m"),
        2 => format!("\x1b[38;5;214m{s}\x1b[39m"),
        _ => format!("\x1b[33m{s}\x1b[39m"),
    }
}

/// Visible width of a possibly-colored string (ANSI SGR sequences
/// have zero width), counting Unicode scalar values like the
/// existing table layout does.
pub fn visible_width(s: &str) -> usize {
    let mut width = 0;
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            for c2 in chars.by_ref() {
                if c2 == 'm' {
                    break;
                }
            }
        } else {
            width += 1;
        }
    }
    width
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn visible_width_ignores_sgr() {
        assert_eq!(visible_width("\x1b[32mabc\x1b[39m"), 3);
        assert_eq!(visible_width("plain"), 5);
        assert_eq!(visible_width("\x1b[38;5;214mab\x1b[39m"), 2);
    }
}
