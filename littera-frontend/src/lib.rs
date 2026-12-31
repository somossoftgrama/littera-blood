//! Thin Rust frontend over the Blood terminal core.
//!
//! The Blood static library owns the parser and the cell grid. This layer
//! creates a terminal through the FFI, feeds PTY bytes into it and reads a
//! flat snapshot of the visible cells to render.

pub mod config;
pub mod gpu;
pub mod icon;
pub mod pty;
pub mod render;
pub mod window;

const CELL_BYTES: usize = 16;

extern "C" {
    fn littera_vt_new(rows: u64, cols: u64) -> u64;
    // Blood exports `[u8]` as (ptr, size_t); `len` follows the slice length.
    fn littera_vt_feed(handle: u64, bytes: *const u8, bytes_len: u64, len: u64);
    // `mut [u8]` out-parameter arrives as (ptr, size_t).
    fn littera_vt_snapshot(handle: u64, out: *mut u8, out_len: u64) -> u64;
    fn littera_vt_resize(handle: u64, rows: u64, cols: u64) -> u64;
    fn littera_vt_cursor(handle: u64) -> u64;
    fn littera_vt_scroll(handle: u64, delta: i64) -> u64;
    fn littera_vt_title(handle: u64, out: *mut u8, out_len: u64) -> u64;
    fn littera_vt_cwd(handle: u64, out: *mut u8, out_len: u64) -> u64;
    fn littera_vt_clipboard(handle: u64, out: *mut u8, out_len: u64) -> u64;
    fn littera_vt_set_scrollback(handle: u64, limit: u64) -> u64;
    fn littera_vt_mouse(handle: u64) -> u64;
    fn littera_vt_clipboard_query(handle: u64) -> u64;
    fn littera_vt_link(handle: u64, id: u64, out: *mut u8, out_len: u64) -> u64;
    fn littera_vt_link_at(handle: u64, row: u64, col: u64) -> u64;
    fn littera_vt_line_count(handle: u64) -> u64;
    fn littera_vt_line_text(handle: u64, line: u64, out: *mut u8, out_len: u64) -> u64;
    fn littera_vt_reveal(handle: u64, line: u64) -> u64;
    fn littera_vt_bell(handle: u64) -> u32;
    fn littera_vt_bracketed_paste(handle: u64) -> u64;
    fn littera_vt_notify(handle: u64, out: *mut u8, out_len: u64) -> u64;
    fn littera_vt_text(
        handle: u64,
        r0: u64,
        c0: u64,
        r1: u64,
        c1: u64,
        out: *mut u8,
        out_len: u64,
    ) -> u64;
    fn littera_vt_free(handle: u64);

    // Blood embedding runtime: a foreign thread must register before calling
    // into the library, or its allocations and box handles are refused.
    fn blood_thread_enter() -> i32;
    fn blood_thread_leave();
    fn blood_last_trap_code() -> i32;
    fn blood_last_trap_msg() -> *const std::os::raw::c_char;
}

/// A Blood `@export` returns zero on an internal trap. Surface it loudly
/// instead of silently reading an empty snapshot.
fn assert_no_trap(what: &str) {
    let code = unsafe { blood_last_trap_code() };
    if code != 0 {
        let msg = unsafe {
            std::ffi::CStr::from_ptr(blood_last_trap_msg())
                .to_string_lossy()
                .into_owned()
        };
        panic!("blood trapped in {what}: code={code} msg={msg}");
    }
}

/// Registers the current thread with the Blood runtime for its lifetime.
pub struct Runtime;

impl Runtime {
    pub fn enter() -> Runtime {
        let code = unsafe { blood_thread_enter() };
        assert_eq!(code, 0, "blood_thread_enter failed with {code}");
        Runtime
    }
}

impl Drop for Runtime {
    fn drop(&mut self) {
        unsafe { blood_thread_leave() };
    }
}

/// One cell as Blood writes it: ch, fg, bg, flags, pad.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cell {
    pub ch: u32,
    pub fg: u32,
    pub bg: u32,
    pub flags: u16,
    /// OSC 8 hyperlink id (0 = none).
    pub link: u16,
}

