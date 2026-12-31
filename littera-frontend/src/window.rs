//! Live window: winit event loop, wgpu surface, PTY and the blood core.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use winit::application::ApplicationHandler;
use winit::event::{ElementState, KeyEvent, WindowEvent};
use winit::event_loop::{ActiveEventLoop, EventLoop, EventLoopProxy};
use winit::keyboard::{Key, ModifiersState, NamedKey};
use winit::window::{Window, WindowId};

use crate::config::{self, Config};
use crate::gpu::{CursorStyle, GpuRenderer};
use crate::pty::Pty;
use crate::render::Theme;
use crate::{Cell, Runtime, Terminal};

enum UserEvent {
    Output { tab: u64, bytes: Vec<u8> },
}

/// One tab: its Blood terminal, its shell and the title the shell reports.
struct Tab {
    id: u64,
    term: Terminal,
    pty: Pty,
    title: String,
    /// True once the user renamed the tab: OSC titles stop overriding it.
    manual_title: bool,
    /// The shell exited; the tab holds its last screen.
    exited: bool,
    /// Last bell count seen, so new rings are detected.
    bell_seen: u32,
}

/// Tab-level shortcuts, kept pure so they can be tested.
#[derive(Debug, PartialEq)]
pub enum TabAction {
    New,
    Close,
    Next,
    Prev,
    Quit,
    Rename,
    MoveLeft,
    MoveRight,
    SearchForward,
    SearchBackward,
    Hints,
    ToggleVi,
    ZoomIn,
    ZoomOut,
    ZoomReset,
    ScrollPageUp,
    ScrollPageDown,
    ScrollHalfUp,
    ScrollHalfDown,
    ScrollTop,
    ScrollBottom,
    ClearHistory,
    ToggleFullscreen,
}

/// Map a key press to a tab action, if it is one.
pub fn tab_shortcut(logical_key: &Key, mods: ModifiersState) -> Option<TabAction> {
    let cmd = mods.super_key();
    let ctrl = mods.control_key();
    let shift = mods.shift_key();
    let ctrl_shift = ctrl && shift;
    match logical_key {
        Key::Character(s) if s.eq_ignore_ascii_case("t") && (cmd || (ctrl && shift)) => {
            Some(TabAction::New)
        }
        Key::Character(s) if s.eq_ignore_ascii_case("w") && (cmd || (ctrl && shift)) => {
            Some(TabAction::Close)
        }
        Key::Named(NamedKey::PageUp) if ctrl && shift => Some(TabAction::ScrollHalfUp),
        Key::Named(NamedKey::PageDown) if ctrl && shift => Some(TabAction::ScrollHalfDown),
        Key::Named(NamedKey::Tab) if ctrl => Some(if shift {
            TabAction::Prev
        } else {
            TabAction::Next
        }),
        Key::Named(NamedKey::PageDown) if ctrl => Some(TabAction::Next),
        Key::Named(NamedKey::PageUp) if ctrl => Some(TabAction::Prev),
        Key::Character(s) if s == "]" && cmd && shift => Some(TabAction::Next),
        Key::Character(s) if s == "[" && cmd && shift => Some(TabAction::Prev),
        Key::Character(s) if s.eq_ignore_ascii_case("q") && (cmd || (ctrl && shift)) => {
            Some(TabAction::Quit)
        }
        Key::Named(NamedKey::F2) => Some(TabAction::Rename),
        // Tab reordering: Ctrl+Shift+Alt+Left/Right.
        Key::Named(NamedKey::ArrowLeft) if mods.control_key() && shift && mods.alt_key() => {
            Some(TabAction::MoveLeft)
        }
        Key::Named(NamedKey::ArrowRight) if mods.control_key() && shift && mods.alt_key() => {
            Some(TabAction::MoveRight)
        }
        // Zoom: Ctrl/Cmd with =/+ and -, and 0 to reset.
        Key::Character(s) if (s == "=" || s == "+") && (ctrl || cmd) => Some(TabAction::ZoomIn),
        Key::Character(s) if s == "-" && (ctrl || cmd) => Some(TabAction::ZoomOut),
        Key::Character(s) if s == "0" && (ctrl || cmd) => Some(TabAction::ZoomReset),
        // Scrollback navigation.
        Key::Named(NamedKey::PageUp) if shift && !ctrl => Some(TabAction::ScrollPageUp),
        Key::Named(NamedKey::PageDown) if shift && !ctrl => Some(TabAction::ScrollPageDown),
        Key::Named(NamedKey::Home) if ctrl && shift => Some(TabAction::ScrollTop),
        Key::Named(NamedKey::End) if ctrl && shift => Some(TabAction::ScrollBottom),
        // History and window.
        Key::Character(s) if s.eq_ignore_ascii_case("k") && ctrl && shift => {
            Some(TabAction::ClearHistory)
        }
        Key::Named(NamedKey::F11) => Some(TabAction::ToggleFullscreen),
        Key::Character(s) if s.eq_ignore_ascii_case("f") && (ctrl_shift || cmd) => {
            Some(TabAction::SearchForward)
        }
        Key::Character(s) if s.eq_ignore_ascii_case("b") && ctrl_shift => {
            Some(TabAction::SearchBackward)
        }
        Key::Character(s) if s.eq_ignore_ascii_case("o") && ctrl_shift => Some(TabAction::Hints),
        Key::Named(NamedKey::Space) if ctrl_shift => Some(TabAction::ToggleVi),
        _ => None,
    }
}

/// Encode a mouse report: SGR (`\x1b[<b;c;rM`) or legacy X10 bytes.
/// `code` is the xterm button code (0 left, 1 middle, 2 right, 64/65 wheel,
/// plus 32 for motion). `release` makes it a button-up.
pub fn encode_mouse(code: u8, col: usize, row: usize, release: bool, sgr: bool) -> Vec<u8> {
    let c = (col + 1).min(223);
    let r = (row + 1).min(223);
    if sgr {
        let terminator = if release { 'm' } else { 'M' };
        format!("\x1b[<{code};{c};{r}{terminator}").into_bytes()
    } else {
        let cb = if release { 3u8 } else { code };
        vec![
            0x1b,
            b'[',
            b'M',
            32u8.wrapping_add(cb),
            (32 + c) as u8,
            (32 + r) as u8,
        ]
    }
}

/// Schemes that open without asking; anything else is ignored.
pub fn link_allowed(uri: &str) -> bool {
    let lower = uri.trim().to_ascii_lowercase();
    lower.starts_with("http://") || lower.starts_with("https://") || lower.starts_with("mailto:")
}

/// Ask the OS to open a URI in the user's browser.
fn open_url(uri: &str) {
    #[cfg(target_os = "macos")]
    let mut command = std::process::Command::new("open");
    #[cfg(windows)]
    let mut command = {
        let mut c = std::process::Command::new("cmd");
        c.args(["/C", "start", ""]);
        c
    };
    #[cfg(not(any(target_os = "macos", windows)))]
    let mut command = std::process::Command::new("xdg-open");
    let _ = command.arg(uri).spawn();
}

/// One-line footer drawn over the bottom grid row (search, rename, prompts).
#[derive(Clone, Debug, PartialEq)]
pub struct Footer {
    pub text: String,
    /// Column of the text caret.
    pub cursor: usize,
    /// Right-aligned text, e.g. a match counter.
    pub right: String,
}

/// Footer for the search prompt: `/query` forward, `?query` backwards.
pub fn search_footer(query: &str, forward: bool, matched: bool) -> Footer {
    let prefix = if forward { '/' } else { '?' };
    let text = format!("{prefix}{query}");
    let right = if query.is_empty() {
        String::new()
    } else if matched {
        "match".to_string()
    } else {
        "no match".to_string()
    };
    let cursor = text.chars().count();
    Footer {
        text,
        cursor,
        right,
    }
}

/// Build the footer row as cells: selection-coloured background, text at the
/// left with a block caret, optional text right-aligned.
pub fn footer_cells(footer: &Footer, cols: usize, fg: u32, bg: u32, caret_bg: u32) -> Vec<Cell> {
    let mut row: Vec<Cell> = (0..cols)
        .map(|_| Cell {
            ch: ' ' as u32,
            fg,
            bg,
            flags: 0,
            link: 0,
        })
        .collect();
    let text_chars: Vec<char> = footer.text.chars().collect();
    for (i, ch) in text_chars.iter().enumerate() {
        if i < cols {
            row[i].ch = *ch as u32;
        }
    }
    if footer.cursor < cols {
        row[footer.cursor].ch = ' ' as u32;
        row[footer.cursor].bg = caret_bg;
        row[footer.cursor].fg = bg;
    }
    let right_chars: Vec<char> = footer.right.chars().collect();
    if right_chars.len() < cols {
        let start = cols - right_chars.len();
        for (i, ch) in right_chars.iter().enumerate() {
            row[start + i].ch = *ch as u32;
        }
    }
    row
}

/// Drop C0 (except TAB, LF, CR), DEL and C1 control characters from a paste.
pub fn sanitize_paste(text: &str) -> String {
    text.chars()
        .filter(|&c| {
            let cp = c as u32;
            (cp == 0x09 || cp == 0x0a || cp == 0x0d)
                || !(cp <= 0x1f || cp == 0x7f || (0x80..=0x9f).contains(&cp))
        })
        .collect()
}

/// True when pasting without bracketed paste could run commands on its own.
pub fn paste_needs_confirm(text: &str) -> bool {
    let trimmed = text.trim_end_matches(['\r', '\n']);
    trimmed.contains('\n') || trimmed.contains('\r')
}

/// Mix the bell colour into the background for the visual flash.
pub fn flash_bg(bg: [u8; 3], bell: [u8; 3]) -> [u8; 3] {
    let t = 0.35f32;
    let mix = |a: u8, b: u8| -> u8 {
        (a as f32 * (1.0 - t) + b as f32 * t)
            .round()
            .clamp(0.0, 255.0) as u8
    };
    [
        mix(bg[0], bell[0]),
        mix(bg[1], bell[1]),
        mix(bg[2], bell[2]),
    ]
}

/// Vi mode selection kind.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ViMode {
    Normal,
    Char,
    Line,
}

/// State of the keyboard cursor when vi mode is active.
#[derive(Clone, Debug, PartialEq)]
pub struct ViState {
    pub cursor: (usize, usize),
    pub anchor: Option<(usize, usize)>,
    pub mode: ViMode,
    pub pending_g: bool,
}

fn char_class(c: char) -> u8 {
    if c.is_whitespace() {
        0
    } else if c.is_alphanumeric() || c == '_' {
        1
    } else {
        2
    }
}

/// Start of the next word after `at` (vim `w`).
pub fn move_word_next(lines: &[String], at: (usize, usize)) -> (usize, usize) {
    let mut line = at.0;
    let mut col = at.1;
    if lines.is_empty() {
        return at;
    }
    loop {
        let chars: Vec<char> = lines[line].chars().collect();
        if col < chars.len() && !chars[col].is_whitespace() {
            // Drop the rest of the run we are on.
            let class = char_class(chars[col]);
            while col < chars.len() && char_class(chars[col]) == class {
                col += 1;
            }
        }
        while col < chars.len() && chars[col].is_whitespace() {
            col += 1;
        }
        if col < chars.len() {
            return (line, col);
        }
        if line + 1 >= lines.len() {
            return (line, chars.len().saturating_sub(1));
        }
        line += 1;
        col = 0;
        // The first word of a new line starts where the blanks end.
        let next: Vec<char> = lines[line].chars().collect();
        while col < next.len() && next[col].is_whitespace() {
            col += 1;
        }
        if col < next.len() {
            return (line, col);
        }
    }
}

/// Start of the word before `at`.
pub fn move_word_back(lines: &[String], at: (usize, usize)) -> (usize, usize) {
    let mut line = at.0;
    let mut col = at.1;
    if lines.is_empty() {
        return at;
    }
    loop {
        let chars: Vec<char> = lines[line].chars().collect();
        if col > 0 {
            col -= 1;
            while col > 0 && chars[col].is_whitespace() {
                col -= 1;
            }
            if chars[col].is_whitespace() {
                // Line was blank before the cursor.
            } else {
                let class = char_class(chars[col]);
                while col > 0 && char_class(chars[col - 1]) == class {
                    col -= 1;
                }
                return (line, col);
            }
        }
        if line == 0 {
            return (0, 0);
        }
        line -= 1;
        col = lines[line].chars().count();
    }
}

/// End of the word at or after `at` (vim `e`).
pub fn move_word_end(lines: &[String], at: (usize, usize)) -> (usize, usize) {
    let mut line = at.0;
    let mut col = at.1;
    let mut first = true;
    if lines.is_empty() {
        return at;
    }
    loop {
        let chars: Vec<char> = lines[line].chars().collect();
        let mut c = col;
        while c < chars.len() && chars[c].is_whitespace() {
            c += 1;
        }
        if c < chars.len() {
            let class = char_class(chars[c]);
            let mut e = c;
            while e + 1 < chars.len() && char_class(chars[e + 1]) == class {
                e += 1;
            }
            if e > col || !first || c > col {
                return (line, e);
            }
            // Already on the last char of a word: move on to the next one.
            col = c + 1;
            first = false;
            continue;
        }
        if line + 1 >= lines.len() {
            return (line, chars.len().saturating_sub(1));
        }
        line += 1;
        col = 0;
        first = false;
    }
}

/// First non-blank column of a line.
pub fn first_non_blank(line: &str) -> usize {
    line.chars().position(|c| !c.is_whitespace()).unwrap_or(0)
}

/// Last non-blank column of a line.
pub fn last_non_blank(line: &str) -> usize {
    line.trim_end().chars().count().saturating_sub(1)
}

