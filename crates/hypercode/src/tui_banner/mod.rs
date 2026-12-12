//! Animated startup banner for HyperCode.
//!
//! Renders a pixel-art jellyfish sprite alongside the HyperCode wordmark,
//! with a 10-frame startup animation that scales the dome, reveals the
//! wordmark progressively, and adds a subtle sway motion.

use std::io::{self, Write};
use std::time::Duration;

use crossterm::event::{poll, read, Event};

use crate::tui::{RawModeGuard, TerminalSize};

mod sprites;

#[cfg(test)]
mod tests;

pub const STARTUP_ANIMATION_FRAMES: usize = 36;
pub const FINAL_BANNER_FRAME: usize = STARTUP_ANIMATION_FRAMES - 1;

pub const BANNER_FRAME_DURATION: Duration = Duration::from_millis(55);

/// Determine the banner height based on terminal size.
///
/// - Hero (8 rows): cols >= 68 and rows >= 16
/// - Medium (5 rows): cols >= 44
/// - Compact (3 rows): everything else
pub fn banner_height(size: TerminalSize) -> usize {
    if size.cols >= 68 && size.rows >= 16 {
        8
    } else if size.cols >= 44 {
        5
    } else {
        3
    }
}

/// Strip ANSI escape sequences from a string.
fn strip_ansi(s: &str) -> String {
    let mut result = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\x1b' && chars.peek() == Some(&'[') {
            // Skip the entire escape sequence up to and including the final letter
            while let Some(&next) = chars.peek() {
                chars.next();
                if next.is_ascii_alphabetic() {
                    break;
                }
            }
        } else {
            result.push(ch);
        }
    }
    result
}

/// Calculate the visible width of a string (ignoring ANSI escapes).
/// Uses `.chars().count()` to handle Unicode box/block characters correctly.
fn visible_width(s: &str) -> usize {
    strip_ansi(s).chars().count()
}

/// Truncate a plain string to a maximum visible width, adding an ellipsis.
fn truncate_plain(s: &str, max: usize) -> String {
    let len = s.chars().count();
    if len <= max {
        return s.to_string();
    }
    if max == 0 {
        return String::new();
    }
    if max == 1 {
        return "…".to_string();
    }
    let truncated: String = s.chars().take(max - 1).collect();
    format!("{}…", truncated)
}

/// Wrap content in a framed row with purple borders.
fn frame_row(content: &str, total_width: usize) -> String {
    let inner_w = total_width - 2;
    let pad = inner_w.saturating_sub(visible_width(content));
    format!(
        "\x1b[38;2;{};{};{}m│\x1b[0m{}{}\x1b[38;2;{};{};{}m│\x1b[0m",
        sprites::BRAND.0,
        sprites::BRAND.1,
        sprites::BRAND.2,
        content,
        " ".repeat(pad),
        sprites::BRAND.0,
        sprites::BRAND.1,
        sprites::BRAND.2
    )
}

/// Render a horizontal border line with purple corners.
fn border_line(left: char, right: char, total_width: usize) -> String {
    format!(
        "\x1b[38;2;{};{};{}m{}{}{}\x1b[0m",
        sprites::BRAND.0,
        sprites::BRAND.1,
        sprites::BRAND.2,
        left,
        "─".repeat(total_width - 2),
        right
    )
}

/// Render a single frame of the banner animation.
pub fn render_banner_frame(title: &str, size: TerminalSize, frame: usize) -> String {
    let w = size.cols.clamp(24, 120) as usize;
    let inner_w = w - 2;
    let f = frame.min(FINAL_BANNER_FRAME);

    // Animation parameters
    let dome_scale = match f {
        0 => 0.30,
        1 => 0.55,
        2 => 0.80,
        _ => 1.0,
    };

    // Smooth continuous swimming phase and amplitude
    let (swim_phase, swim_amp) = if !(8..FINAL_BANNER_FRAME).contains(&f) {
        (0.0, 0.0)
    } else {
        let t = (f - 8) as f32;
        let phase = t * (std::f32::consts::TAU / 13.0);
        let ramp_in = ((f - 8) as f32 / 3.0).min(1.0);
        let ramp_out = ((FINAL_BANNER_FRAME - f) as f32 / 4.0).min(1.0);
        (phase, ramp_in.min(ramp_out))
    };

    let height = banner_height(size);

    match height {
        8 => render_hero_swimming(title, w, inner_w, f, dome_scale, swim_phase, swim_amp),
        5 => render_medium_swimming(title, w, inner_w, f, dome_scale, swim_phase, swim_amp),
        _ => render_compact(title, w, inner_w),
    }
}