impl Cell {
    fn from_bytes(b: &[u8]) -> Cell {
        Cell {
            ch: u32::from_le_bytes([b[0], b[1], b[2], b[3]]),
            fg: u32::from_le_bytes([b[4], b[5], b[6], b[7]]),
            bg: u32::from_le_bytes([b[8], b[9], b[10], b[11]]),
            flags: u16::from_le_bytes([b[12], b[13]]),
            link: u16::from_le_bytes([b[14], b[15]]),
        }
    }
}

pub struct Terminal {
    handle: u64,
    rows: usize,
    cols: usize,
}

impl Terminal {
    pub fn new(rows: usize, cols: usize) -> Terminal {
        let handle = unsafe { littera_vt_new(rows as u64, cols as u64) };
        assert_no_trap("littera_vt_new");
        assert!(handle != 0, "blood returned a null terminal handle");
        Terminal { handle, rows, cols }
    }

    pub fn rows(&self) -> usize {
        self.rows
    }

    pub fn cols(&self) -> usize {
        self.cols
    }

    pub fn feed(&mut self, bytes: &[u8]) {
        unsafe {
            littera_vt_feed(
                self.handle,
                bytes.as_ptr(),
                bytes.len() as u64,
                bytes.len() as u64,
            )
        };
        assert_no_trap("littera_vt_feed");
    }

    /// Resize the grid in the Blood core.
    pub fn resize(&mut self, rows: usize, cols: usize) {
        if rows == 0 || cols == 0 {
            return;
        }
        let ok = unsafe { littera_vt_resize(self.handle, rows as u64, cols as u64) };
        assert_no_trap("littera_vt_resize");
        assert_eq!(ok, 1, "blood rejected the resize");
        self.rows = rows;
        self.cols = cols;
    }

    /// Cursor position and visibility from the Blood core.
    pub fn cursor(&self) -> (usize, usize, bool) {
        let v = unsafe { littera_vt_cursor(self.handle) };
        assert_no_trap("littera_vt_cursor");
        let row = (v >> 40) as usize;
        let col = ((v >> 8) & 0xffff_ffff) as usize;
        (row, col, (v & 1) != 0)
    }

    /// Mouse reporting state from the core: (mode, sgr_encoding).
    pub fn mouse_mode(&self) -> (u16, bool) {
        let v = unsafe { littera_vt_mouse(self.handle) };
        assert_no_trap("littera_vt_mouse");
        ((v >> 8) as u16, (v & 1) != 0)
    }

    /// Change how many lines the scrollback keeps.
    pub fn set_scrollback(&mut self, lines: usize) {
        let ok = unsafe { littera_vt_set_scrollback(self.handle, lines as u64) };
        assert_no_trap("littera_vt_set_scrollback");
        assert_eq!(ok, 1, "blood rejected the scrollback limit");
    }

    /// Scroll the viewport into the scrollback; positive looks back.
    pub fn scroll(&mut self, delta: i64) -> usize {
        let v = unsafe { littera_vt_scroll(self.handle, delta) };
        assert_no_trap("littera_vt_scroll");
        v as usize
    }

    fn read_bytes(&self, f: unsafe extern "C" fn(u64, *mut u8, u64) -> u64, what: &str) -> Vec<u8> {
        let mut buf = vec![0u8; 4096];
        let n = unsafe { f(self.handle, buf.as_mut_ptr(), buf.len() as u64) } as usize;
        assert_no_trap(what);
        buf.truncate(n);
        buf
    }

    /// Window title set by the program through OSC 0/2.
    pub fn title(&self) -> String {
        let bytes = self.read_bytes(littera_vt_title, "littera_vt_title");
        String::from_utf8_lossy(&bytes).into_owned()
    }

    /// Working directory reported through OSC 7.
    pub fn cwd(&self) -> String {
        let bytes = self.read_bytes(littera_vt_cwd, "littera_vt_cwd");
        String::from_utf8_lossy(&bytes).into_owned()
    }