/// Text of a linear selection between two points (inclusive), lines joined by LF.
pub fn selection_text(lines: &[String], a: (usize, usize), b: (usize, usize)) -> String {
    let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
    let mut out = String::new();
    for line in lo.0..=hi.0.min(lines.len().saturating_sub(1)) {
        let text = &lines[line];
        let chars: Vec<char> = text.chars().collect();
        let from = if line == lo.0 {
            lo.1.min(chars.len())
        } else {
            0
        };
        let to = if line == hi.0 {
            (hi.1 + 1).min(chars.len())
        } else {
            chars.len()
        };
        if from < to {
            out.extend(chars[from..to].iter());
        }
        if line < hi.0 {
            out.push('\n');
        }
    }
    out
}

/// Text of whole lines `a..=b` (trimmed at the right).
pub fn lines_text(lines: &[String], a: usize, b: usize) -> String {
    let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
    let hi = hi.min(lines.len().saturating_sub(1));
    let mut out = String::new();
    for (i, line) in lines.iter().enumerate().take(hi + 1).skip(lo) {
        if i > lo {
            out.push('\n');
        }
        out.push_str(line.trim_end());
    }
    out
}

/// A jump target found on screen for hint mode.
#[derive(Clone, Debug, PartialEq)]
pub struct Hint {
    pub label: char,
    pub text: String,
    /// Row within the terminal grid (bar excluded), and inclusive char columns.
    pub row: usize,
    pub start: usize,
    pub end: usize,
}

/// True when a token looks like something worth opening or copying.
pub fn classify_hint(token: &str) -> Option<&'static str> {
    let lower = token.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") || lower.starts_with("mailto:")
    {
        Some("url")
    } else if lower.starts_with("ftp://") {
        Some("url")
    } else if token.starts_with('/') || token.starts_with("~/") || token.starts_with("./") {
        Some("path")
    } else {
        None
    }
}

/// Scan visible lines for hints, labelling them from `alphabet` in order.
pub fn scan_hints(lines: &[String], alphabet: &str, limit: usize) -> Vec<Hint> {
    let mut hints = Vec::new();
    let labels: Vec<char> = alphabet.chars().collect();
    if labels.is_empty() {
        return hints;
    }
    for (row, line) in lines.iter().enumerate() {
        let chars: Vec<char> = line.chars().collect();
        let mut i = 0usize;
        while i < chars.len() && hints.len() < limit {
            if chars[i].is_whitespace() {
                i += 1;
                continue;
            }
            let start = i;
            while i < chars.len() && !chars[i].is_whitespace() {
                i += 1;
            }
            let mut s = start;
            let mut e = i; // exclusive
                           // Trim wrapping punctuation so "(https://x)" and "path," still match.
            while e > s && ".,;:!?)]}>\"'".contains(chars[e - 1]) {
                e -= 1;
            }
            while s < e && "([{<\"'".contains(chars[s]) {
                s += 1;
            }
            if e <= s {
                continue;
            }
            let token: String = chars[s..e].iter().collect();
            if classify_hint(&token).is_none() {
                continue;
            }
            let label = labels[hints.len() % labels.len()];
            hints.push(Hint {
                label,
                text: token,
                row,
                start: s,
                end: e - 1,
            });
        }
        if hints.len() >= limit {
            break;
        }
    }
    hints
}

/// Word around `col` (inclusive character columns). A word is any run of
/// characters that is not in `escape_chars`, not whitespace and not a control.
pub fn word_range(text: &str, col: usize, escape_chars: &str) -> Option<(usize, usize)> {
    let chars: Vec<char> = text.chars().collect();
    if chars.is_empty() {
        return None;
    }
    let col = col.min(chars.len() - 1);
    let is_word = |c: char| !escape_chars.contains(c) && !c.is_whitespace() && !c.is_control();
    if !is_word(chars[col]) {
        return None;
    }
    let mut start = col;
    while start > 0 && is_word(chars[start - 1]) {
        start -= 1;
    }
    let mut end = col;
    while end + 1 < chars.len() && is_word(chars[end + 1]) {
        end += 1;
    }
    Some((start, end))
}

/// Whole line range for triple click: column 0 to the last non-blank char.
pub fn line_range(text: &str) -> Option<(usize, usize)> {
    let trimmed = text.trim_end();
    if trimmed.is_empty() {
        return None;
    }
    Some((0, trimmed.chars().count() - 1))
}

/// Byte offset of the `col`-th character of `text`.
fn char_to_byte(text: &str, col: usize) -> usize {
    text.char_indices()
        .nth(col)
        .map(|(byte, _)| byte)
        .unwrap_or(text.len())
}

/// Find `query` (ASCII case-insensitive) in `lines`, starting at `from` and
/// wrapping around. Returns the (line, char column) of the match.
pub fn find_in_lines(
    lines: &[String],
    query: &str,
    from: (usize, usize),
    forward: bool,
) -> Option<(usize, usize)> {
    if query.is_empty() || lines.is_empty() {
        return None;
    }
    let needle = query.to_ascii_lowercase();
    let n = lines.len();
    let lowered: Vec<String> = lines.iter().map(|l| l.to_ascii_lowercase()).collect();
    let start_line = from.0 % n;
    if forward {
        for step in 0..n {
            let idx = (start_line + step) % n;
            let line = &lowered[idx];
            let start_byte = if step == 0 {
                char_to_byte(&lines[idx], from.1)
            } else {
                0
            };
            if start_byte <= line.len() {
                if let Some(pos) = line[start_byte..].find(&needle) {
                    let byte = start_byte + pos;
                    let col = lines[idx][..byte].chars().count();
                    return Some((idx, col));
                }
            }
        }
    } else {
        for step in 0..n {
            let idx = (start_line + n - step) % n;
            let line = &lowered[idx];
            let limit = if step == 0 {
                char_to_byte(&lines[idx], from.1)
            } else {
                line.len()
            };
            let limit = limit.min(line.len());
            if let Some(pos) = line[..limit].rfind(&needle) {
                let byte = pos;
                let col = lines[idx][..byte].chars().count();
                return Some((idx, col));
            }
        }
    }
    None
}

/// OSC 52 policy: may programs set the clipboard?
pub fn osc52_write_allowed(policy: &str) -> bool {
    policy != "disabled"
}

/// OSC 52 policy: may programs read the clipboard?
pub fn osc52_read_allowed(policy: &str) -> bool {
    policy == "copy_paste"
}