fn render_hero_swimming(
    title: &str,
    w: usize,
    inner_w: usize,
    f: usize,
    dome_scale: f32,
    swim_phase: f32,
    swim_amp: f32,
) -> String {
    let max_tentacle_row = match f {
        0..=3 => 4,
        4 => 6,
        5 => 8,
        6 => 10,
        _ => 11,
    };
    let spark_row = if (4..=6).contains(&f) {
        Some(5 + (f - 4) * 2)
    } else if (8..=34).contains(&f) {
        match (f - 8) % 9 {
            0 => Some(5),
            1 => Some(6),
            2 => Some(7),
            3 => Some(8),
            4 => Some(9),
            5 => Some(10),
            _ => None,
        }
    } else {
        None
    };

    let sprite_rows = sprites::render_swimming_halfblock_rows(
        &sprites::HERO_REST,
        5,
        dome_scale,
        max_tentacle_row,
        spark_row,
        swim_phase,
        swim_amp,
    );

    let mut lines = vec![border_line('╭', '╮', w)];

    // 6 inner rows
    for (row, sprite_row) in sprite_rows.iter().enumerate().take(6) {
        // Right side starts after " " + sprite_row + "  " (19 visible cols)
        let right_w = inner_w.saturating_sub(19);

        let right_content = if row < 4 {
            // Wordmark rows
            let wordmark = format!(
                "\x1b[38;2;248;208;44m{}\x1b[0m \x1b[38;2;167;139;250m{}\x1b[0m",
                sprites::WORDMARK_HYPER[row],
                sprites::WORDMARK_CODE[row]
            );

            // Version on row 3
            let version_part = if row == 3 {
                format!(
                    " \x1b[38;2;{};{};{}mv{}\x1b[0m",
                    sprites::SLATE.0,
                    sprites::SLATE.1,
                    sprites::SLATE.2,
                    env!("CARGO_PKG_VERSION")
                )
            } else {
                String::new()
            };

            let full = wordmark + &version_part;

            // Progressive reveal
            let reveal = if f < 4 {
                0
            } else if f == 4 {
                14
            } else if f == 5 {
                28
            } else if f == 6 {
                40
            } else {
                usize::MAX
            };
            if reveal == 0 {
                String::new()
            } else {
                truncate_plain(&strip_ansi(&full), reveal.min(right_w))
            }
        } else if row == 4 {
            // Accent bar
            if f < 3 {
                String::new()
            } else if f == 3 {
                "\x1b[38;2;107;54;176m━\x1b[0m".repeat(10)
            } else if f == 4 {
                "\x1b[38;2;107;54;176m━\x1b[0m".repeat(20)
            } else {
                "\x1b[38;2;107;54;176m━\x1b[0m".repeat(right_w.min(42))
            }
        } else {
            // Row 5: title
            if f >= 5 {
                format!(
                    "\x1b[38;2;{};{};{}m{}\x1b[0m",
                    sprites::SLATE.0,
                    sprites::SLATE.1,
                    sprites::SLATE.2,
                    truncate_plain(title, right_w)
                )
            } else {
                String::new()
            }
        };

        let content = format!(" {}  {}", sprite_row, right_content);
        lines.push(frame_row(&content, w));
    }

    lines.push(border_line('╰', '╯', w));
    lines.join("\n")
}

fn render_medium_swimming(
    title: &str,
    w: usize,
    inner_w: usize,
    f: usize,
    dome_scale: f32,
    swim_phase: f32,
    swim_amp: f32,
) -> String {
    let max_tentacle_row = match f {
        0..=3 => 2,
        4 => 4,
        _ => 5,
    };
    let spark_row = if (4..=5).contains(&f) {
        Some(3 + (f - 4))
    } else if (8..=34).contains(&f) {
        match (f - 8) % 6 {
            0 => Some(3),
            1 => Some(4),
            2 => Some(5),
            _ => None,
        }
    } else {
        None
    };

    let sprite_rows = sprites::render_swimming_halfblock_rows(
        &sprites::MED_REST,
        3,
        dome_scale,
        max_tentacle_row,
        spark_row,
        swim_phase,
        swim_amp,
    );

    let mut lines = vec![border_line('╭', '╮', w)];

    // 3 inner rows
    for (row, sprite_row) in sprite_rows.iter().enumerate().take(3) {
        // Right side starts after " " + sprite_row + "  " (13 visible cols)
        let right_w = inner_w.saturating_sub(13);

        let right_content = match row {
            0 => {
                // Wordmark: bold GOLD "Hyper" + bold SPECULAR "Code" + muted version
                let wordmark =
                    "\x1b[1;38;2;248;208;44mHyper\x1b[0m\x1b[1;38;2;167;139;250mCode\x1b[0m"
                        .to_string();
                let version = format!(
                    " \x1b[38;2;{};{};{}mv{}\x1b[0m",
                    sprites::SLATE.0,
                    sprites::SLATE.1,
                    sprites::SLATE.2,
                    env!("CARGO_PKG_VERSION")
                );
                let full = wordmark + &version;
                if f < 3 {
                    String::new()
                } else {
                    truncate_plain(&strip_ansi(&full), right_w)
                }
            }
            1 => {
                // Title
                if f >= 5 {
                    format!(
                        "\x1b[38;2;{};{};{}m{}\x1b[0m",
                        sprites::SLATE.0,
                        sprites::SLATE.1,
                        sprites::SLATE.2,
                        truncate_plain(title, right_w)
                    )
                } else {
                    String::new()
                }
            }
            _ => {
                // Accent bar
                if f < 3 {
                    String::new()
                } else {
                    "\x1b[38;2;107;54;176m─\x1b[0m".repeat(right_w.min(28))
                }
            }
        };

        let content = format!(" {}  {}", sprite_row, right_content);
        lines.push(frame_row(&content, w));
    }

    lines.push(border_line('╰', '╯', w));
    lines.join("\n")
}