    /// URI of an OSC 8 hyperlink id, empty when unknown.
    pub fn link(&self, id: u16) -> String {
        if id == 0 {
            return String::new();
        }
        let mut buf = vec![0u8; 2048];
        let n =
            unsafe { littera_vt_link(self.handle, id as u64, buf.as_mut_ptr(), buf.len() as u64) }
                as usize;
        assert_no_trap("littera_vt_link");
        buf.truncate(n);
        String::from_utf8_lossy(&buf).into_owned()
    }

    /// How many BEL bytes the program has sent so far.
    pub fn bell(&self) -> u32 {
        let n = unsafe { littera_vt_bell(self.handle) };
        assert_no_trap("littera_vt_bell");
        n
    }

    /// True when the program enabled bracketed paste (`?2004h`).
    pub fn bracketed_paste(&self) -> bool {
        let on = unsafe { littera_vt_bracketed_paste(self.handle) };
        assert_no_trap("littera_vt_bracketed_paste");
        on == 1
    }

    /// Pending OSC 9/777 notification text, cleared after reading.
    pub fn take_notify(&self) -> String {
        let bytes = self.read_bytes(littera_vt_notify, "littera_vt_notify");
        String::from_utf8_lossy(&bytes).into_owned()
    }

    /// Lines addressable for search: scrollback first, then the visible rows.
    pub fn line_count(&self) -> usize {
        let n = unsafe { littera_vt_line_count(self.handle) };
        assert_no_trap("littera_vt_line_count");
        n as usize
    }

    /// Text of one line in the history-plus-screen space.
    pub fn line_text(&self, line: usize) -> String {
        let mut buf = vec![0u8; 4096];
        let n = unsafe {
            littera_vt_line_text(self.handle, line as u64, buf.as_mut_ptr(), buf.len() as u64)
        } as usize;
        assert_no_trap("littera_vt_line_text");
        buf.truncate(n);
        String::from_utf8_lossy(&buf).into_owned()
    }

    /// Scroll so that `line` is visible; returns the resulting view offset.
    pub fn reveal(&self, line: usize) -> usize {
        let v = unsafe { littera_vt_reveal(self.handle, line as u64) };
        assert_no_trap("littera_vt_reveal");
        v as usize
    }

    /// Hyperlink id at a cell, 0 when the cell has none.
    pub fn link_at(&self, row: usize, col: usize) -> u16 {
        let id = unsafe { littera_vt_link_at(self.handle, row as u64, col as u64) };
        assert_no_trap("littera_vt_link_at");
        id as u16
    }

    /// True when the program asked for the clipboard (OSC 52 query).
    pub fn take_clipboard_query(&self) -> bool {
        let asked = unsafe { littera_vt_clipboard_query(self.handle) };
        assert_no_trap("littera_vt_clipboard_query");
        asked == 1
    }

    /// Clipboard payload queued by OSC 52, cleared after reading.
    pub fn take_clipboard(&self) -> Vec<u8> {
        self.read_bytes(littera_vt_clipboard, "littera_vt_clipboard")
    }

    /// Text between two grid positions (inclusive), rows joined by LF.
    pub fn text_range(&self, r0: usize, c0: usize, r1: usize, c1: usize) -> String {
        let mut buf = vec![0u8; 64 * 1024];
        let n = unsafe {
            littera_vt_text(
                self.handle,
                r0 as u64,
                c0 as u64,
                r1 as u64,
                c1 as u64,
                buf.as_mut_ptr(),
                buf.len() as u64,
            )
        } as usize;
        assert_no_trap("littera_vt_text");
        buf.truncate(n);
        String::from_utf8_lossy(&buf).into_owned()
    }

    /// Pull a snapshot of the visible grid from Blood.
    pub fn snapshot(&self) -> Vec<Cell> {
        let mut buf = vec![0u8; self.rows * self.cols * CELL_BYTES];
        let written =
            unsafe { littera_vt_snapshot(self.handle, buf.as_mut_ptr(), buf.len() as u64) }
                as usize;
        assert_no_trap("littera_vt_snapshot");
        assert_eq!(written, self.rows * self.cols, "short snapshot from blood");
        (0..written)
            .map(|i| Cell::from_bytes(&buf[i * CELL_BYTES..(i + 1) * CELL_BYTES]))
            .collect()
    }