/// Standard base64 (with padding), for answering OSC 52 queries.
pub fn base64_encode(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((triple >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3f) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((triple >> 6) & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(triple & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

/// Map the config's cursor style name onto the renderer enum.
pub fn cursor_style_from(name: &str) -> CursorStyle {
    match name.to_ascii_lowercase().as_str() {
        "bar" => CursorStyle::Bar,
        "underline" => CursorStyle::Underline,
        _ => CursorStyle::Block,
    }
}

/// Geometry of one tab slot in the bar, in grid columns.
#[derive(Debug, PartialEq)]
pub struct TabSlot {
    /// First column of the slot.
    pub start: usize,
    /// How many columns the slot spans.
    pub width: usize,
    /// Column of the close mark (`x`).
    pub close: usize,
}

/// Split the bar row into equal slots, one per tab, matching the rust build.
pub fn tab_bar_layout(cols: usize, count: usize) -> Vec<TabSlot> {
    if count == 0 || cols == 0 {
        return Vec::new();
    }
    let slot_w = (cols / count).max(3);
    (0..count)
        .map(|i| {
            let start = i * slot_w;
            let width = slot_w.min(cols.saturating_sub(start));
            let close = start + width.saturating_sub(1).max(1);
            TabSlot {
                start,
                width,
                close,
            }
        })
        .collect()
}

/// Hit-test a bar cell: returns the tab index and whether the close mark was hit.
pub fn tab_bar_hit(cols: usize, count: usize, col: usize, row: usize) -> Option<(usize, bool)> {
    if row != 0 {
        return None;
    }
    for (i, slot) in tab_bar_layout(cols, count).iter().enumerate() {
        if col >= slot.start && col < slot.start + slot.width {
            return Some((i, col == slot.close));
        }
    }
    None
}

/// Build the tab bar as one grid row: active tab highlighted, others muted.
pub fn tab_bar_row(titles: &[String], active: usize, cols: usize) -> Vec<Cell> {
    const BG_ACTIVE: u32 = 0x2d4f6b;
    const BG_IDLE: u32 = 0x1b2230;
    const FG_ACTIVE: u32 = 0xffffff;
    const FG_IDLE: u32 = 0x9aa4b2;
    let slots = tab_bar_layout(cols, titles.len());
    let mut cells: Vec<Cell> = (0..cols)
        .map(|_| Cell {
            ch: ' ' as u32,
            fg: FG_IDLE,
            bg: BG_IDLE,
            flags: 0,
            link: 0,
        })
        .collect();
    for (i, title) in titles.iter().enumerate() {
        let Some(slot) = slots.get(i) else { break };
        let is_active = i == active;
        let (bg, fg) = if is_active {
            (BG_ACTIVE, FG_ACTIVE)
        } else {
            (BG_IDLE, FG_IDLE)
        };
        // Fill the whole slot so the highlight spans its width.
        for col in slot.start..(slot.start + slot.width).min(cols) {
            cells[col].bg = bg;
            cells[col].fg = fg;
        }
        let label = format!("{} {}", i + 1, title);
        let room = slot.close.saturating_sub(slot.start + 1);
        for (k, ch) in label.chars().take(room).enumerate() {
            let col = slot.start + 1 + k;
            if col < cols && col < slot.close {
                cells[col].ch = ch as u32;
            }
        }
        if slot.close < cols {
            cells[slot.close].ch = 'x' as u32;
        }
    }
    cells
}

/// Encode a key press into the bytes a terminal expects.
pub fn encode_key(
    logical_key: &Key,
    text: Option<&str>,
    pressed: bool,
    mods: ModifiersState,
) -> Option<Vec<u8>> {
    if !pressed {
        return None;
    }
    // Ctrl+letter covers the control bytes (Ctrl+C, Ctrl+D, ...).
    if mods.control_key() && !mods.super_key() {
        if let Key::Character(s) = logical_key {
            if s.chars().count() == 1 {
                let ch = s.chars().next()?;
                let lower = ch.to_ascii_lowercase();
                if lower.is_ascii() {
                    let code = (lower as u8) & 0x1f;
                    if code != 0 {
                        return Some(vec![code]);
                    }
                }
            }
        }
    }
    match logical_key {
        Key::Named(NamedKey::Enter) => Some(b"\r".to_vec()),
        Key::Named(NamedKey::Tab) => Some(b"\t".to_vec()),
        Key::Named(NamedKey::Backspace) => Some(vec![0x7f]),
        Key::Named(NamedKey::Escape) => Some(vec![0x1b]),
        Key::Named(NamedKey::ArrowUp) => Some(b"\x1b[A".to_vec()),
        Key::Named(NamedKey::ArrowDown) => Some(b"\x1b[B".to_vec()),
        Key::Named(NamedKey::ArrowRight) => Some(b"\x1b[C".to_vec()),
        Key::Named(NamedKey::ArrowLeft) => Some(b"\x1b[D".to_vec()),
        Key::Named(NamedKey::Home) => Some(b"\x1b[H".to_vec()),
        Key::Named(NamedKey::End) => Some(b"\x1b[F".to_vec()),
        Key::Named(NamedKey::PageUp) => Some(b"\x1b[5~".to_vec()),
        Key::Named(NamedKey::PageDown) => Some(b"\x1b[6~".to_vec()),
        Key::Named(NamedKey::Delete) => Some(b"\x1b[3~".to_vec()),
        _ => text.map(|t| t.as_bytes().to_vec()),
    }
}

struct App {
    shell: String,
    settings: Config,
    theme: Theme,
    proxy: EventLoopProxy<UserEvent>,
    window: Option<Arc<Window>>,
    surface: Option<wgpu::Surface<'static>>,
    config: Option<wgpu::SurfaceConfiguration>,
    gpu: Option<GpuRenderer>,
    tabs: Vec<Tab>,
    active: usize,
    next_tab_id: u64,
    _runtime: Option<Runtime>,
    mods: ModifiersState,
    window_title: String,
    clipboard: Option<arboard::Clipboard>,
    selection: Option<((usize, usize), (usize, usize))>,
    dragging: bool,
    cursor_pos: (f64, f64),
    /// Inline editor content while renaming the active tab (F2).
    rename: Option<String>,
    /// When a quit was requested with shells still running.
    pending_exit: Option<Instant>,
    /// Button held during a reported drag (xterm button code).
    held_button: Option<u8>,
    /// Logical font size in use (config value, then zoomed with the keyboard).
    font_size: f32,
    /// Open search prompt: the query being typed.
    search: Option<String>,
    /// Direction of the next match jump.
    search_forward: bool,
    /// Where the last match starts (line, char column).
    search_match: Option<(usize, usize)>,
    /// Last click (time, grid cell, count) for double and triple clicks.
    click_info: Option<(Instant, (usize, usize), u8)>,
    /// Hints overlay: candidates and the query typed so far.
    hints: Option<(Vec<Hint>, String)>,
    /// Vi mode keyboard cursor, when active.
    vi: Option<ViState>,
    /// Visual bell flash deadline and the rate limit for the bell command.
    bell_until: Option<Instant>,
    last_bell_cmd: Option<Instant>,
    /// OSC 9/777 notification shown in the title until this instant.
    notify_until: Option<Instant>,
    notify_text: Option<String>,
    /// Multiline paste waiting for a y/N confirmation.
    pending_paste: Option<String>,
    /// Config file being watched for hot reload.
    config_path: Option<PathBuf>,
    config_mtime: Option<SystemTime>,
    last_config_check: Instant,
    /// Link under the pointer, echoed in the window title.
    hovered_link: Option<String>,
    /// Cursor blink phase and the deadline of the next toggle.
    blink_on: bool,
    blink_next: Option<Instant>,
}

impl App {
    fn active_tab(&self) -> Option<&Tab> {
        self.tabs.get(self.active)
    }

    fn active_tab_mut(&mut self) -> Option<&mut Tab> {
        self.tabs.get_mut(self.active)
    }

    /// True when the tab bar is on screen (one extra row above the grid).
    fn bar_rows(&self) -> usize {
        if self.tabs.len() > 1 {
            1
        } else {
            0
        }
    }

    /// Columns and terminal rows that fit in a surface of this size, taking
    /// the padding margin and the tab bar into account.
    fn grid_dims(&self, width: u32, height: u32, cell_w: f32, cell_h: f32) -> (usize, usize) {
        let scale = self
            .window
            .as_ref()
            .map(|w| w.scale_factor() as f32)
            .unwrap_or(1.0);
        let pad_x = self.settings.window.padding_x * scale;
        let pad_y = self.settings.window.padding_y * scale;
        let usable_w = (width as f32 - 2.0 * pad_x).max(cell_w);
        let usable_h = (height as f32 - 2.0 * pad_y).max(cell_h);
        let cols = ((usable_w / cell_w).floor() as usize).max(8);
        let total_rows = ((usable_h / cell_h).floor() as usize).max(2);
        let rows = total_rows.saturating_sub(self.bar_rows()).max(1);
        (cols, rows)
    }

    /// Spawn a shell in a new tab with its own Blood terminal and PTY bridge.
    fn spawn_tab(&mut self, cols: usize, rows: usize) -> Option<Tab> {
        let mut term = Terminal::new(rows, cols);
        term.set_scrollback(self.settings.scrollback);
        let mut pty =
            Pty::spawn_with_term(&self.shell, cols as u16, rows as u16, &self.settings.term)
                .ok()?;
        let id = self.next_tab_id;
        self.next_tab_id += 1;
        if let Some(rx) = pty.take_output() {
            let proxy = self.proxy.clone();
            std::thread::Builder::new()
                .name(format!("littera-pty-bridge-{id}"))
                .spawn(move || {
                    while let Ok(chunk) = rx.recv() {
                        if proxy
                            .send_event(UserEvent::Output {
                                tab: id,
                                bytes: chunk,
                            })
                            .is_err()
                        {
                            break;
                        }
                    }
                })
                .ok();
        }
        Some(Tab {
            id,
            term,
            pty,
            title: "shell".to_string(),
            manual_title: false,
            exited: false,
            bell_seen: 0,
        })
    }

    /// True while any shell is still alive.
    fn any_running(&mut self) -> bool {
        let mut running = false;
        for tab in self.tabs.iter_mut() {
            if !tab.exited && !tab.pty.is_running() {
                tab.exited = true;
            }
            if !tab.exited {
                running = true;
            }
        }
        running
    }

    /// Quit, asking for a second press when shells are still running.
    fn request_quit(&mut self, event_loop: &ActiveEventLoop) {
        if self.settings.confirm_exit && self.any_running() {
            let now = Instant::now();
            if let Some(at) = self.pending_exit {
                if now.duration_since(at) <= Duration::from_secs(3) {
                    event_loop.exit();
                    return;
                }
            }
            self.pending_exit = Some(now);
            if let Some(window) = self.window.as_ref() {
                window.set_title("Press the shortcut again to quit");
            }
            return;
        }
        event_loop.exit();
    }

    /// Start renaming the active tab, seeded with its current title.
    fn open_rename(&mut self) {
        if let Some(tab) = self.active_tab() {
            self.rename = Some(tab.title.clone());
        }
    }

    fn commit_rename(&mut self) {
        if let Some(text) = self.rename.take() {
            let trimmed = text.trim().to_string();
            if let Some(tab) = self.tabs.get_mut(self.active) {
                if !trimmed.is_empty() {
                    tab.title = trimmed;
                    tab.manual_title = true;
                }
            }
        }
    }

    /// Handle keys while the rename editor is open; returns true when consumed.
    fn handle_rename_key(&mut self, ev: &KeyEvent) -> bool {
        if self.rename.is_none() {
            return false;
        }
        if ev.state != ElementState::Pressed {
            return true;
        }
        match &ev.logical_key {
            Key::Named(NamedKey::Enter) => self.commit_rename(),
            Key::Named(NamedKey::Escape) => self.rename = None,
            Key::Named(NamedKey::Backspace) => {
                if let Some(text) = self.rename.as_mut() {
                    text.pop();
                }
            }
            _ => {
                if let Some(t) = ev.text.as_deref() {
                    if let Some(text) = self.rename.as_mut() {
                        for ch in t.chars() {
                            if !ch.is_control() && text.chars().count() < 32 {
                                text.push(ch);
                            }
                        }
                    }
                }
            }
        }
        if let Some(window) = self.window.as_ref() {
            window.request_redraw();
        }
        true
    }

    /// Open a new tab and focus it.
    fn new_tab(&mut self) {
        let (Some(gpu), Some(config)) = (self.gpu.as_ref(), self.config.as_ref()) else {
            return;
        };
        let (cell_w, cell_h) = gpu.cell_size();
        let (cols, rows) = self.grid_dims(config.width, config.height, cell_w, cell_h);
        if let Some(tab) = self.spawn_tab(cols, rows) {
            self.tabs.push(tab);
            self.active = self.tabs.len() - 1;
            self.selection = None;
            // The bar just appeared: every terminal loses a row.
            self.sync_grid_size();
        }
    }

    /// Close a tab, picking a neighbour as the new focus.
    fn close_tab(&mut self, index: usize, event_loop: &ActiveEventLoop) {
        if index >= self.tabs.len() {
            return;
        }
        if self.tabs.len() == 1 {
            // Last tab: behave like closing the window.
            self.request_quit(event_loop);
            return;
        }
        self.tabs.remove(index);
        if self.active >= self.tabs.len() {
            self.active = self.tabs.len().saturating_sub(1);
        }
        self.selection = None;
        self.window_title.clear();
        self.sync_grid_size();
        self.sync_window_title();
    }

    fn switch_tab(&mut self, delta: isize) {
        if self.tabs.len() < 2 {
            return;
        }
        let n = self.tabs.len() as isize;
        self.active = (((self.active as isize + delta) % n + n) % n) as usize;
        self.selection = None;
        self.window_title.clear();
        self.sync_window_title();
    }

    fn resize_surface(&mut self, width: u32, height: u32) {
        if width == 0 || height == 0 {
            return;
        }
        let Some(config) = self.config.as_mut() else {
            return;
        };
        config.width = width;
        config.height = height;
        if let (Some(surface), Some(gpu)) = (self.surface.as_ref(), self.gpu.as_ref()) {
            surface.configure(gpu.device(), config);
        }
    }

    /// Keep the Blood grid and the PTY in step with the window size.
    fn sync_grid_size(&mut self) {
        let (Some(gpu), Some(config)) = (self.gpu.as_ref(), self.config.as_ref()) else {
            return;
        };
        let (cell_w, cell_h) = gpu.cell_size();
        let (cols, rows) = self.grid_dims(config.width, config.height, cell_w, cell_h);
        for tab in self.tabs.iter_mut() {
            if cols != tab.term.cols() || rows != tab.term.rows() {
                tab.term.resize(rows, cols);
                tab.pty.resize(cols as u16, rows as u16);
            }
        }
    }

    /// Grid cell under a physical-pixel position.
    fn cell_at(&self, x: f64, y: f64) -> Option<(usize, usize)> {
        let gpu = self.gpu.as_ref()?;
        let (cw, ch) = gpu.cell_size();
        let col = (x / cw as f64).floor().max(0.0) as usize;
        let row = (y / ch as f64).floor().max(0.0) as usize;
        Some((row, col))
    }

    fn selection_bounds(&self) -> Option<(usize, usize, usize, usize)> {
        let ((r0, c0), (r1, c1)) = self.selection?;
        Some(if (r1, c1) < (r0, c0) {
            (r1, c1, r0, c0)
        } else {
            (r0, c0, r1, c1)
        })
    }

    fn copy_selection(&mut self) {
        let Some((r0, c0, r1, c1)) = self.selection_bounds() else {
            return;
        };
        let Some(tab) = self.active_tab() else {
            return;
        };
        // The tab bar occupies row 0 while it is visible.
        let shift = if self.tabs.len() > 1 { 1 } else { 0 };
        let text = tab
            .term
            .text_range(r0.saturating_sub(shift), c0, r1.saturating_sub(shift), c1);
        if text.is_empty() {
            return;
        }
        if let Some(cb) = self.clipboard.as_mut() {
            let _ = cb.set_text(text);
        }
    }

    fn paste_clipboard(&mut self) {
        let Some(cb) = self.clipboard.as_mut() else {
            return;
        };
        let Ok(raw) = cb.get_text() else {
            return;
        };
        let clean = sanitize_paste(&raw);
        if clean.is_empty() {
            return;
        }
        let bracketed = self
            .active_tab()
            .map(|t| t.term.bracketed_paste())
            .unwrap_or(false);
        if bracketed {
            let mut payload = Vec::with_capacity(clean.len() + 12);
            payload.extend_from_slice(b"\x1b[200~");
            payload.extend_from_slice(clean.as_bytes());
            payload.extend_from_slice(b"\x1b[201~");
            if let Some(tab) = self.active_tab() {
                tab.pty.write(&payload);
            }
        } else if paste_needs_confirm(&clean) {
            self.pending_paste = Some(clean);
        } else if let Some(tab) = self.active_tab() {
            tab.pty.write(clean.as_bytes());
        }
    }

    /// Keys while a multiline paste waits for confirmation.
    fn handle_paste_confirm(&mut self, ev: &KeyEvent) -> bool {
        let Some(pending) = self.pending_paste.take() else {
            return false;
        };
        if ev.state != ElementState::Pressed {
            // Put the pending paste back and keep waiting.
            self.pending_paste = Some(pending);
            return true;
        }
        let accept = !self.mods.control_key()
            && !self.mods.alt_key()
            && !self.mods.super_key()
            && matches!(
                &ev.logical_key,
                Key::Character(s) if s.eq_ignore_ascii_case("y")
            )
            || matches!(ev.logical_key, Key::Named(NamedKey::Enter));
        let accept =
            accept && !self.mods.control_key() && !self.mods.alt_key() && !self.mods.super_key();
        if accept {
            if let Some(tab) = self.active_tab() {
                tab.pty.write(pending.as_bytes());
            }
        }
        if let Some(window) = self.window.as_ref() {
            window.request_redraw();
        }
        true
    }

    /// URI of the hyperlink under a window cell, if any.
    fn link_at_cell(&self, row: usize, col: usize) -> Option<String> {
        let shift = self.bar_rows();
        if row < shift {
            return None;
        }
        let tab = self.active_tab()?;
        let id = tab.term.link_at(row - shift, col);
        if id == 0 {
            return None;
        }
        let uri = tab.term.link(id);
        if uri.is_empty() {
            None
        } else {
            Some(uri)
        }
    }

    /// Show the hovered link in the window title, or restore the normal one.
    fn sync_hover_link(&mut self) {
        let (x, y) = self.cursor_pos;
        let hovered = self
            .cell_at(x, y)
            .and_then(|(row, col)| self.link_at_cell(row, col));
        if hovered == self.hovered_link {
            return;
        }
        self.hovered_link = hovered;
        if let Some(uri) = &self.hovered_link {
            if let Some(window) = self.window.as_ref() {
                window.set_title(&format!("{uri} (Ctrl+click to open)"));
            }
        } else {
            self.window_title.clear();
            self.sync_window_title();
        }
    }

    /// Recompute the grid after a font change and repaint.
    fn apply_font_size(&mut self, size: f32) {
        let size = size.clamp(6.0, 40.0);
        self.font_size = size;
        let scale = self
            .window
            .as_ref()
            .map(|w| w.scale_factor() as f32)
            .unwrap_or(1.0);
        if let Some(gpu) = self.gpu.as_mut() {
            gpu.set_font_size(size, scale);
        }
        self.sync_grid_size();
        if let Some(window) = self.window.as_ref() {
            window.request_redraw();
        }
    }

    fn zoom(&mut self, delta: f32) {
        let next = if delta == 0.0 {
            self.settings.font.size
        } else {
            self.font_size + delta
        };
        self.apply_font_size(next);
    }

    /// Scroll the active tab's viewport by `lines` (positive looks back).
    fn scroll_active(&mut self, lines: i64) {
        if let Some(tab) = self.active_tab_mut() {
            tab.term.scroll(lines);
        }
        if let Some(window) = self.window.as_ref() {
            window.request_redraw();
        }
    }

    /// Move the active tab one slot left or right.
    fn move_tab(&mut self, delta: isize) {
        let len = self.tabs.len();
        if len < 2 {
            return;
        }
        let target = self.active as isize + delta;
        if target < 0 || target >= len as isize {
            return;
        }
        let target = target as usize;
        self.tabs.swap(self.active, target);
        self.active = target;
        self.selection = None;
    }

    /// Text of the visible line at a window row (tab bar aware).
    fn visible_line_text(&mut self, window_row: usize) -> Option<String> {
        let shift = self.bar_rows();
        if window_row < shift {
            return None;
        }
        let tab = self.tabs.get_mut(self.active)?;
        let rows = tab.term.rows();
        let count = tab.term.line_count();
        let hist = count.saturating_sub(rows);
        let view = tab.term.scroll(0);
        let start = hist.saturating_sub(view);
        let line = start + (window_row - shift);
        if line >= count {
            return None;
        }
        Some(tab.term.line_text(line))
    }

    /// Selection for a double click at this window cell.
    fn word_selection_at(
        &mut self,
        at: (usize, usize),
    ) -> Option<((usize, usize), (usize, usize))> {
        let escape = self.settings.selection.semantic_escape_chars.clone();
        let text = self.visible_line_text(at.0)?;
        let (start, end) = word_range(&text, at.1, &escape)?;
        Some(((at.0, start), (at.0, end)))
    }

    /// Selection for a triple click at this window cell.
    fn line_selection_at(
        &mut self,
        at: (usize, usize),
    ) -> Option<((usize, usize), (usize, usize))> {
        let text = self.visible_line_text(at.0)?;
        let (start, end) = line_range(&text)?;
        Some(((at.0, start), (at.0, end)))
    }

    /// Run the configured bell command in the background (rate limited).
    fn run_bell_command(&mut self, notify: Option<&str>) {
        let now = Instant::now();
        if self
            .last_bell_cmd
            .is_some_and(|t| now.duration_since(t) < Duration::from_millis(500))
        {
            return;
        }
        let Some(cmd) = self.settings.bell.command.clone() else {
            return;
        };
        if cmd.trim().is_empty() {
            return;
        }
        self.last_bell_cmd = Some(now);
        #[cfg(windows)]
        let mut command = {
            let mut c = std::process::Command::new("cmd");
            c.args(["/C", &cmd]);
            c
        };
        #[cfg(not(windows))]
        let mut command = {
            let mut c = std::process::Command::new("sh");
            c.args(["-c", &cmd]);
            c
        };
        if let Some(text) = notify {
            command.env("LITTERA_NOTIFY", text);
        }
        let _ = command
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn();
    }

    /// Ring the bell: optional command plus the visual flash.
    fn ring_bell(&mut self) {
        self.run_bell_command(None);
        let ms = self.settings.bell.duration_ms;
        if ms > 0 {
            self.bell_until = Some(Instant::now() + Duration::from_millis(ms));
        }
        if let Some(window) = self.window.as_ref() {
            window.request_redraw();
        }
    }

    /// Show an OSC 9/777 notification in the title for three seconds.
    fn show_notification(&mut self, text: &str) {
        self.notify_text = Some(text.to_string());
        self.notify_until = Some(Instant::now() + Duration::from_secs(3));
        if let Some(window) = self.window.as_ref() {
            window.request_user_attention(Some(winit::window::UserAttentionType::Informational));
            window.request_redraw();
        }
        self.run_bell_command(Some(text));
    }

    /// The footer line to draw over the bottom row, if any. Priorities match
    /// the rust build: pending prompt, rename, search, then status text.
    fn footer(&self) -> Option<Footer> {
        if let Some(pending) = &self.pending_paste {
            let msg = format!(
                "Paste {} lines without bracketed paste? (y/N)",
                pending.lines().count()
            );
            let cursor = msg.chars().count();
            return Some(Footer {
                text: msg,
                cursor,
                right: String::new(),
            });
        }
        if let Some(edit) = &self.rename {
            let text = format!("Rename: {edit}");
            let cursor = text.chars().count();
            return Some(Footer {
                text,
                cursor,
                right: String::new(),
            });
        }
        if let Some(query) = &self.search {
            return Some(search_footer(
                query,
                self.search_forward,
                self.search_match.is_some(),
            ));
        }
        if let Some(note) = &self.notify_text {
            let cursor = usize::MAX;
            return Some(Footer {
                text: note.clone(),
                cursor,
                right: String::new(),
            });
        }
        if let Some((hints, _typed)) = &self.hints {
            // One line summary of the hint labels, cut to fit the screen.
            let parts: Vec<String> = hints
                .iter()
                .map(|h| {
                    let short: String = h.text.chars().take(24).collect();
                    format!("{}={}", h.label, short)
                })
                .collect();
            return Some(Footer {
                text: format!("Hints: {}", parts.join(" ")),
                cursor: usize::MAX,
                right: String::new(),
            });
        }
        if let Some(vi) = &self.vi {
            let right = match vi.mode {
                ViMode::Char => "VISUAL",
                ViMode::Line => "V-LINE",
                ViMode::Normal => "NORMAL",
            };
            return Some(Footer {
                text: "-- VI --".to_string(),
                cursor: usize::MAX,
                right: right.to_string(),
            });
        }
        None
    }

    /// Re-read the config file when its mtime changed.
    fn check_config(&mut self) {
        let Some(path) = self.config_path.clone() else {
            return;
        };
        let mtime = std::fs::metadata(&path)
            .ok()
            .and_then(|m| m.modified().ok());
        if mtime == self.config_mtime {
            return;
        }
        self.config_mtime = mtime;
        match config::load(&path) {
            Ok(cfg) => self.apply_config(cfg),
            Err(message) => eprintln!("littera: config: {message}"),
        }
    }

    /// Apply a freshly loaded config to the live window.
    fn apply_config(&mut self, cfg: Config) {
        self.settings = cfg;
        self.theme = Theme::from_config(&self.settings.theme);
        let scale = self
            .window
            .as_ref()
            .map(|w| w.scale_factor() as f32)
            .unwrap_or(1.0);
        if let Some(gpu) = self.gpu.as_mut() {
            gpu.set_padding(
                self.settings.window.padding_x * scale,
                self.settings.window.padding_y * scale,
            );
            gpu.set_cursor_style(cursor_style_from(&self.settings.cursor.style));
        }
        let family = self.settings.font.requested_family().to_string();
        let size = self.settings.font.size;
        self.font_size = size;
        if let Some(gpu) = self.gpu.as_mut() {
            gpu.set_font(&family, size, scale);
        }
        let limit = self.settings.scrollback;
        for tab in self.tabs.iter_mut() {
            tab.term.set_scrollback(limit);
        }
        self.sync_grid_size();
        if let Some(window) = self.window.as_ref() {
            window.request_redraw();
        }
    }

    /// Every line of the history-plus-screen buffer as text.
    fn all_lines(&mut self) -> Vec<String> {
        let Some(tab) = self.tabs.get_mut(self.active) else {
            return Vec::new();
        };
        let count = tab.term.line_count();
        (0..count).map(|i| tab.term.line_text(i)).collect()
    }

    /// Geometry helpers: (history lines, rows, view offset, top visible line).
    fn view_geometry(&mut self) -> (usize, usize, usize, usize) {
        let Some(tab) = self.tabs.get_mut(self.active) else {
            return (0, 0, 0, 0);
        };
        let rows = tab.term.rows();
        let count = tab.term.line_count();
        let hist = count.saturating_sub(rows);
        let view = tab.term.scroll(0);
        (hist, rows, view, hist.saturating_sub(view))
    }

    /// Scroll just enough to keep `line` on screen.
    fn ensure_line_visible(&mut self, line: usize) {
        let (hist, rows, _view, top) = self.view_geometry();
        if rows == 0 {
            return;
        }
        let bottom = top + rows - 1;
        if line < top {
            if let Some(tab) = self.tabs.get_mut(self.active) {
                tab.term.reveal(line);
            }
        } else if line > bottom {
            let want_top = line.saturating_sub(rows - 1);
            if let Some(tab) = self.tabs.get_mut(self.active) {
                if want_top < hist {
                    tab.term.reveal(want_top);
                } else {
                    // Bottom of the buffer: reveal a screen line resets the view.
                    let count = tab.term.line_count();
                    tab.term.reveal(count.saturating_sub(1));
                }
            }
        }
    }

    /// Mirror the vi cursor and selection into the highlight.
    fn sync_vi_selection(&mut self) {
        let Some(vi) = self.vi.clone() else {
            return;
        };
        let (hist, _rows, _view, top) = self.view_geometry();
        let _ = hist;
        let bar = self.bar_rows();
        let to_window = |line: usize| line.saturating_sub(top) + bar;
        let sel = match (vi.anchor, vi.mode) {
            (Some(anchor), ViMode::Char) => Some((
                (to_window(anchor.0), anchor.1),
                (to_window(vi.cursor.0), vi.cursor.1),
            )),
            (Some(anchor), ViMode::Line) => {
                let (lo, hi) = if anchor.0 <= vi.cursor.0 {
                    (anchor.0, vi.cursor.0)
                } else {
                    (vi.cursor.0, anchor.0)
                };
                let last_col = if vi.cursor.0 == hi {
                    vi.cursor.1
                } else {
                    anchor.1.max(vi.cursor.1)
                };
                Some(((to_window(lo), 0), (to_window(hi), last_col)))
            }
            _ => Some((
                (to_window(vi.cursor.0), vi.cursor.1),
                (to_window(vi.cursor.0), vi.cursor.1),
            )),
        };
        self.selection = sel;
    }

    fn enter_vi(&mut self) {
        let (hist, _rows, _view, _top) = self.view_geometry();
        let row = self.active_tab().map(|t| t.term.cursor().0).unwrap_or(0);
        let col = self.active_tab().map(|t| t.term.cursor().1).unwrap_or(0);
        self.vi = Some(ViState {
            cursor: (hist + row, col),
            anchor: None,
            mode: ViMode::Normal,
            pending_g: false,
        });
        self.sync_vi_selection();
        if let Some(window) = self.window.as_ref() {
            window.request_redraw();
        }
    }

    fn exit_vi(&mut self) {
        self.vi = None;
        self.selection = None;
        if let Some(window) = self.window.as_ref() {
            window.request_redraw();
        }
    }

    /// Keys while vi mode is active; returns true when consumed.
    fn handle_vi_key(&mut self, ev: &KeyEvent) -> bool {
        if self.vi.is_none() {
            return false;
        }
        if ev.state != ElementState::Pressed {
            return true;
        }
        let Key::Character(text) = &ev.logical_key else {
            if matches!(ev.logical_key, Key::Named(NamedKey::Escape)) {
                self.exit_vi();
            }
            return true;
        };
        let Some(ch) = text.chars().next() else {
            return true;
        };
        let lines = self.all_lines();
        let total = lines.len();
        let rows = self.view_geometry().1;
        let cols = self.active_tab().map(|t| t.term.cols()).unwrap_or(1);
        let mut vi = self.vi.clone().unwrap();
        let mut exit = false;
        let mut copy: Option<String> = None;
        let mut search: Option<bool> = None;
        let mut open_target: Option<String> = None;

        if vi.pending_g {
            vi.pending_g = false;
            if ch == 'g' {
                vi.cursor = (0, 0);
            }
        } else {
            match ch {
                'h' => vi.cursor.1 = vi.cursor.1.saturating_sub(1),
                'l' => vi.cursor.1 = (vi.cursor.1 + 1).min(cols.saturating_sub(1)),
                'j' => vi.cursor.0 = (vi.cursor.0 + 1).min(total.saturating_sub(1)),
                'k' => vi.cursor.0 = vi.cursor.0.saturating_sub(1),
                'w' => vi.cursor = move_word_next(&lines, vi.cursor),
                'b' => vi.cursor = move_word_back(&lines, vi.cursor),
                'e' => vi.cursor = move_word_end(&lines, vi.cursor),
                '0' => vi.cursor.1 = 0,
                '^' => {
                    let line = lines.get(vi.cursor.0).map(|s| s.as_str()).unwrap_or("");
                    vi.cursor.1 = first_non_blank(line);
                }
                '$' => {
                    let line = lines.get(vi.cursor.0).map(|s| s.as_str()).unwrap_or("");
                    vi.cursor.1 = last_non_blank(line);
                }
                'G' => {
                    // Last non-empty line.
                    let mut last = 0;
                    for (i, l) in lines.iter().enumerate() {
                        if !l.trim().is_empty() {
                            last = i;
                        }
                    }
                    vi.cursor.0 = last;
                }
                'H' => vi.cursor.0 = self.view_geometry().3.min(total.saturating_sub(1)),
                'M' => {
                    let top = self.view_geometry().3;
                    vi.cursor.0 = (top + rows.saturating_sub(1) / 2).min(total.saturating_sub(1));
                }
                'L' => {
                    let top = self.view_geometry().3;
                    vi.cursor.0 = (top + rows.saturating_sub(1)).min(total.saturating_sub(1));
                }
                'u' => {
                    let half = (rows / 2).max(1);
                    vi.cursor.0 = vi.cursor.0.saturating_sub(half);
                }
                'd' => {
                    let half = (rows / 2).max(1);
                    vi.cursor.0 = (vi.cursor.0 + half).min(total.saturating_sub(1));
                }
                'g' => vi.pending_g = true,
                'v' => {
                    if vi.mode == ViMode::Char {
                        vi.mode = ViMode::Normal;
                        vi.anchor = None;
                    } else {
                        vi.mode = ViMode::Char;
                        vi.anchor = Some(vi.cursor);
                    }
                }
                'V' => {
                    if vi.mode == ViMode::Line {
                        vi.mode = ViMode::Normal;
                        vi.anchor = None;
                    } else {
                        vi.mode = ViMode::Line;
                        vi.anchor = Some(vi.cursor);
                    }
                }
                'y' => {
                    let anchor = vi.anchor.unwrap_or(vi.cursor);
                    let text = match vi.mode {
                        ViMode::Line => lines_text(&lines, anchor.0, vi.cursor.0),
                        _ => selection_text(&lines, anchor, vi.cursor),
                    };
                    copy = Some(text);
                    exit = true;
                }
                'o' => {
                    let (hist, _r, _v, top) = self.view_geometry();
                    let _ = hist;
                    let screen_row = vi.cursor.0.saturating_sub(top);
                    if let Some(tab) = self.active_tab() {
                        let id = tab.term.link_at(screen_row, vi.cursor.1);
                        if id != 0 {
                            let uri = tab.term.link(id);
                            if !uri.is_empty() {
                                open_target = Some(uri);
                            }
                        }
                    }
                }
                '/' => search = Some(true),
                '?' => search = Some(false),
                'q' => exit = true,
                _ => {}
            }
        }

        if let Some(text) = copy {
            if let Some(cb) = self.clipboard.as_mut() {
                let _ = cb.set_text(text);
            }
            self.exit_vi();
            return true;
        }
        if let Some(uri) = open_target {
            if link_allowed(&uri) {
                open_url(&uri);
            }
            return true;
        }
        if let Some(forward) = search {
            self.exit_vi();
            self.open_search(forward);
            return true;
        }
        if exit {
            self.exit_vi();
            return true;
        }
        let line = vi.cursor.0;
        // Keep the column inside the line.
        let line_len = lines.get(line).map(|l| l.chars().count()).unwrap_or(0);
        if line_len > 0 && vi.cursor.1 >= line_len {
            vi.cursor.1 = line_len - 1;
        }
        self.vi = Some(vi);
        self.ensure_line_visible(line);
        self.sync_vi_selection();
        if let Some(window) = self.window.as_ref() {
            window.request_redraw();
        }
        true
    }

    /// Collect hints from the visible rows and show the prompt.
    fn open_hints(&mut self) {
        if self.hints.is_some() {
            self.close_hints();
            return;
        }
        let rows = self.active_tab().map(|t| t.term.rows()).unwrap_or(0);
        let bar = self.bar_rows();
        let mut lines = Vec::with_capacity(rows);
        for r in 0..rows {
            lines.push(self.visible_line_text(r + bar).unwrap_or_default());
        }
        let found = scan_hints(&lines, "abcdefghijklmnopqrstuvwxyz", 26);
        if found.is_empty() {
            self.notify_text = Some("No hints on screen".to_string());
            self.notify_until = Some(Instant::now() + Duration::from_millis(1500));
            if let Some(window) = self.window.as_ref() {
                window.request_redraw();
            }
            return;
        }
        self.hints = Some((found, String::new()));
        if let Some(window) = self.window.as_ref() {
            window.request_redraw();
        }
    }

    fn close_hints(&mut self) {
        self.hints = None;
        if let Some(window) = self.window.as_ref() {
            window.request_redraw();
        }
    }

    /// Activate a hint: URLs open, anything else is copied. Shift selects the
    /// span instead and Ctrl copies it, like the rust build.
    fn run_hint(&mut self, hint: Hint) {
        let shift = self.mods.shift_key();
        let ctrl_or_cmd = self.mods.control_key() || self.mods.super_key();
        if shift {
            let bar = self.bar_rows();
            self.selection = Some(((hint.row + bar, hint.start), (hint.row + bar, hint.end)));
            if self.settings.selection.save_to_clipboard {
                self.copy_selection();
            }
        } else if ctrl_or_cmd || classify_hint(&hint.text) != Some("url") {
            if let Some(cb) = self.clipboard.as_mut() {
                let _ = cb.set_text(hint.text.clone());
            }
        } else {
            open_url(&hint.text);
        }
        if let Some(window) = self.window.as_ref() {
            window.request_redraw();
        }
    }

    /// Keys while the hints overlay is open; returns true when consumed.
    fn handle_hint_key(&mut self, ev: &KeyEvent) -> bool {
        if self.hints.is_none() {
            return false;
        }
        if ev.state != ElementState::Pressed {
            return true;
        }
        if matches!(ev.logical_key, Key::Named(NamedKey::Escape)) {
            self.close_hints();
            return true;
        }
        if let Key::Character(s) = &ev.logical_key {
            if let Some(ch) = s.chars().next() {
                if ch.is_ascii_alphabetic() {
                    let lower = ch.to_ascii_lowercase();
                    let taken = self.hints.take();
                    if let Some((hints, typed)) = taken {
                        if let Some(hint) = hints.iter().find(|h| h.label == lower).cloned() {
                            self.close_hints();
                            self.run_hint(hint);
                            return true;
                        }
                        // No label matched: keep the overlay and remember the key.
                        self.hints = Some((hints, format!("{typed}{lower}")));
                    }
                    return true;
                }
            }
        }
        true
    }

    /// Open the search prompt (incremental search over the scrollback).
    fn open_search(&mut self, forward: bool) {
        self.search = Some(String::new());
        self.search_forward = forward;
        self.search_match = None;
        if let Some(window) = self.window.as_ref() {
            window.request_redraw();
        }
    }

    fn close_search(&mut self) {
        self.search = None;
        self.search_match = None;
        self.selection = None;
        if let Some(window) = self.window.as_ref() {
            window.request_redraw();
        }
    }

    /// Run the current query, optionally moving to the next match.
    fn run_search(&mut self, forward: bool) {
        let Some(query) = self.search.clone() else {
            return;
        };
        if query.is_empty() {
            return;
        }
        let len = query.chars().count().max(1);
        let found = {
            let Some(tab) = self.active_tab() else {
                return;
            };
            let count = tab.term.line_count();
            let lines: Vec<String> = (0..count).map(|i| tab.term.line_text(i)).collect();
            let rows = tab.term.rows();
            let hist = count.saturating_sub(rows);
            // Start after/before the current match, or from the ends.
            let from = match self.search_match {
                Some((line, col)) => {
                    if forward {
                        (line, col + len - 1)
                    } else {
                        (line, col.saturating_sub(1))
                    }
                }
                None => {
                    if forward {
                        (hist.saturating_add(rows).saturating_sub(1), 0)
                    } else {
                        (0, 0)
                    }
                }
            };
            find_in_lines(&lines, &query, from, forward).map(|(line, col)| {
                let view = tab.term.reveal(line);
                let start = hist.saturating_sub(view);
                (line, col, line.saturating_sub(start))
            })
        };
        match found {
            Some((line, col, row)) => {
                self.search_match = Some((line, col));
                // Highlight the match on the row where it now sits.
                self.selection = Some(((row, col), (row, col + len - 1)));
                if let Some(window) = self.window.as_ref() {
                    window.request_redraw();
                }
            }
            None => {
                self.search_match = None;
                self.selection = None;
                if let Some(window) = self.window.as_ref() {
                    window.request_redraw();
                }
            }
        }
    }

    /// Keys while the search prompt is open; returns true when consumed.
    fn handle_search_key(&mut self, ev: &KeyEvent) -> bool {
        if self.search.is_none() {
            return false;
        }
        if ev.state != ElementState::Pressed {
            return true;
        }
        match &ev.logical_key {
            Key::Named(NamedKey::Enter) => {
                let forward = if self.mods.shift_key() {
                    !self.search_forward
                } else {
                    self.search_forward
                };
                self.run_search(forward);
            }
            Key::Named(NamedKey::Escape) => self.close_search(),
            Key::Named(NamedKey::Backspace) => {
                if let Some(text) = self.search.as_mut() {
                    text.pop();
                }
                self.search_match = None;
                self.run_search(self.search_forward);
            }
            _ => {
                if let Some(t) = ev.text.as_deref() {
                    if let Some(text) = self.search.as_mut() {
                        for ch in t.chars() {
                            if !ch.is_control() && text.chars().count() < 64 {
                                text.push(ch);
                            }
                        }
                    }
                    self.search_match = None;
                    self.run_search(self.search_forward);
                }
            }
        }
        true
    }

    /// Rows in the active terminal (one page for scrolling).
    fn page_rows(&self) -> i64 {
        self.active_tab()
            .map(|t| t.term.rows() as i64)
            .unwrap_or(24)
    }

    /// Mouse reporting state of the active tab.
    fn mouse_state(&self) -> (u16, bool) {
        self.active_tab()
            .map(|t| t.term.mouse_mode())
            .unwrap_or((0, false))
    }

    /// Send a mouse report to the shell when the program asked for one.
    /// Returns true when the event was consumed by reporting.
    fn report_mouse(&mut self, code: u8, release: bool) -> bool {
        let (mode, sgr) = self.mouse_state();
        if mode == 0 || self.mods.shift_key() {
            return false;
        }
        let (x, y) = self.cursor_pos;
        let Some((row, col)) = self.cell_at(x, y) else {
            return false;
        };
        // Row 0 is the tab bar while it is showing.
        let shift = if self.tabs.len() > 1 { 1 } else { 0 };
        let row = row.saturating_sub(shift);
        let bytes = encode_mouse(code, col, row, release, sgr);
        if let Some(tab) = self.active_tab() {
            tab.pty.write(&bytes);
        }
        true
    }

    /// Copy and paste shortcuts; returns true when the key was consumed.
    fn handle_clipboard_key(&mut self, ev: &KeyEvent) -> bool {
        let ctrl_shift = self.mods.control_key() && self.mods.shift_key();
        let cmd = self.mods.super_key();
        match &ev.logical_key {
            Key::Character(s) if s.eq_ignore_ascii_case("c") && (ctrl_shift || cmd) => {
                self.copy_selection();
                true
            }
            Key::Character(s) if s.eq_ignore_ascii_case("v") && (ctrl_shift || cmd) => {
                self.paste_clipboard();
                true
            }
            // Plain Ctrl+V pastes too, matching the rust build's default binding.
            Key::Character(s) if s.eq_ignore_ascii_case("v") && self.mods.control_key() => {
                self.paste_clipboard();
                true
            }
            Key::Named(NamedKey::Insert) if self.mods.shift_key() && !self.mods.control_key() => {
                self.paste_clipboard();
                true
            }
            _ => false,
        }
    }

    /// Apply a title set by the program through OSC 0/2.
    fn sync_window_title(&mut self) {
        let Some(tab) = self.active_tab() else {
            return;
        };
        let reported = tab.term.title();
        let base = if reported.is_empty() {
            self.tabs[self.active].title.clone()
        } else {
            reported
        };
        if base == self.window_title {
            return;
        }
        self.window_title = base.clone();
        let title = if self.tabs.len() > 1 {
            format!("{base} ({}/{})", self.active + 1, self.tabs.len())
        } else {
            base
        };
        if let Some(window) = self.window.as_ref() {
            window.set_title(&title);
        }
    }

    /// Apply the `osc52` policy: honour writes, answer queries when allowed.
    fn sync_clipboard(&mut self) {
        let Some(tab) = self.active_tab() else {
            return;
        };
        let policy = self.settings.osc52.clone();
        let payload = tab.term.take_clipboard();
        let asked = tab.term.take_clipboard_query();

        if !payload.is_empty() && osc52_write_allowed(&policy) {
            if let Ok(text) = String::from_utf8(payload) {
                if let Some(cb) = self.clipboard.as_mut() {
                    let _ = cb.set_text(text);
                }
            }
        }
        if asked && osc52_read_allowed(&policy) {
            // Answer the query with the current clipboard, base64 encoded.
            let text = self
                .clipboard
                .as_mut()
                .and_then(|cb| cb.get_text().ok())
                .unwrap_or_default();
            let reply = format!("\x1b]52;c;{}\x07", base64_encode(text.as_bytes()));
            if let Some(tab) = self.active_tab() {
                tab.pty.write(reply.as_bytes());
            }
        }
    }

    fn redraw(&mut self) {
        let bounds = self.selection_bounds();
        let footer = self.footer();
        let show_bar = self.tabs.len() > 1;
        let active = self.active;
        let bars: Vec<String> = self
            .tabs
            .iter()
            .enumerate()
            .map(|(i, t)| {
                let _ = i;
                t.title.clone()
            })
            .collect();
        let (Some(gpu), Some(config), Some(surface)) = (
            self.gpu.as_mut(),
            self.config.as_ref(),
            self.surface.as_ref(),
        ) else {
            return;
        };
        let frame = match surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(t)
            | wgpu::CurrentSurfaceTexture::Suboptimal(t) => t,
            wgpu::CurrentSurfaceTexture::Outdated | wgpu::CurrentSurfaceTexture::Lost => {
                if let (Some(gpu), Some(config)) = (self.gpu.as_ref(), self.config.as_ref()) {
                    surface.configure(gpu.device(), config);
                }
                return;
            }
            _ => return,
        };
        let view = frame
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());
        let Some(tab) = self.tabs.get_mut(active) else {
            return;
        };
        let cols = tab.term.cols();
        let rows = tab.term.rows();
        let (crow, ccol, cvis) = tab.term.cursor();
        let scroll_view = tab.term.scroll(0);
        let grid = tab.term.snapshot();

        let (mut cells, total_rows, shift) = if show_bar {
            let mut all = tab_bar_row(&bars, active, cols);
            all.extend_from_slice(&grid);
            (all, rows + 1, 1usize)
        } else {
            (grid, rows, 0usize)
        };

        // Footer overlay on the bottom row.
        if let Some(f) = &footer {
            let fg_rgb = ((self.theme.fg[0] as u32) << 16)
                | ((self.theme.fg[1] as u32) << 8)
                | self.theme.fg[2] as u32;
            let sel_rgb = ((self.theme.selection[0] as u32) << 16)
                | ((self.theme.selection[1] as u32) << 8)
                | self.theme.selection[2] as u32;
            let cur_rgb = ((self.theme.cursor[0] as u32) << 16)
                | ((self.theme.cursor[1] as u32) << 8)
                | self.theme.cursor[2] as u32;
            let row = footer_cells(f, cols, fg_rgb, sel_rgb, cur_rgb);
            let last = (total_rows - 1) * cols;
            for (i, cell) in row.iter().enumerate() {
                if last + i < cells.len() {
                    cells[last + i] = *cell;
                }
            }
        }
        gpu.set_selection(
            bounds.map(|(r0, c0, r1, c1)| {
                (r0.saturating_sub(shift), c0, r1.saturating_sub(shift), c1)
            }),
        );
        let blink_visible = !self.settings.cursor.blink || self.blink_on;
        gpu.set_cursor(
            if cvis && scroll_view == 0 && blink_visible && footer.is_none() {
                Some((crow + shift, ccol))
            } else {
                None
            },
        );
        // Visual bell: mix the bell colour into the background while it lasts.
        let mut theme = self.theme;
        if let Some(until) = self.bell_until {
            if Instant::now() < until {
                let bell_colour =
                    config::parse_color(&self.settings.bell.color).unwrap_or([255, 255, 255]);
                theme.bg = flash_bg(theme.bg, bell_colour);
            }
        }
        gpu.render_to_view(
            &view,
            config.width,
            config.height,
            &cells,
            cols,
            total_rows,
            theme,
        );
        if let Some(gpu) = self.gpu.as_ref() {
            gpu.queue().present(frame);
        }
    }
}

impl ApplicationHandler<UserEvent> for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }
        let attrs = Window::default_attributes()
            .with_title("littera")
            .with_inner_size(winit::dpi::LogicalSize::new(900.0, 560.0));
        let Ok(window) = event_loop.create_window(attrs) else {
            event_loop.exit();
            return;
        };
        if let Some(icon) = crate::icon::window_icon() {
            window.set_window_icon(Some(icon));
        }
        let window = Arc::new(window);

        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
        let Ok(surface) = instance.create_surface(window.clone()) else {
            event_loop.exit();
            return;
        };
        let Ok(adapter) =
            pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
                compatible_surface: Some(&surface),
                ..Default::default()
            }))
        else {
            eprintln!("no wgpu adapter for this window");
            event_loop.exit();
            return;
        };
        let Ok((device, queue)) =
            pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
                label: Some("littera-frontend-window"),
                ..Default::default()
            }))
        else {
            event_loop.exit();
            return;
        };

        let size = window.inner_size();
        let caps = surface.get_capabilities(&adapter);
        // Prefer an sRGB target: the renderer converts colors to linear light
        // for it, which matches the rust build's output on every backend.
        let format = caps
            .formats
            .iter()
            .copied()
            .find(|f| {
                matches!(
                    f,
                    wgpu::TextureFormat::Bgra8UnormSrgb | wgpu::TextureFormat::Rgba8UnormSrgb
                )
            })
            .unwrap_or(caps.formats[0]);
        let Some(mut surface_config) =
            surface.get_default_config(&adapter, size.width.max(1), size.height.max(1))
        else {
            eprintln!("the surface has no usable configuration");
            event_loop.exit();
            return;
        };
        surface_config.format = format;
        surface_config.present_mode = wgpu::PresentMode::Fifo;
        surface.configure(&device, &surface_config);

        let Some(gpu) = GpuRenderer::from_device(
            device,
            queue,
            self.settings.font.requested_family(),
            self.settings.font.size,
            window.scale_factor() as f32,
            format,
        ) else {
            event_loop.exit();
            return;
        };
        let (cell_w, cell_h) = gpu.cell_size();
        let scale = window.scale_factor() as f32;
        let mut gpu = gpu;
        gpu.set_padding(
            self.settings.window.padding_x * scale,
            self.settings.window.padding_y * scale,
        );
        gpu.set_cursor_style(cursor_style_from(&self.settings.cursor.style));
        let cols = ((size.width as f32 - 2.0 * self.settings.window.padding_x * scale).max(cell_w)
            / cell_w)
            .floor() as usize;
        let cols = cols.max(8);
        let rows = ((size.height as f32 - 2.0 * self.settings.window.padding_y * scale).max(cell_h)
            / cell_h)
            .floor() as usize;
        let rows = rows.max(2);

        self.window = Some(window.clone());
        self.surface = Some(surface);
        self.config = Some(surface_config);
        self.gpu = Some(gpu);
        self._runtime = Some(Runtime::enter());

        match self.spawn_tab(cols, rows) {
            Some(tab) => self.tabs.push(tab),
            None => {
                eprintln!("cannot spawn {}", self.shell);
                event_loop.exit();
                return;
            }
        }
    }

    fn user_event(&mut self, _event_loop: &ActiveEventLoop, event: UserEvent) {
        match event {
            UserEvent::Output { tab, bytes } => {
                let mut touched_active = false;
                let mut rang = false;
                let mut notification: Option<String> = None;
                if let Some(slot) = self.tabs.iter_mut().find(|t| t.id == tab) {
                    slot.term.feed(&bytes);
                    // Keep the tab label in sync with the title the shell set.
                    let reported = slot.term.title();
                    if !reported.is_empty() && !slot.manual_title {
                        slot.title = reported;
                    }
                    let bells = slot.term.bell();
                    if bells != slot.bell_seen {
                        slot.bell_seen = bells;
                        rang = true;
                    }
                    let note = slot.term.take_notify();
                    if !note.is_empty() {
                        notification = Some(note);
                    }
                    touched_active =
                        slot.id == self.tabs.get(self.active).map(|t| t.id).unwrap_or(0);
                }
                if rang {
                    self.ring_bell();
                }
                if let Some(note) = notification {
                    self.show_notification(&note);
                }
                if touched_active {
                    self.sync_window_title();
                    self.sync_clipboard();
                } else if let Some(window) = self.window.as_ref() {
                    window.request_redraw();
                }
                if let Some(window) = self.window.as_ref() {
                    window.request_redraw();
                }
            }
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        let now = Instant::now();
        // Hot reload: look at the config file at most every 500 ms.
        if self.config_path.is_some()
            && now.duration_since(self.last_config_check) >= Duration::from_millis(500)
        {
            self.last_config_check = now;
            self.check_config();
        }
        if self.tabs.is_empty() {
            event_loop.set_control_flow(winit::event_loop::ControlFlow::Wait);
            return;
        }
        let mut next: Option<Instant> = None;
        if self.settings.cursor.blink {
            let deadline = self.blink_next.unwrap_or(now + Duration::from_millis(500));
            if now >= deadline {
                self.blink_on = !self.blink_on;
                let tick = now + Duration::from_millis(500);
                self.blink_next = Some(tick);
                if let Some(window) = self.window.as_ref() {
                    window.request_redraw();
                }
                next = Some(tick);
            } else {
                next = Some(deadline);
            }
        }
        if self.config_path.is_some() {
            let check = self.last_config_check + Duration::from_millis(500);
            next = Some(next.map_or(check, |n| n.min(check)));
        }
        if let Some(until) = self.bell_until {
            if now >= until {
                self.bell_until = None;
                if let Some(window) = self.window.as_ref() {
                    window.request_redraw();
                }
            } else {
                next = Some(next.map_or(until, |n| n.min(until)));
            }
        }
        if let Some(until) = self.notify_until {
            if now >= until {
                self.notify_until = None;
                self.notify_text = None;
                if let Some(window) = self.window.as_ref() {
                    window.request_redraw();
                }
            } else {
                next = Some(next.map_or(until, |n| n.min(until)));
            }
        }
        match next {
            Some(t) => event_loop.set_control_flow(winit::event_loop::ControlFlow::WaitUntil(t)),
            None => event_loop.set_control_flow(winit::event_loop::ControlFlow::Wait),
        }
    }

    fn window_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        _window_id: WindowId,
        event: WindowEvent,
    ) {
        match event {
            WindowEvent::CloseRequested => self.request_quit(event_loop),
            WindowEvent::Resized(size) => {
                self.resize_surface(size.width, size.height);
                self.sync_grid_size();
                if let Some(window) = self.window.as_ref() {
                    window.request_redraw();
                }
            }
            WindowEvent::MouseWheel { delta, .. } => {
                // Wheel reports go to the program when mouse reporting is on.
                if self.mouse_state().0 != 0 {
                    let up = match delta {
                        winit::event::MouseScrollDelta::LineDelta(_, y) => y > 0.0,
                        winit::event::MouseScrollDelta::PixelDelta(p) => p.y > 0.0,
                    };
                    self.report_mouse(if up { 64 } else { 65 }, false);
                    return;
                }
                let mult = self.settings.mouse.scroll_multiplier.max(1) as f32;
                let lines = match delta {
                    winit::event::MouseScrollDelta::LineDelta(_, y) => (y * mult).round() as i64,
                    winit::event::MouseScrollDelta::PixelDelta(p) => (p.y / 20.0).round() as i64,
                };
                if lines != 0 {
                    if let Some(tab) = self.active_tab_mut() {
                        tab.term.scroll(lines);
                    }
                    if let Some(window) = self.window.as_ref() {
                        window.request_redraw();
                    }
                }
            }
            WindowEvent::MouseInput { state, button, .. } => {
                // Ctrl/Cmd + click follows an OSC 8 hyperlink.
                if button == winit::event::MouseButton::Left
                    && state == ElementState::Pressed
                    && (self.mods.super_key() || self.mods.control_key())
                {
                    if let Some(uri) = self.hovered_link.clone() {
                        if link_allowed(&uri) {
                            open_url(&uri);
                        }
                        return;
                    }
                }
                // Programs that asked for mouse reporting get the click first.
                let code = match button {
                    winit::event::MouseButton::Left => Some(0u8),
                    winit::event::MouseButton::Middle => Some(1),
                    winit::event::MouseButton::Right => Some(2),
                    _ => None,
                };
                if let Some(code) = code {
                    let release = state == ElementState::Released;
                    if self.report_mouse(code, release) {
                        self.held_button = if release { None } else { Some(code) };
                        return;
                    }
                }
                if state == ElementState::Pressed {
                    match button {
                        winit::event::MouseButton::Middle => {
                            self.paste_clipboard();
                            return;
                        }
                        winit::event::MouseButton::Right => {
                            // Right click copies a live selection, else pastes.
                            if self.selection.is_some() {
                                self.copy_selection();
                            } else {
                                self.paste_clipboard();
                            }
                            return;
                        }
                        _ => {}
                    }
                }
                if button == winit::event::MouseButton::Left {
                    match state {
                        ElementState::Pressed => {
                            let (x, y) = self.cursor_pos;
                            let on_bar = self.cell_at(x, y).filter(|(row, col)| {
                                self.tabs.len() > 1
                                    && *row == 0
                                    && tab_bar_hit(
                                        self.active_tab().map(|t| t.term.cols()).unwrap_or(0),
                                        self.tabs.len(),
                                        *col,
                                        0,
                                    )
                                    .is_some()
                            });
                            if let Some((_, col)) = on_bar {
                                let cols = self.active_tab().map(|t| t.term.cols()).unwrap_or(0);
                                if let Some((index, close)) =
                                    tab_bar_hit(cols, self.tabs.len(), col, 0)
                                {
                                    if close {
                                        self.close_tab(index, event_loop);
                                    } else {
                                        self.active = index;
                                        self.selection = None;
                                        self.window_title.clear();
                                        self.sync_window_title();
                                    }
                                }
                            } else if let Some(cell) = self.cell_at(x, y) {
                                // Count rapid clicks on the same cell: 1 drag,
                                // 2 word, 3 line, like the rust build.
                                let now = Instant::now();
                                let count = match self.click_info {
                                    Some((t, p, c))
                                        if now.duration_since(t) < Duration::from_millis(350)
                                            && p == cell =>
                                    {
                                        (c % 3) + 1
                                    }
                                    _ => 1,
                                };
                                self.click_info = Some((now, cell, count));
                                match count {
                                    1 => {
                                        self.selection = Some((cell, cell));
                                        self.dragging = true;
                                    }
                                    2 => {
                                        self.dragging = false;
                                        self.selection = self.word_selection_at(cell);
                                        if self.settings.selection.save_to_clipboard {
                                            self.copy_selection();
                                        }
                                    }
                                    _ => {
                                        self.dragging = false;
                                        self.selection = self.line_selection_at(cell);
                                        if self.settings.selection.save_to_clipboard {
                                            self.copy_selection();
                                        }
                                    }
                                }
                            }
                        }
                        ElementState::Released => {
                            self.dragging = false;
                            if self.settings.selection.save_to_clipboard && self.selection.is_some()
                            {
                                self.copy_selection();
                            }
                        }
                    }
                    if let Some(window) = self.window.as_ref() {
                        window.request_redraw();
                    }
                }
            }
            WindowEvent::CursorMoved { position, .. } => {
                self.cursor_pos = (position.x, position.y);
                self.sync_hover_link();
                let (mode, _) = self.mouse_state();
                if mode == 1002 || mode == 1003 {
                    if let Some(button) = self.held_button {
                        // Motion is reported as button + 32.
                        self.report_mouse(32 + button, false);
                    }
                }
                if self.dragging {
                    if let (Some(cell), Some((anchor, _))) =
                        (self.cell_at(position.x, position.y), self.selection)
                    {
                        self.selection = Some((anchor, cell));
                        if let Some(window) = self.window.as_ref() {
                            window.request_redraw();
                        }
                    }
                }
            }
            WindowEvent::ModifiersChanged(m) => self.mods = m.state(),
            WindowEvent::RedrawRequested => self.redraw(),
            WindowEvent::KeyboardInput {
                event: key_event, ..
            } => {
                if self.handle_paste_confirm(&key_event) {
                    return;
                }
                if self.handle_vi_key(&key_event) {
                    return;
                }
                if self.handle_hint_key(&key_event) {
                    return;
                }
                if self.handle_search_key(&key_event) {
                    return;
                }
                if self.handle_rename_key(&key_event) {
                    return;
                }
                let pressed = key_event.state == ElementState::Pressed;
                if pressed && self.handle_clipboard_key(&key_event) {
                    return;
                }
                if pressed {
                    if let Some(action) = tab_shortcut(&key_event.logical_key, self.mods) {
                        match action {
                            TabAction::New => self.new_tab(),
                            TabAction::Close => {
                                self.close_tab(self.active, event_loop);
                                if self.tabs.is_empty() {
                                    return;
                                }
                            }
                            TabAction::Next => self.switch_tab(1),
                            TabAction::Prev => self.switch_tab(-1),
                            TabAction::Quit => {
                                self.request_quit(event_loop);
                                return;
                            }
                            TabAction::Rename => self.open_rename(),
                            TabAction::Hints => self.open_hints(),
                            TabAction::ToggleVi => {
                                if self.vi.is_some() {
                                    self.exit_vi();
                                } else {
                                    self.enter_vi();
                                }
                            }
                            TabAction::SearchForward => self.open_search(true),
                            TabAction::SearchBackward => self.open_search(false),
                            TabAction::MoveLeft => self.move_tab(-1),
                            TabAction::MoveRight => self.move_tab(1),
                            TabAction::ZoomIn => self.zoom(1.0),
                            TabAction::ZoomOut => self.zoom(-1.0),
                            TabAction::ZoomReset => self.zoom(0.0),
                            TabAction::ScrollPageUp => {
                                let rows = self.page_rows();
                                self.scroll_active(rows);
                            }
                            TabAction::ScrollPageDown => {
                                let rows = self.page_rows();
                                self.scroll_active(-rows);
                            }
                            TabAction::ScrollHalfUp => {
                                let half = (self.page_rows() / 2).max(1);
                                self.scroll_active(half);
                            }
                            TabAction::ScrollHalfDown => {
                                let half = (self.page_rows() / 2).max(1);
                                self.scroll_active(-half);
                            }
                            TabAction::ScrollTop => self.scroll_active(1_000_000),
                            TabAction::ScrollBottom => self.scroll_active(-1_000_000),
                            TabAction::ClearHistory => {
                                let limit = self.settings.scrollback;
                                if let Some(tab) = self.active_tab_mut() {
                                    tab.term.set_scrollback(0);
                                    tab.term.set_scrollback(limit);
                                }
                                if let Some(window) = self.window.as_ref() {
                                    window.request_redraw();
                                }
                            }
                            TabAction::ToggleFullscreen => {
                                if let Some(window) = self.window.as_ref() {
                                    let next = if window.fullscreen().is_some() {
                                        None
                                    } else {
                                        Some(winit::window::Fullscreen::Borderless(None))
                                    };
                                    window.set_fullscreen(next);
                                }
                            }
                        }
                        if let Some(window) = self.window.as_ref() {
                            window.request_redraw();
                        }
                        return;
                    }
                }
                if let Some(bytes) = encode_key(
                    &key_event.logical_key,
                    key_event.text.as_deref(),
                    pressed,
                    self.mods,
                ) {
                    if let Some(tab) = self.active_tab() {
                        tab.pty.write(&bytes);
                    }
                    // Keep the cursor solid right after typing.
                    self.blink_on = true;
                    self.blink_next = None;
                }
            }
            _ => {}
        }
    }
}