fn render_compact(title: &str, w: usize, inner_w: usize) -> String {
    let mut lines = vec![border_line('╭', '╮', w)];

    // 1 inner row
    let mut content = format!(
        " \x1b[38;2;{};{};{}m◈ \x1b[0m\x1b[1mHyper\x1b[38;2;{};{};{}mCode\x1b[0m",
        sprites::GOLD.0,
        sprites::GOLD.1,
        sprites::GOLD.2,
        sprites::SPECULAR.0,
        sprites::SPECULAR.1,
        sprites::SPECULAR.2
    );
    if inner_w > 15 {
        content.push_str(&format!(
            " \x1b[38;2;{};{};{}m· {}\x1b[0m",
            sprites::SLATE.0,
            sprites::SLATE.1,
            sprites::SLATE.2,
            truncate_plain(title, inner_w - 15)
        ));
    }
    lines.push(frame_row(&content, w));

    lines.push(border_line('╰', '╯', w));
    lines.join("\n")
}

/// Render the final (settled) banner for a given terminal size.
pub fn render_banner_for_size(title: &str, size: TerminalSize) -> String {
    render_banner_frame(title, size, FINAL_BANNER_FRAME)
}

/// Check if the startup animation should be enabled based on environment.
pub fn animation_enabled(env_lookup: &dyn Fn(&str) -> Option<String>, is_tty: bool) -> bool {
    if !is_tty {
        return false;
    }

    if let Some(v) = env_lookup("HYPERCODE_NO_ANIMATION") {
        if v == "1" || v.eq_ignore_ascii_case("true") {
            return false;
        }
    }

    if let Some(v) = env_lookup("NO_COLOR") {
        if !v.trim().is_empty() {
            return false;
        }
    }

    if let Some(v) = env_lookup("CI") {
        if v == "1" || v.eq_ignore_ascii_case("true") {
            return false;
        }
    }

    if let Some(v) = env_lookup("TERM") {
        if v.eq_ignore_ascii_case("dumb") {
            return false;
        }
    }

    true
}

/// Play the startup animation, advancing through all frames.
///
/// Pressing any key during the animation skips to the final frame.
pub fn play_startup_animation(title: &str, size: TerminalSize) -> io::Result<()> {
    struct CursorHideGuard;
    impl CursorHideGuard {
        fn enter() -> io::Result<Self> {
            let mut stdout = io::stdout();
            stdout.write_all(b"\x1b[?25l")?;
            stdout.flush()?;
            Ok(Self)
        }
    }
    impl Drop for CursorHideGuard {
        fn drop(&mut self) {
            let mut stdout = io::stdout();
            let _ = stdout.write_all(b"\x1b[?25h");
            let _ = stdout.flush();
        }
    }

    let _raw = RawModeGuard::enter()?;
    let _cursor = CursorHideGuard::enter()?;

    for frame in 0..=FINAL_BANNER_FRAME {
        let banner = render_banner_frame(title, size, frame);
        let mut stdout = io::stdout();
        stdout.write_all(b"\x1b[2J\x1b[H")?;
        stdout.write_all(banner.replace('\n', "\r\n").as_bytes())?;
        stdout.flush()?;

        if frame < FINAL_BANNER_FRAME && poll(BANNER_FRAME_DURATION)? {
            if let Ok(Event::Key(_)) = read() {
                // Skip to final frame
                let final_banner = render_banner_frame(title, size, FINAL_BANNER_FRAME);
                stdout.write_all(b"\x1b[2J\x1b[H")?;
                stdout.write_all(final_banner.replace('\n', "\r\n").as_bytes())?;
                stdout.flush()?;
                break;
            }
        }
    }

    Ok(())
}