    /// Render a snapshot as text, one line per row.
    pub fn render(&self) -> Vec<String> {
        let cells = self.snapshot();
        let mut lines = Vec::with_capacity(self.rows);
        for r in 0..self.rows {
            let mut line = String::new();
            for c in 0..self.cols {
                let cell = cells[r * self.cols + c];
                line.push(char::from_u32(cell.ch).unwrap_or(' '));
            }
            lines.push(line.trim_end().to_string());
        }
        lines
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        unsafe { littera_vt_free(self.handle) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_reaches_the_grid() {
        let _rt = Runtime::enter();
        let mut term = Terminal::new(4, 16);
        term.feed(b"Hi");
        let lines = term.render();
        assert_eq!(lines[0], "Hi");
        assert_eq!(lines[1], "");
    }

    #[test]
    fn newline_moves_to_the_next_row() {
        let _rt = Runtime::enter();
        let mut term = Terminal::new(4, 16);
        term.feed(b"one\r\ntwo");
        let lines = term.render();
        assert_eq!(lines[0], "one");
        assert_eq!(lines[1], "two");
    }

    #[test]
    fn resize_keeps_text_and_updates_shape() {
        let _rt = Runtime::enter();
        let mut term = Terminal::new(4, 16);
        term.feed(b"hello");
        term.resize(2, 8);
        assert_eq!(term.rows(), 2);
        assert_eq!(term.cols(), 8);
        assert_eq!(term.render()[0], "hello");
        assert_eq!(term.snapshot().len(), 16);
    }

    #[test]
    fn colors_from_sgr_reach_the_rust_side() {
        let _rt = Runtime::enter();
        let mut term = Terminal::new(2, 8);
        term.feed(b"\x1b[31mR\x1b[0m");
        let cells = term.snapshot();
        assert_eq!(cells[0].ch, 'R' as u32);
        assert_eq!(cells[0].fg, 0xcd3131);
    }

    #[test]
    fn cursor_tracks_csi_movement() {
        let _rt = Runtime::enter();
        let mut term = Terminal::new(4, 16);
        assert_eq!(term.cursor(), (0, 0, true));
        term.feed(b"\x1b[3;5H");
        assert_eq!(term.cursor(), (2, 4, true));
        term.feed(b"\x1b[?25l");
        assert_eq!(term.cursor().2, false);
    }

    #[test]
    fn alternate_screen_round_trip_through_ffi() {
        let _rt = Runtime::enter();
        let mut term = Terminal::new(3, 12);
        term.feed(b"main");
        term.feed(b"\x1b[?1049h");
        assert_eq!(term.render()[0], "");
        term.feed(b"alt");
        assert_eq!(term.render()[0], "alt");
        term.feed(b"\x1b[?1049l");
        assert_eq!(term.render()[0], "main");
    }

    #[test]
    fn scrollback_is_visible_from_rust() {
        let _rt = Runtime::enter();
        let mut term = Terminal::new(2, 8);
        term.feed(b"one\r\ntwo\r\nthree");
        // "one" scrolled off the top.
        assert_eq!(term.render()[0], "two");
        let view = term.scroll(1);
        assert_eq!(view, 1);
        assert_eq!(term.render()[0], "one");
        // New output snaps back to live.
        term.feed(b"!");
        assert_eq!(term.scroll(0), 0);
    }

    #[test]
    fn osc_title_cwd_and_clipboard_cross_the_ffi() {
        let _rt = Runtime::enter();
        let mut term = Terminal::new(2, 8);
        term.feed(b"\x1b]2;my title\x07");
        assert_eq!(term.title(), "my title");
        term.feed(b"\x1b]7;file://host/tmp/dir\x07");
        assert_eq!(term.cwd(), "/tmp/dir");
        term.feed(b"\x1b]52;c;aGk=\x07");
        assert_eq!(term.take_clipboard(), b"hi");
        assert!(term.take_clipboard().is_empty());
    }

    #[test]
    fn selection_text_crosses_the_ffi() {
        let _rt = Runtime::enter();
        let mut term = Terminal::new(3, 16);
        term.feed(b"hello world\r\nsecond");
        assert_eq!(term.text_range(0, 0, 0, 4), "hello");
        assert_eq!(term.text_range(0, 6, 0, 10), "world");
        assert_eq!(term.text_range(0, 0, 1, 5), "hello world\nsecond");
        assert_eq!(term.text_range(1, 2, 0, 1), "ello world\nsec");
    }

    #[test]
    fn scrollback_limit_crosses_the_ffi() {
        let _rt = Runtime::enter();
        let mut term = Terminal::new(2, 8);
        for _ in 0..30 {
            term.feed(b"x\r\n");
        }
        term.set_scrollback(5);
        // Scrolling back stops at five lines.
        assert_eq!(term.scroll(100), 5);
        term.set_scrollback(0);
        assert_eq!(term.scroll(0), 0);
    }

    #[test]
    fn mouse_modes_cross_the_ffi() {
        let _rt = Runtime::enter();
        let mut term = Terminal::new(3, 10);
        assert_eq!(term.mouse_mode(), (0, false));
        term.feed(b"\x1b[?1000h\x1b[?1006h");
        assert_eq!(term.mouse_mode(), (1000, true));
        term.feed(b"\x1b[?1000l");
        assert_eq!(term.mouse_mode().0, 0);
    }

    #[test]
    fn clipboard_query_crosses_the_ffi() {
        let _rt = Runtime::enter();
        let mut term = Terminal::new(2, 8);
        assert!(!term.take_clipboard_query());
        term.feed(b"\x1b]52;c;?\x07");
        assert!(term.take_clipboard_query());
        assert!(!term.take_clipboard_query());
        assert!(term.take_clipboard().is_empty());
    }

    #[test]
    fn hyperlinks_cross_the_ffi() {
        let _rt = Runtime::enter();
        let mut term = Terminal::new(2, 20);
        term.feed(b"\x1b]8;;https://softgrama.com\x1b\\hi\x1b]8;;\x1b\\");
        let cells = term.snapshot();
        let id = cells[0].link;
        assert!(id > 0, "first cell should carry a link id");
        assert_eq!(term.link(id), "https://softgrama.com");
        assert_eq!(term.link(0), "");
        // Cells after the closing sequence have no link.
        assert_eq!(cells[2].link, 0);
        // The per-cell lookup agrees with the snapshot.
        assert_eq!(term.link_at(0, 0), id);
        assert_eq!(term.link_at(0, 5), 0);
    }

    #[test]
    fn lines_and_reveal_cross_the_ffi() {
        let _rt = Runtime::enter();
        let mut term = Terminal::new(2, 8);
        term.feed(b"alpha\r\nbeta\r\ngamma");
        let count = term.line_count();
        assert!(count >= 3);
        let joined: Vec<String> = (0..count).map(|i| term.line_text(i)).collect();
        assert!(joined.iter().any(|l| l == "alpha"));
        assert!(joined.iter().any(|l| l == "beta"));
        assert!(joined.iter().any(|l| l == "gamma"));
        // Revealing an old line scrolls back; revealing a screen line returns live.
        assert!(term.reveal(0) > 0);
        assert_eq!(term.reveal(count - 1), 0);
    }

    #[test]
    fn bell_paste_mode_and_notify_cross_the_ffi() {
        let _rt = Runtime::enter();
        let mut term = Terminal::new(2, 8);
        assert_eq!(term.bell(), 0);
        term.feed(b"\x07\x07");
        assert_eq!(term.bell(), 2);
        assert!(!term.bracketed_paste());
        term.feed(b"\x1b[?2004h");
        assert!(term.bracketed_paste());
        term.feed(b"\x1b]9;done\x07");
        assert_eq!(term.take_notify(), "done");
        assert!(term.take_notify().is_empty());
    }

    #[test]
    fn cells_carry_colors() {
        let _rt = Runtime::enter();
        let mut term = Terminal::new(2, 8);
        term.feed(b"A");
        let cells = term.snapshot();
        assert_eq!(cells[0].ch, 'A' as u32);
        assert_eq!(cells[0].fg, 0);
        assert_eq!(cells[0].bg, 0);
    }
}