/// Open a window running the given shell on top of the blood core.
pub fn run(shell: &str) -> std::io::Result<()> {
    let event_loop = EventLoop::<UserEvent>::with_user_event()
        .build()
        .map_err(|e| std::io::Error::other(e.to_string()))?;
    let proxy = event_loop.create_proxy();
    let (cfg, warnings) = config::load_default();
    for warning in &warnings {
        eprintln!("{warning}");
    }
    let theme = Theme::from_config(&cfg.theme);
    let cfg_font_size = cfg.font.size;
    let shell = if shell.is_empty() {
        cfg.shell
            .clone()
            .or_else(|| std::env::var("SHELL").ok())
            .unwrap_or_else(|| "/bin/sh".to_string())
    } else {
        shell.to_string()
    };
    let mut app = App {
        shell,
        settings: cfg,
        theme,
        proxy,
        window: None,
        surface: None,
        config: None,
        gpu: None,
        tabs: Vec::new(),
        active: 0,
        next_tab_id: 1,
        _runtime: None,
        mods: ModifiersState::empty(),
        window_title: String::new(),
        clipboard: arboard::Clipboard::new().ok(),
        selection: None,
        dragging: false,
        cursor_pos: (0.0, 0.0),
        rename: None,
        pending_exit: None,
        held_button: None,
        font_size: cfg_font_size,
        search: None,
        search_forward: true,
        search_match: None,
        click_info: None,
        hints: None,
        vi: None,
        bell_until: None,
        last_bell_cmd: None,
        notify_until: None,
        notify_text: None,
        pending_paste: None,
        config_path: config::default_path(),
        config_mtime: None,
        last_config_check: Instant::now(),
        hovered_link: None,
        blink_on: true,
        blink_next: None,
    };
    event_loop
        .run_app(&mut app)
        .map_err(|e| std::io::Error::other(e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(s: &str) -> Key {
        Key::Character(s.into())
    }

    #[test]
    fn encodes_plain_text_and_named_keys() {
        let none = ModifiersState::empty();
        assert_eq!(
            encode_key(&key("a"), Some("a"), true, none),
            Some(b"a".to_vec())
        );
        assert_eq!(
            encode_key(&Key::Named(NamedKey::Enter), None, true, none),
            Some(b"\r".to_vec())
        );
        assert_eq!(
            encode_key(&Key::Named(NamedKey::ArrowUp), None, true, none),
            Some(b"\x1b[A".to_vec())
        );
        assert_eq!(
            encode_key(&Key::Named(NamedKey::Backspace), None, true, none),
            Some(vec![0x7f])
        );
    }

    #[test]
    fn ctrl_letters_become_control_bytes() {
        let ctrl = ModifiersState::CONTROL;
        assert_eq!(encode_key(&key("c"), None, true, ctrl), Some(vec![0x03]));
        assert_eq!(encode_key(&key("d"), None, true, ctrl), Some(vec![0x04]));
    }

    #[test]
    fn only_web_and_mail_schemes_open() {
        assert!(link_allowed("https://softgrama.com"));
        assert!(link_allowed("http://localhost:8080/x"));
        assert!(link_allowed("mailto:rafael@softgrama.com"));
        assert!(!link_allowed("file:///etc/passwd"));
        assert!(!link_allowed("javascript:alert(1)"));
        assert!(!link_allowed("  "));
    }

    #[test]
    fn base64_encode_matches_the_standard_alphabet() {
        assert_eq!(base64_encode(b""), "");
        assert_eq!(base64_encode(b"f"), "Zg==");
        assert_eq!(base64_encode(b"fo"), "Zm8=");
        assert_eq!(base64_encode(b"foo"), "Zm9v");
        assert_eq!(base64_encode(b"hi"), "aGk=");
        assert_eq!(base64_encode(b"hello world"), "aGVsbG8gd29ybGQ=");
        assert_eq!(base64_encode(&[0xff, 0x00, 0xab]), "/wCr");
    }

    #[test]
    fn osc52_policy_gates_reads_and_writes() {
        assert!(osc52_write_allowed("only_copy"));
        assert!(!osc52_write_allowed("disabled"));
        assert!(osc52_write_allowed("copy_paste"));
        assert!(!osc52_read_allowed("only_copy"));
        assert!(!osc52_read_allowed("disabled"));
        assert!(osc52_read_allowed("copy_paste"));
    }

    #[test]
    fn mouse_reports_use_sgr_when_requested() {
        // Left press at row 2, column 4 (zero based -> 1 based 3;5).
        assert_eq!(encode_mouse(0, 4, 2, false, true), b"\x1b[<0;5;3M");
        assert_eq!(encode_mouse(0, 4, 2, true, true), b"\x1b[<0;5;3m");
        // Wheel up and down.
        assert_eq!(encode_mouse(64, 0, 0, false, true), b"\x1b[<64;1;1M");
        assert_eq!(encode_mouse(65, 0, 0, false, true), b"\x1b[<65;1;1M");
        // Right button.
        assert_eq!(encode_mouse(2, 9, 9, false, true), b"\x1b[<2;10;10M");
        // Motion carries +32.
        assert_eq!(encode_mouse(32, 1, 1, false, true), b"\x1b[<32;2;2M");
    }

    #[test]
    fn mouse_reports_fall_back_to_x10_bytes() {
        // Left press at 1;1 -> ESC [ M 32 33 33.
        assert_eq!(
            encode_mouse(0, 0, 0, false, false),
            vec![0x1b, b'[', b'M', 32, 33, 33]
        );
        // Release is button code 3.
        assert_eq!(
            encode_mouse(0, 0, 0, true, false),
            vec![0x1b, b'[', b'M', 35, 33, 33]
        );
        // Coordinates clamp so the legacy byte stays representable (32 + 223).
        let far = encode_mouse(0, 500, 500, false, false);
        assert_eq!(far[4], 255);
        assert_eq!(far[5], 255);
    }

    #[test]
    fn osc8_hyperlink_from_a_real_program_reaches_the_grid() {
        if cfg!(windows) {
            return;
        }
        let _rt = Runtime::enter();
        let mut pty = match Pty::spawn_with_args(
            "/bin/sh",
            &[
                "-c",
                "printf '\\033]8;;https://softgrama.com\\033\\\\click\\033]8;;\\033\\\\'",
            ],
            30,
            4,
        ) {
            Ok(p) => p,
            Err(_) => return,
        };
        let rx = pty.take_output().unwrap();
        let mut term = Terminal::new(4, 30);
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline && term.link_at(0, 0) == 0 {
            if let Ok(chunk) = rx.recv_timeout(Duration::from_millis(200)) {
                term.feed(&chunk);
            }
        }
        let id = term.link_at(0, 0);
        assert!(id > 0, "expected a hyperlink on the first cell");
        assert_eq!(term.link(id), "https://softgrama.com");
        assert_eq!(term.render()[0].trim_end(), "click");
    }

    #[test]
    fn mouse_report_round_trips_through_a_pty() {
        if cfg!(windows) {
            return; // The shell command below assumes a Unix `sh`.
        }
        let mut pty = match Pty::spawn_with_args("/bin/sh", &["-c", "stty raw -echo; cat"], 20, 4) {
            Ok(p) => p,
            Err(_) => return,
        };
        let rx = pty.take_output().unwrap();
        // Give the shell a moment to turn echo off before sending the report.
        std::thread::sleep(Duration::from_millis(400));
        let report = encode_mouse(0, 4, 2, false, true);
        pty.write(&report);
        let mut seen = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline
            && !seen.windows(report.len()).any(|w| w == report.as_slice())
        {
            if let Ok(chunk) = rx.recv_timeout(Duration::from_millis(200)) {
                seen.extend_from_slice(&chunk);
            }
        }
        assert!(
            seen.windows(report.len()).any(|w| w == report.as_slice()),
            "expected the mouse report back, got {:?}",
            String::from_utf8_lossy(&seen)
        );
    }

    #[test]
    fn tab_shortcuts_map_by_platform() {
        let none = ModifiersState::empty();
        // macOS style.
        assert_eq!(
            tab_shortcut(&Key::Character("t".into()), ModifiersState::SUPER),
            Some(TabAction::New)
        );
        assert_eq!(
            tab_shortcut(&Key::Character("w".into()), ModifiersState::SUPER),
            Some(TabAction::Close)
        );
        // Windows/Linux style.
        assert_eq!(
            tab_shortcut(
                &Key::Character("t".into()),
                ModifiersState::CONTROL | ModifiersState::SHIFT
            ),
            Some(TabAction::New)
        );
        // Cycling.
        assert_eq!(
            tab_shortcut(&Key::Named(NamedKey::Tab), ModifiersState::CONTROL),
            Some(TabAction::Next)
        );
        assert_eq!(
            tab_shortcut(
                &Key::Named(NamedKey::Tab),
                ModifiersState::CONTROL | ModifiersState::SHIFT
            ),
            Some(TabAction::Prev)
        );
        assert_eq!(
            tab_shortcut(&Key::Named(NamedKey::PageDown), ModifiersState::CONTROL),
            Some(TabAction::Next)
        );
        // Plain typing is not a tab action.
        assert_eq!(tab_shortcut(&Key::Character("t".into()), none), None);
    }

    #[test]
    fn footer_cells_place_text_caret_and_right_label() {
        let footer = Footer {
            text: "/needle".into(),
            cursor: 7,
            right: "match".into(),
        };
        let row = footer_cells(&footer, 20, 0xdddddd, 0x3a4a6a, 0xffffff);
        assert_eq!(row.len(), 20);
        let text: String = row
            .iter()
            .map(|c| char::from_u32(c.ch).unwrap_or(' '))
            .collect();
        assert!(text.starts_with("/needle"));
        assert!(text.ends_with("match"));
        // Every cell uses the selection background.
        assert!(row.iter().all(|c| c.bg == 0x3a4a6a || c.bg == 0xffffff));
        // The caret sits at the cursor column with the caret colour.
        assert_eq!(row[7].bg, 0xffffff);
        assert_eq!(row[6].bg, 0x3a4a6a);
    }

    #[test]
    fn footer_cells_clip_when_the_text_is_too_long() {
        let footer = Footer {
            text: "0123456789abcdefghij".into(),
            cursor: 99,
            right: "R".into(),
        };
        let row = footer_cells(&footer, 10, 1, 2, 3);
        assert_eq!(row.len(), 10);
        // No caret cell because the cursor is off screen.
        assert!(row.iter().all(|c| c.bg == 2));
    }

    #[test]
    fn search_footer_shows_direction_and_match_state() {
        let f = search_footer("abc", true, true);
        assert_eq!(f.text, "/abc");
        assert_eq!(f.right, "match");
        assert_eq!(f.cursor, 4);
        let back = search_footer("abc", false, false);
        assert_eq!(back.text, "?abc");
        assert_eq!(back.right, "no match");
        let empty = search_footer("", true, false);
        assert_eq!(empty.right, "");
    }

    #[test]
    fn paste_sanitising_drops_control_characters() {
        // ESC and BEL are dropped, tabs and newlines survive.
        assert_eq!(sanitize_paste("a\x1bb\x07c\nd\te"), "abc\nd\te");
        assert_eq!(sanitize_paste("\x7f\u{9b}ok"), "ok");
        assert_eq!(sanitize_paste(""), "");
    }

    #[test]
    fn multiline_paste_needs_confirmation() {
        assert!(!paste_needs_confirm("one line"));
        assert!(!paste_needs_confirm("one line\n"));
        assert!(!paste_needs_confirm("one line\n\n"));
        assert!(paste_needs_confirm("two\nlines"));
        assert!(paste_needs_confirm("two\rlines"));
    }

    #[test]
    fn bell_flash_mixes_colour_into_the_background() {
        // 35% of white over black is roughly 89.
        assert_eq!(flash_bg([0, 0, 0], [255, 255, 255]), [89, 89, 89]);
        // Same colour twice stays put.
        assert_eq!(flash_bg([20, 20, 22], [20, 20, 22]), [20, 20, 22]);
    }

    #[test]
    fn vi_word_motions_follow_char_classes() {
        let lines: Vec<String> = ["foo bar-baz qux", "second line"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        // w jumps to the start of the next word.
        assert_eq!(move_word_next(&lines, (0, 0)), (0, 4));
        // Punctuation forms its own class: from "bar" the next stop is '-'.
        assert_eq!(move_word_next(&lines, (0, 4)), (0, 7));
        assert_eq!(move_word_next(&lines, (0, 7)), (0, 8));
        assert_eq!(move_word_next(&lines, (0, 12)), (1, 0));
        // b goes back to the previous word start.
        assert_eq!(move_word_back(&lines, (0, 12)), (0, 8));
        assert_eq!(move_word_back(&lines, (1, 0)), (0, 12));
        // e reaches the end of the word.
        assert_eq!(move_word_end(&lines, (0, 0)), (0, 2));
        assert_eq!(move_word_end(&lines, (0, 4)), (0, 6));
    }

    #[test]
    fn vi_line_extents_skip_blanks() {
        assert_eq!(first_non_blank("   indented"), 3);
        assert_eq!(first_non_blank("none"), 0);
        assert_eq!(last_non_blank("hello   "), 4);
        assert_eq!(last_non_blank("   "), 0);
    }

    #[test]
    fn vi_selection_text_joins_lines() {
        let lines: Vec<String> = ["alpha beta", "gamma", "delta"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert_eq!(selection_text(&lines, (0, 6), (0, 9)), "beta");
        assert_eq!(selection_text(&lines, (0, 6), (1, 4)), "beta\ngamma");
        // Reversed anchors normalise.
        assert_eq!(selection_text(&lines, (1, 0), (0, 0)), "alpha beta\ng");
        // Whole lines trim the right side.
        assert_eq!(lines_text(&lines, 0, 2), "alpha beta\ngamma\ndelta");
    }

    #[test]
    fn vi_shortcut_maps_to_toggle() {
        let ctrl_shift = ModifiersState::CONTROL | ModifiersState::SHIFT;
        assert_eq!(
            tab_shortcut(&Key::Named(NamedKey::Space), ctrl_shift),
            Some(TabAction::ToggleVi)
        );
    }

    #[test]
    fn hints_scan_urls_and_paths_with_labels() {
        let lines: Vec<String> = [
            "see https://softgrama.com/docs for info",
            "open /tmp/littera.log, or ~/notes.txt",
            "plain words only here",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let hints = scan_hints(&lines, "abcdefghijklmnopqrstuvwxyz", 26);
        assert_eq!(hints.len(), 3);
        assert_eq!(hints[0].label, 'a');
        assert_eq!(hints[0].text, "https://softgrama.com/docs");
        assert_eq!(hints[0].row, 0);
        assert_eq!(hints[0].start, 4);
        // The comma after the log path is trimmed.
        assert_eq!(hints[1].text, "/tmp/littera.log");
        assert_eq!(hints[1].label, 'b');
        assert_eq!(hints[2].text, "~/notes.txt");
        assert_eq!(hints[2].row, 1);
    }

    #[test]
    fn hints_drop_wrapping_punctuation() {
        let lines = vec!["(https://a.test/x) and \"mailto:a@b.c\"".to_string()];
        let hints = scan_hints(&lines, "abc", 26);
        assert_eq!(hints.len(), 2);
        assert_eq!(hints[0].text, "https://a.test/x");
        assert_eq!(hints[1].text, "mailto:a@b.c");
    }

    #[test]
    fn hints_respect_the_label_alphabet_length() {
        let lines = vec!["/a /b /c /d".to_string()];
        let hints = scan_hints(&lines, "abc", 26);
        assert_eq!(hints.len(), 4);
        // Labels repeat when there are more hints than letters.
        assert_eq!(hints[3].label, 'a');
        assert!(classify_hint("/etc/hosts") == Some("path"));
        assert!(classify_hint("https://x") == Some("url"));
        assert!(classify_hint("word") == None);
    }

    #[test]
    fn hints_shortcut_maps_to_hints() {
        let ctrl_shift = ModifiersState::CONTROL | ModifiersState::SHIFT;
        assert_eq!(
            tab_shortcut(&Key::Character("o".into()), ctrl_shift),
            Some(TabAction::Hints)
        );
    }

    #[test]
    fn word_range_selects_paths_and_stops_at_separators() {
        let esc = ",|`\"' ()[]{}<>\t";
        // A path is one word: '/' and '.' are not separators.
        assert_eq!(word_range("echo /tmp/file.txt", 7, esc), Some((5, 17)));
        // Parentheses and commas split words.
        assert_eq!(word_range("foo(bar, baz)", 4, esc), Some((4, 6)));
        assert_eq!(word_range("foo(bar, baz)", 11, esc), Some((9, 11)));
        // Clicking a separator selects nothing.
        assert_eq!(word_range("foo(bar", 3, esc), None);
        // Empty line and out-of-range columns are safe.
        assert_eq!(word_range("", 0, esc), None);
        assert_eq!(word_range("abc", 99, esc), Some((0, 2)));
    }

    #[test]
    fn word_range_counts_columns_in_chars() {
        let esc = " ";
        // "ñ" is one char (two bytes) but one column.
        assert_eq!(word_range("ñandu beta", 2, esc), Some((0, 4)));
        assert_eq!(word_range("ñandu beta", 7, esc), Some((6, 9)));
    }

    #[test]
    fn line_range_covers_up_to_the_last_visible_char() {
        assert_eq!(line_range("hello world   "), Some((0, 10)));
        assert_eq!(line_range("   "), None);
        assert_eq!(line_range(""), None);
    }

    #[test]
    fn search_finds_forward_and_backward_with_wrap() {
        let lines: Vec<String> = ["alpha", "beta", "alpha"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        // Forward from the middle of the last line wraps to line 0.
        assert_eq!(find_in_lines(&lines, "alpha", (2, 1), true), Some((0, 0)));
        // Starting exactly on a match finds it.
        assert_eq!(find_in_lines(&lines, "alpha", (2, 0), true), Some((2, 0)));
        // Backward from the top wraps to the last match.
        assert_eq!(find_in_lines(&lines, "alpha", (0, 0), false), Some((2, 0)));
        // Backward from line 2 finds the first line.
        assert_eq!(find_in_lines(&lines, "alpha", (2, 0), false), Some((0, 0)));
        // Nothing found returns None instead of looping forever.
        assert_eq!(find_in_lines(&lines, "zzz", (0, 0), true), None);
        assert_eq!(find_in_lines(&lines, "", (0, 0), true), None);
    }

    #[test]
    fn search_is_case_insensitive_and_counts_chars() {
        let lines = vec!["ñandu BETA gamma".to_string()];
        // "BETA" starts after 6 chars ("ñandu ").
        assert_eq!(find_in_lines(&lines, "beta", (0, 0), true), Some((0, 6)));
        assert_eq!(find_in_lines(&lines, "BETA", (0, 0), true), Some((0, 6)));
    }

    #[test]
    fn search_shortcuts_map_like_the_rust_build() {
        let ctrl_shift = ModifiersState::CONTROL | ModifiersState::SHIFT;
        assert_eq!(
            tab_shortcut(&Key::Character("f".into()), ctrl_shift),
            Some(TabAction::SearchForward)
        );
        assert_eq!(
            tab_shortcut(&Key::Character("f".into()), ModifiersState::SUPER),
            Some(TabAction::SearchForward)
        );
        assert_eq!(
            tab_shortcut(&Key::Character("b".into()), ctrl_shift),
            Some(TabAction::SearchBackward)
        );
    }

    #[test]
    fn zoom_and_scroll_shortcuts_follow_the_rust_bindings() {
        let ctrl = ModifiersState::CONTROL;
        let ctrl_shift = ModifiersState::CONTROL | ModifiersState::SHIFT;
        let shift = ModifiersState::SHIFT;
        assert_eq!(
            tab_shortcut(&Key::Character("=".into()), ctrl),
            Some(TabAction::ZoomIn)
        );
        assert_eq!(
            tab_shortcut(&Key::Character("+".into()), ctrl),
            Some(TabAction::ZoomIn)
        );
        assert_eq!(
            tab_shortcut(&Key::Character("=".into()), ModifiersState::SUPER),
            Some(TabAction::ZoomIn)
        );
        assert_eq!(
            tab_shortcut(&Key::Character("-".into()), ctrl),
            Some(TabAction::ZoomOut)
        );
        assert_eq!(
            tab_shortcut(&Key::Character("0".into()), ctrl),
            Some(TabAction::ZoomReset)
        );
        assert_eq!(
            tab_shortcut(&Key::Named(NamedKey::PageUp), shift),
            Some(TabAction::ScrollPageUp)
        );
        assert_eq!(
            tab_shortcut(&Key::Named(NamedKey::PageDown), shift),
            Some(TabAction::ScrollPageDown)
        );
        assert_eq!(
            tab_shortcut(&Key::Named(NamedKey::PageUp), ctrl_shift),
            Some(TabAction::ScrollHalfUp)
        );
        assert_eq!(
            tab_shortcut(&Key::Named(NamedKey::Home), ctrl_shift),
            Some(TabAction::ScrollTop)
        );
        assert_eq!(
            tab_shortcut(&Key::Named(NamedKey::End), ctrl_shift),
            Some(TabAction::ScrollBottom)
        );
        assert_eq!(
            tab_shortcut(&Key::Character("k".into()), ctrl_shift),
            Some(TabAction::ClearHistory)
        );
        assert_eq!(
            tab_shortcut(&Key::Named(NamedKey::F11), ModifiersState::empty()),
            Some(TabAction::ToggleFullscreen)
        );
        let csa = ModifiersState::CONTROL | ModifiersState::SHIFT | ModifiersState::ALT;
        assert_eq!(
            tab_shortcut(&Key::Named(NamedKey::ArrowLeft), csa),
            Some(TabAction::MoveLeft)
        );
        assert_eq!(
            tab_shortcut(&Key::Named(NamedKey::ArrowRight), csa),
            Some(TabAction::MoveRight)
        );
    }

    #[test]
    fn tab_bar_row_highlights_the_active_tab() {
        let titles = vec!["zsh".to_string(), "vim".to_string()];
        let row = tab_bar_row(&titles, 1, 20);
        assert_eq!(row.len(), 20);
        let text: String = row
            .iter()
            .map(|c| char::from_u32(c.ch).unwrap_or(' '))
            .collect();
        assert_eq!(text, " 1 zsh   x 2 vim   x");
        // Active tab (slot 1) uses the highlight background, slot 0 the muted one.
        assert_eq!(row[0].bg, 0x1b2230);
        assert_eq!(row[10].bg, 0x2d4f6b);
        assert_eq!(row[11].bg, 0x2d4f6b);
        // Close marks live in the last column of each slot.
        assert_eq!(row[9].ch, 'x' as u32);
        assert_eq!(row[19].ch, 'x' as u32);
    }

    #[test]
    fn tab_bar_row_fills_short_bars_and_truncates_long_ones() {
        let titles = vec!["one".to_string()];
        let wide = tab_bar_row(&titles, 0, 16);
        assert_eq!(wide.len(), 16);
        assert_eq!(wide[15].ch, 'x' as u32);
        assert_eq!(wide[14].ch, ' ' as u32);

        let many: Vec<String> = (0..40).map(|i| format!("t{i}")).collect();
        let narrow = tab_bar_row(&many, 0, 10);
        assert_eq!(narrow.len(), 10);
    }

    #[test]
    fn tab_bar_layout_splits_the_row_evenly() {
        let slots = tab_bar_layout(80, 2);
        assert_eq!(slots.len(), 2);
        assert_eq!(slots[0].start, 0);
        assert_eq!(slots[0].width, 40);
        assert_eq!(slots[0].close, 39);
        assert_eq!(slots[1].start, 40);
        assert_eq!(slots[1].close, 79);
        assert!(tab_bar_layout(80, 0).is_empty());
    }

    #[test]
    fn tab_bar_hit_tells_tabs_from_closes() {
        // Two tabs on 20 columns: slots 0..10 and 10..20.
        assert_eq!(tab_bar_hit(20, 2, 3, 0), Some((0, false)));
        assert_eq!(tab_bar_hit(20, 2, 9, 0), Some((0, true)));
        assert_eq!(tab_bar_hit(20, 2, 12, 0), Some((1, false)));
        assert_eq!(tab_bar_hit(20, 2, 19, 0), Some((1, true)));
        // Any other row is not the bar.
        assert_eq!(tab_bar_hit(20, 2, 3, 1), None);
        assert_eq!(tab_bar_hit(20, 0, 3, 0), None);
    }

    #[test]
    fn releases_are_ignored() {
        assert_eq!(
            encode_key(&key("a"), Some("a"), false, ModifiersState::empty()),
            None
        );
    }
}
