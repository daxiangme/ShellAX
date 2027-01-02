use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use alacritty_terminal::event::{Event, EventListener};
use alacritty_terminal::grid::{Dimensions, GridCell};
use alacritty_terminal::index::{Column, Line};
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::{Config, Term, TermMode};
use alacritty_terminal::vte::ansi::{self, ClearMode, Handler, Processor};

/// Scrollback lines for new sessions (settings: terminal.scrollback).
pub static SCROLLBACK: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(10_000);

/// Messages from the UI/tests to a backend (PTY or SSH).
pub enum BackendMsg {
    Input(Vec<u8>),
    Resize {
        cols: u16,
        rows: u16,
    },
    /// Pane closed: end the backend (local: kill shell; ssh: close channel; daemon: detach only).
    Close,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Size {
    pub cols: usize,
    pub rows: usize,
}
impl Dimensions for Size {
    fn total_lines(&self) -> usize {
        self.rows
    }
    fn screen_lines(&self) -> usize {
        self.rows
    }
    fn columns(&self) -> usize {
        self.cols
    }
}

/// Shared, cheaply-cloned bits the terminal listener writes into.
#[derive(Clone, Default)]
pub struct Shared {
    pub title: Arc<Mutex<String>>,
    /// OSC 9;4 progress payload (e.g. "4;1;-1"), used by agent detection.
    pub progress: Arc<Mutex<String>>,
    pub bell: Arc<AtomicBool>,
    /// OSC 52 clipboard writes requested by the program (decided by the UI: allow / ask / deny).
    pub clip_store: Arc<Mutex<Vec<String>>>,
    /// OSC 52 clipboard reads; the formatter turns clipboard text into the reply sequence.
    pub clip_load: Arc<Mutex<Vec<ClipFormatter>>>,
}

pub type ClipFormatter = Arc<dyn Fn(&str) -> String + Sync + Send + 'static>;

/// OSC 52 write policy (`ssh.osc52_write`: allow | ask | deny).
/// Payloads over [`OSC52_MAX`] are still copied when the user allows them; the UI warns.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClipDecision {
    Allow,
    Ask,
    Deny,
}
pub const OSC52_MAX: usize = 1 << 20;
pub fn osc52_write_decision(mode: &str, _len: usize) -> ClipDecision {
    match mode {
        "allow" => ClipDecision::Allow,
        "deny" | "off" => ClipDecision::Deny,
        _ => ClipDecision::Ask,
    }
}
pub fn osc52_is_large(len: usize) -> bool {
    len > OSC52_MAX
}

/// Listener that forwards terminal-generated replies (e.g. DA/DSR answers) back to the backend
/// and records title changes.
#[derive(Clone)]
pub struct Listener {
    tx: flume::Sender<BackendMsg>,
    shared: Shared,
}
impl EventListener for Listener {
    fn send_event(&self, event: Event) {
        match event {
            Event::PtyWrite(s) => {
                let _ = self.tx.send(BackendMsg::Input(s.into_bytes()));
            }
            Event::Title(t) => *self.shared.title.lock().unwrap() = t,
            Event::ResetTitle => self.shared.title.lock().unwrap().clear(),
            Event::Bell => self.shared.bell.store(true, Ordering::Release),
            Event::ClipboardStore(_, text) => self.shared.clip_store.lock().unwrap().push(text),
            Event::ClipboardLoad(_, f) => self.shared.clip_load.lock().unwrap().push(f),
            _ => {}
        }
    }
}

/// Max bytes parsed per lock acquisition; keeps the UI responsive during floods (`cat bigfile`).
const BATCH_BYTES: usize = 256 * 1024;

pub type FgProbe = Box<dyn Fn() -> Option<String> + Send + Sync>;
pub type PidProbe = Box<dyn Fn() -> Option<u32> + Send + Sync>;

/// Maximum number of OSC 133 command blocks retained per session.
const MAX_CMD_MARKS: usize = 500;

/// Recorded OSC 133 shell command lifecycle mark.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandMark {
    /// Grid `history_size() + cursor.line` snapshot when prompt started (133;A) or input began (133;B).
    pub prompt_abs_line: usize,
    /// Absolute line when command execution started (133;C).
    pub output_start_abs_line: Option<usize>,
    /// Absolute line when command completed (133;D).
    pub end_abs_line: Option<usize>,
    pub exit_code: Option<i32>,
    pub duration_ms: Option<u64>,
}

/// A terminal session: the parsed grid plus the channel to its backend.
pub struct Session {
    pub term: Arc<Mutex<Term<Listener>>>,
    pub exited: Arc<AtomicBool>,
    /// Event-driven wakeup: the parser signals after each batch (bounded(1) = coalesced).
    pub wake: flume::Receiver<()>,
    pub shared: Shared,
    /// Total bytes parsed (perf counter).
    pub bytes: Arc<AtomicU64>,
    tx: flume::Sender<BackendMsg>,
    inject_tx: flume::Sender<Vec<u8>>,
    wake_tx: flume::Sender<()>,
    size: Mutex<Size>,
    /// OSC 133;B position (screen line, column) = where the user's input starts, if the shell reports it.
    pub prompt_mark: Arc<Mutex<Option<(i32, usize)>>>,
    /// OSC 133 command blocks (prompt / output / end / exit code / duration), capped at 500.
    pub cmd_marks: Mutex<VecDeque<CommandMark>>,
    cmd_started_at: Mutex<Option<Instant>>,
    /// Remote/local shell history text fetched by the backend (bash/zsh history body).
    pub history_seed: Mutex<Option<String>>,
    /// Local PTYs: returns the foreground process name (for agent identification).
    pub fg_probe: Mutex<Option<FgProbe>>,
    /// Process cwd of the local shell. Layout save prefers OSC 7 / OSC 9;9 over this:
    /// on Windows the process cwd stays at the spawn directory, and a foreground program can
    /// report a different directory than the shell.
    pub cwd_probe: Mutex<Option<FgProbe>>,
    /// Local PTYs: returns the root shell PID (for descendant task inspection).
    pub pid_probe: Mutex<Option<PidProbe>>,
    /// Shell cwd reported via OSC 7 (`file://host/path`), local or remote.
    pub osc7_cwd: Arc<Mutex<Option<String>>>,
    /// OSC 133;D exit status of the last command and a counter bumped on each report.
    pub last_exit: Mutex<Option<i32>>,
    pub exit_seq: AtomicU64,
    /// Backend connection state (SSH connects asynchronously; local is connected immediately).
    pub connected: AtomicBool,
    pub conn_error: Mutex<Option<String>>,
    /// Inline images (Sixel/Kitty) placed at absolute grid rows (history-adjusted).
    pub images: Mutex<Vec<Placed>>,
    /// Cell size in pixels reported by the UI (for reserving rows under an image).
    pub cell_px: Mutex<(f32, f32)>,
    /// asciicast v2 recorder (output stream, redacted by default).
    pub recorder: Mutex<Option<crate::asciicast::Recorder>>,
    /// Keyword-triggered notifications; fired (title, line) pairs are queued in `notices`.
    pub notifier: Mutex<Option<crate::notify_rules::Notifier>>,
    pub notices: Mutex<Vec<(String, String)>>,
}
/// An inline image anchored at `row` = history_size + screen line at decode time.
#[derive(Clone, Debug)]
pub struct Placed {
    pub id: u64,
    pub row: i64,
    pub col: usize,
    pub image: crate::graphics::Image,
    pub rows: usize,
    pub cols: usize,
}

/// Find the next OSC marker of interest in `b`: 133 (shell integration) or 9;4 (progress).
/// Returns (start, end, kind, payload).
fn find_osc(b: &[u8]) -> Option<(usize, usize, u8, &[u8])> {
    let mut i = 0;
    while i + 4 < b.len() {
        let p = b[i..].windows(2).position(|w| w == b"\x1b]")? + i;
        let rest = &b[p + 2..];
        let (kind, skip) = if rest.starts_with(b"133;") {
            (b'1', 4)
        } else if rest.starts_with(b"9;4") {
            (b'9', 2)
        } else if rest.starts_with(b"7;") {
            (b'7', 2)
        } else if rest.starts_with(b"9;9;") {
            (b'c', 4)
        } else {
            i = p + 2;
            continue;
        };
        let body = &rest[skip..];
        let end = body.iter().enumerate().find_map(|(j, &c)| {
            if c == 0x07 {
                Some((j, j + 1))
            } else if c == 0x1b && body.get(j + 1) == Some(&b'\\') {
                Some((j, j + 2))
            } else {
                None
            }
        })?;
        return Some((p, p + 2 + skip + end.1, kind, &body[..end.0]));
    }
    None
}

/// Persistent scroll-region state tracked by the parser thread for exact eviction accounting.
struct ScrollTrackState {
    scroll_top: i32,
    scroll_bottom: i32,
    last_screen_lines: usize,
}

impl ScrollTrackState {
    fn new(screen_lines: usize) -> Self {
        Self {
            scroll_top: 0,
            scroll_bottom: screen_lines as i32,
            last_screen_lines: screen_lines,
        }
    }

    fn sync_screen_lines(&mut self, screen_lines: usize) {
        if screen_lines != self.last_screen_lines {
            self.scroll_top = 0;
            self.scroll_bottom = screen_lines as i32;
            self.last_screen_lines = screen_lines;
        }
    }
}

/// Zero-allocation `vte::ansi::Handler` wrapper around `Term<Listener>` that counts exact
/// scrollback evictions at max scrollback and observes history clears (`\x1b[3J` / `\x1bc`).
struct ScrollTrackingHandler<'a> {
    term: &'a mut Term<Listener>,
    state: &'a mut ScrollTrackState,
    evicted: usize,
    cleared: bool,
}

impl<'a> ScrollTrackingHandler<'a> {
    fn new(term: &'a mut Term<Listener>, state: &'a mut ScrollTrackState) -> Self {
        state.sync_screen_lines(term.screen_lines());
        Self {
            term,
            state,
            evicted: 0,
            cleared: false,
        }
    }

    fn record_scroll(&mut self, scrolled: usize, hist_before: usize) {
        if scrolled == 0 {
            return;
        }
        let hist_after = self.term.grid().history_size();
        let grew = hist_after.saturating_sub(hist_before);
        self.evicted += scrolled.saturating_sub(grew);
    }

    fn non_empty_viewport_lines(&self) -> usize {
        let g = self.term.grid();
        let cols = g.columns();
        for l in (0..g.screen_lines()).rev() {
            let row = &g[Line(l as i32)];
            if (0..cols).any(|c| !row[Column(c)].is_empty()) {
                return l + 1;
            }
        }
        0
    }
}

impl Handler for ScrollTrackingHandler<'_> {
    fn set_title(&mut self, title: Option<String>) {
        Handler::set_title(self.term, title);
    }
    fn set_cursor_style(&mut self, style: Option<ansi::CursorStyle>) {
        Handler::set_cursor_style(self.term, style);
    }
    fn set_cursor_shape(&mut self, shape: ansi::CursorShape) {
        Handler::set_cursor_shape(self.term, shape);
    }
    fn input(&mut self, c: char) {
        let mode = *self.term.mode();
        let check_wrap = !mode.contains(TermMode::ALT_SCREEN)
            && mode.contains(TermMode::LINE_WRAP)
            && self.state.scroll_top == 0
            && self.term.grid().cursor.point.line.0 + 1 == self.state.scroll_bottom;
        if !check_wrap {
            Handler::input(self.term, c);
            return;
        }
        let cols = self.term.grid().columns();
        let cur_before = self.term.grid().cursor.point;
        let wrap_before = self.term.grid().cursor.input_needs_wrap;
        let at_edge = wrap_before || cur_before.column.0 + 1 >= cols;
        if !at_edge {
            Handler::input(self.term, c);
            return;
        }
        let hist_before = self.term.grid().history_size();
        Handler::input(self.term, c);
        let cur_after = self.term.grid().cursor.point;
        let wrap_after = self.term.grid().cursor.input_needs_wrap;
        let g = self.term.grid();
        let wrapped = if wrap_before {
            !wrap_after
                || cur_after.column.0 < cur_before.column.0
                || (cols >= 3 && g[cur_before.line][Column(cols - 1)].is_empty())
        } else {
            cur_after.column.0 < cur_before.column.0
                || (cur_before.line.0 > 0
                    && g[Line(cur_before.line.0 - 1)][Column(cols - 1)]
                        .flags
                        .contains(Flags::LEADING_WIDE_CHAR_SPACER))
        };
        if wrapped {
            self.record_scroll(1, hist_before);
        }
    }
    fn goto(&mut self, line: i32, col: usize) {
        Handler::goto(self.term, line, col);
    }
    fn goto_line(&mut self, line: i32) {
        Handler::goto_line(self.term, line);
    }
    fn goto_col(&mut self, col: usize) {
        Handler::goto_col(self.term, col);
    }
    fn insert_blank(&mut self, count: usize) {
        Handler::insert_blank(self.term, count);
    }
    fn move_up(&mut self, rows: usize) {
        Handler::move_up(self.term, rows);
    }
    fn move_down(&mut self, rows: usize) {
        Handler::move_down(self.term, rows);
    }
    fn identify_terminal(&mut self, intermediate: Option<char>) {
        Handler::identify_terminal(self.term, intermediate);
    }
    fn device_status(&mut self, arg: usize) {
        Handler::device_status(self.term, arg);
    }
    fn move_forward(&mut self, cols: usize) {
        Handler::move_forward(self.term, cols);
    }
    fn move_backward(&mut self, cols: usize) {
        Handler::move_backward(self.term, cols);
    }
    fn move_down_and_cr(&mut self, rows: usize) {
        Handler::move_down_and_cr(self.term, rows);
    }
    fn move_up_and_cr(&mut self, rows: usize) {
        Handler::move_up_and_cr(self.term, rows);
    }
    fn put_tab(&mut self, count: u16) {
        Handler::put_tab(self.term, count);
    }
    fn backspace(&mut self) {
        Handler::backspace(self.term);
    }
    fn carriage_return(&mut self) {
        Handler::carriage_return(self.term);
    }
    fn linefeed(&mut self) {
        let will_scroll = !self.term.mode().contains(TermMode::ALT_SCREEN)
            && self.state.scroll_top == 0
            && self.term.grid().cursor.point.line.0 + 1 == self.state.scroll_bottom;
        let hist_before = if will_scroll {
            self.term.grid().history_size()
        } else {
            0
        };
        Handler::linefeed(self.term);
        if will_scroll {
            self.record_scroll(1, hist_before);
        }
    }
    fn bell(&mut self) {
        Handler::bell(self.term);
    }
    fn substitute(&mut self) {
        Handler::substitute(self.term);
    }
    fn newline(&mut self) {
        let will_scroll = !self.term.mode().contains(TermMode::ALT_SCREEN)
            && self.state.scroll_top == 0
            && self.term.grid().cursor.point.line.0 + 1 == self.state.scroll_bottom;
        let hist_before = if will_scroll {
            self.term.grid().history_size()
        } else {
            0
        };
        Handler::newline(self.term);
        if will_scroll {
            self.record_scroll(1, hist_before);
        }
    }
    fn set_horizontal_tabstop(&mut self) {
        Handler::set_horizontal_tabstop(self.term);
    }
    fn scroll_up(&mut self, lines: usize) {
        let region_len = (self.state.scroll_bottom - self.state.scroll_top).max(0) as usize;
        let scrolled = if !self.term.mode().contains(TermMode::ALT_SCREEN)
            && self.state.scroll_top == 0
        {
            lines.min(region_len)
        } else {
            0
        };
        let hist_before = if scrolled > 0 {
            self.term.grid().history_size()
        } else {
            0
        };
        Handler::scroll_up(self.term, lines);
        self.record_scroll(scrolled, hist_before);
    }
    fn scroll_down(&mut self, lines: usize) {
        Handler::scroll_down(self.term, lines);
    }
    fn insert_blank_lines(&mut self, lines: usize) {
        Handler::insert_blank_lines(self.term, lines);
    }
    fn delete_lines(&mut self, lines: usize) {
        let region_len = (self.state.scroll_bottom - self.state.scroll_top).max(0) as usize;
        let cur_line = self.term.grid().cursor.point.line.0;
        let scrolled = if !self.term.mode().contains(TermMode::ALT_SCREEN)
            && self.state.scroll_top == 0
            && cur_line == 0
            && cur_line < self.state.scroll_bottom
        {
            lines.min(region_len)
        } else {
            0
        };
        let hist_before = if scrolled > 0 {
            self.term.grid().history_size()
        } else {
            0
        };
        Handler::delete_lines(self.term, lines);
        self.record_scroll(scrolled, hist_before);
    }
    fn erase_chars(&mut self, count: usize) {
        Handler::erase_chars(self.term, count);
    }
    fn delete_chars(&mut self, count: usize) {
        Handler::delete_chars(self.term, count);
    }
    fn move_backward_tabs(&mut self, count: u16) {
        Handler::move_backward_tabs(self.term, count);
    }
    fn move_forward_tabs(&mut self, count: u16) {
        Handler::move_forward_tabs(self.term, count);
    }
    fn save_cursor_position(&mut self) {
        Handler::save_cursor_position(self.term);
    }
    fn restore_cursor_position(&mut self) {
        Handler::restore_cursor_position(self.term);
    }
    fn clear_line(&mut self, mode: ansi::LineClearMode) {
        Handler::clear_line(self.term, mode);
    }
    fn clear_screen(&mut self, mode: ClearMode) {
        match mode {
            ClearMode::All if !self.term.mode().contains(TermMode::ALT_SCREEN) => {
                let hist_before = self.term.grid().history_size();
                let positions = self.non_empty_viewport_lines();
                Handler::clear_screen(self.term, mode);
                self.record_scroll(positions, hist_before);
            }
            ClearMode::Saved => {
                Handler::clear_screen(self.term, mode);
                self.cleared = true;
                self.evicted = 0;
            }
            _ => Handler::clear_screen(self.term, mode),
        }
    }
    fn clear_tabs(&mut self, mode: ansi::TabulationClearMode) {
        Handler::clear_tabs(self.term, mode);
    }
    fn set_tabs(&mut self, interval: u16) {
        Handler::set_tabs(self.term, interval);
    }
    fn reset_state(&mut self) {
        Handler::reset_state(self.term);
        self.state.scroll_top = 0;
        self.state.scroll_bottom = self.term.screen_lines() as i32;
        self.cleared = true;
        self.evicted = 0;
    }
    fn reverse_index(&mut self) {
        Handler::reverse_index(self.term);
    }
    fn terminal_attribute(&mut self, attr: ansi::Attr) {
        Handler::terminal_attribute(self.term, attr);
    }
    fn set_mode(&mut self, mode: ansi::Mode) {
        Handler::set_mode(self.term, mode);
    }
    fn unset_mode(&mut self, mode: ansi::Mode) {
        Handler::unset_mode(self.term, mode);
    }
    fn report_mode(&mut self, mode: ansi::Mode) {
        Handler::report_mode(self.term, mode);
    }
    fn set_private_mode(&mut self, mode: ansi::PrivateMode) {
        match mode {
            ansi::PrivateMode::Unknown(47 | 1047) => {
                if !self.term.mode().contains(TermMode::ALT_SCREEN) {
                    self.term.swap_alt();
                }
                return;
            }
            ansi::PrivateMode::Unknown(1048) => {
                Handler::save_cursor_position(self.term);
                return;
            }
            _ => {}
        }
        let is_deccolm = matches!(
            mode,
            ansi::PrivateMode::Named(ansi::NamedPrivateMode::ColumnMode)
        );
        Handler::set_private_mode(self.term, mode);
        if is_deccolm {
            self.state.scroll_top = 0;
            self.state.scroll_bottom = self.term.screen_lines() as i32;
        }
    }
    fn unset_private_mode(&mut self, mode: ansi::PrivateMode) {
        match mode {
            ansi::PrivateMode::Unknown(47 | 1047) => {
                if self.term.mode().contains(TermMode::ALT_SCREEN) {
                    self.term.swap_alt();
                }
                return;
            }
            ansi::PrivateMode::Unknown(1048) => {
                Handler::restore_cursor_position(self.term);
                return;
            }
            _ => {}
        }
        let is_deccolm = matches!(
            mode,
            ansi::PrivateMode::Named(ansi::NamedPrivateMode::ColumnMode)
        );
        Handler::unset_private_mode(self.term, mode);
        if is_deccolm {
            self.state.scroll_top = 0;
            self.state.scroll_bottom = self.term.screen_lines() as i32;
        }
    }
    fn report_private_mode(&mut self, mode: ansi::PrivateMode) {
        Handler::report_private_mode(self.term, mode);
    }
    fn set_scrolling_region(&mut self, top: usize, bottom: Option<usize>) {
        Handler::set_scrolling_region(self.term, top, bottom);
        let b = bottom.unwrap_or_else(|| self.term.screen_lines());
        if top < b {
            let sl = self.term.screen_lines() as i32;
            self.state.scroll_top = (top as i32 - 1).min(sl);
            self.state.scroll_bottom = (b as i32).min(sl);
        }
    }
    fn set_keypad_application_mode(&mut self) {
        Handler::set_keypad_application_mode(self.term);
    }
    fn unset_keypad_application_mode(&mut self) {
        Handler::unset_keypad_application_mode(self.term);
    }
    fn set_active_charset(&mut self, index: ansi::CharsetIndex) {
        Handler::set_active_charset(self.term, index);
    }
    fn configure_charset(&mut self, index: ansi::CharsetIndex, charset: ansi::StandardCharset) {
        Handler::configure_charset(self.term, index, charset);
    }
    fn set_color(&mut self, index: usize, color: ansi::Rgb) {
        Handler::set_color(self.term, index, color);
    }
    fn dynamic_color_sequence(&mut self, prefix: String, index: usize, terminator: &str) {
        Handler::dynamic_color_sequence(self.term, prefix, index, terminator);
    }
    fn reset_color(&mut self, index: usize) {
        Handler::reset_color(self.term, index);
    }
    fn clipboard_store(&mut self, clipboard: u8, base64: &[u8]) {
        Handler::clipboard_store(self.term, clipboard, base64);
    }
    fn clipboard_load(&mut self, clipboard: u8, terminator: &str) {
        Handler::clipboard_load(self.term, clipboard, terminator);
    }
    fn decaln(&mut self) {
        Handler::decaln(self.term);
    }
    fn push_title(&mut self) {
        Handler::push_title(self.term);
    }
    fn pop_title(&mut self) {
        Handler::pop_title(self.term);
    }
    fn text_area_size_pixels(&mut self) {
        Handler::text_area_size_pixels(self.term);
    }
    fn text_area_size_chars(&mut self) {
        Handler::text_area_size_chars(self.term);
    }
    fn set_hyperlink(&mut self, hyperlink: Option<ansi::Hyperlink>) {
        Handler::set_hyperlink(self.term, hyperlink);
    }
    fn report_keyboard_mode(&mut self) {
        Handler::report_keyboard_mode(self.term);
    }
    fn push_keyboard_mode(&mut self, mode: ansi::KeyboardModes) {
        Handler::push_keyboard_mode(self.term, mode);
    }
    fn pop_keyboard_modes(&mut self, to_pop: u16) {
        Handler::pop_keyboard_modes(self.term, to_pop);
    }
    fn set_keyboard_mode(
        &mut self,
        mode: ansi::KeyboardModes,
        behavior: ansi::KeyboardModesApplyBehavior,
    ) {
        Handler::set_keyboard_mode(self.term, mode, behavior);
    }
    fn set_modify_other_keys(&mut self, mode: ansi::ModifyOtherKeys) {
        Handler::set_modify_other_keys(self.term, mode);
    }
    fn report_modify_other_keys(&mut self) {
        Handler::report_modify_other_keys(self.term);
    }
    fn set_scp(&mut self, char_path: ansi::ScpCharPath, update_mode: ansi::ScpUpdateMode) {
        Handler::set_scp(self.term, char_path, update_mode);
    }
}

/// Shift stored OSC 133 command marks downward when lines are evicted at max scrollback.
fn shift_cmd_marks(marks: &mut VecDeque<CommandMark>, evicted: usize) {
    if evicted == 0 {
        return;
    }
    marks.retain_mut(|m| {
        if m.end_abs_line.is_some() {
            if m.prompt_abs_line < evicted {
                return false;
            }
            m.prompt_abs_line -= evicted;
            m.output_start_abs_line = m.output_start_abs_line.map(|l| l.saturating_sub(evicted));
            m.end_abs_line = m.end_abs_line.map(|l| l.saturating_sub(evicted));
            true
        } else {
            m.prompt_abs_line = m.prompt_abs_line.saturating_sub(evicted);
            m.output_start_abs_line = m.output_start_abs_line.map(|l| l.saturating_sub(evicted));
            true
        }
    });
}

impl Session {
    /// Create a session. Returns the session, a sender the backend uses to push output
    /// bytes, and the receiver the backend reads input/resize messages from.
    pub fn new(
        size: Size,
    ) -> (
        Arc<Self>,
        flume::Sender<Vec<u8>>,
        flume::Receiver<BackendMsg>,
    ) {
        Self::new_with_scrollback(size, SCROLLBACK.load(Ordering::Relaxed))
    }

    fn new_with_scrollback(
        size: Size,
        scrolling_history: usize,
    ) -> (
        Arc<Self>,
        flume::Sender<Vec<u8>>,
        flume::Receiver<BackendMsg>,
    ) {
        let (to_backend, from_ui) = flume::unbounded();
        let (out_tx, out_rx) = flume::unbounded::<Vec<u8>>();
        let (wake_tx, wake_rx) = flume::bounded::<()>(1);
        let shared = Shared::default();
        // OSC 52 copy and paste both reach the listener; the UI applies terminal.osc52_write / osc52_read
        let cfg = Config {
            scrolling_history,
            osc52: alacritty_terminal::term::Osc52::CopyPaste,
            ..Config::default()
        };
        let term = Term::new(
            cfg,
            &size,
            Listener {
                tx: to_backend.clone(),
                shared: shared.clone(),
            },
        );
        let s = Arc::new(Self {
            term: Arc::new(Mutex::new(term)),
            exited: Arc::new(AtomicBool::new(false)),
            wake: wake_rx,
            shared,
            bytes: Arc::new(AtomicU64::new(0)),
            tx: to_backend,
            inject_tx: out_tx.clone(),
            wake_tx: wake_tx.clone(),
            size: Mutex::new(size),
            prompt_mark: Arc::new(Mutex::new(None)),
            cmd_marks: Mutex::new(VecDeque::new()),
            cmd_started_at: Mutex::new(None),
            history_seed: Mutex::new(None),
            fg_probe: Mutex::new(None),
            cwd_probe: Mutex::new(None),
            pid_probe: Mutex::new(None),
            osc7_cwd: Arc::new(Mutex::new(None)),
            last_exit: Mutex::new(None),
            exit_seq: AtomicU64::new(0),
            connected: AtomicBool::new(false),
            conn_error: Mutex::new(None),
            images: Mutex::new(vec![]),
            cell_px: Mutex::new((8., 16.)),
            recorder: Mutex::new(None),
            notifier: Mutex::new(None),
            notices: Mutex::new(vec![]),
        });
        let s2 = s.clone();
        std::thread::Builder::new()
            .name("term-parser".into())
            .spawn(move || {
                let mut parser: Processor = Processor::new();
                let mut gfx = crate::graphics::Extractor::default();
                let mut scroll_state = ScrollTrackState::new(size.rows);
                let mut next_img = 1u64;
                let mut pending: Option<Vec<u8>> = None;
                let apply_tracked_marks = |cleared: bool, evicted: usize| {
                    if cleared {
                        s2.cmd_marks.lock().unwrap().clear();
                        *s2.cmd_started_at.lock().unwrap() = None;
                    } else if evicted > 0 {
                        shift_cmd_marks(&mut s2.cmd_marks.lock().unwrap(), evicted);
                    }
                };
                let flush_pending_sync = |parser: &mut Processor, scroll_state: &mut ScrollTrackState| {
                    let mut t = s2.term.lock().unwrap();
                    let mut tracked = ScrollTrackingHandler::new(&mut t, scroll_state);
                    parser.stop_sync(&mut tracked);
                    let cleared = tracked.cleared;
                    let evicted = tracked.evicted;
                    apply_tracked_marks(cleared, evicted);
                };
                loop {
                    let first = match pending.take() {
                        Some(b) => b,
                        None => {
                            if let Some(deadline) = parser.sync_timeout().sync_timeout() {
                                match out_rx.recv_deadline(deadline) {
                                    Ok(b) => b,
                                    Err(flume::RecvTimeoutError::Timeout) => {
                                        flush_pending_sync(&mut parser, &mut scroll_state);
                                        let _ = wake_tx.try_send(());
                                        continue;
                                    }
                                    Err(flume::RecvTimeoutError::Disconnected) => {
                                        flush_pending_sync(&mut parser, &mut scroll_state);
                                        break;
                                    }
                                }
                            } else {
                                match out_rx.recv() {
                                    Ok(b) => b,
                                    Err(_) => break,
                                }
                            }
                        }
                    };
                    let first = s2.side_effects(first, &mut gfx);
                    let mut t = s2.term.lock().unwrap();
                    let advance_tracked = |t: &mut Term<Listener>,
                                           parser: &mut Processor,
                                           scroll_state: &mut ScrollTrackState,
                                           bytes: &[u8]| {
                        if bytes.is_empty() {
                            return;
                        }
                        let mut tracked = ScrollTrackingHandler::new(t, scroll_state);
                        parser.advance(&mut tracked, bytes);
                        let cleared = tracked.cleared;
                        let evicted = tracked.evicted;
                        apply_tracked_marks(cleared, evicted);
                    };
                    let feed = |t: &mut Term<Listener>,
                                parser: &mut Processor,
                                scroll_state: &mut ScrollTrackState,
                                mut b: &[u8]| {
                        // split at OSC markers so we can sample the cursor exactly at the 133;B mark
                        while let Some((st, en, kind, payload)) = find_osc(b) {
                            advance_tracked(t, parser, scroll_state, &b[..st]);
                            if kind == b'1' {
                                let cur = t.grid().cursor.point;
                                let abs_line = (t.grid().history_size() as i64 + cur.line.0 as i64)
                                    .max(0) as usize;
                                {
                                    let mut m = s2.prompt_mark.lock().unwrap();
                                    match payload.first() {
                                        Some(b'B') => *m = Some((cur.line.0, cur.column.0)),
                                        _ => *m = None,
                                    }
                                }
                                match payload.first() {
                                    Some(b'A') => {
                                        let mut marks = s2.cmd_marks.lock().unwrap();
                                        let reuse_same_line = marks.back().is_some_and(|last| {
                                            last.output_start_abs_line.is_none()
                                                && last.end_abs_line.is_none()
                                                && last.prompt_abs_line == abs_line
                                        });
                                        if !reuse_same_line {
                                            while marks.len() >= MAX_CMD_MARKS {
                                                marks.pop_front();
                                            }
                                            marks.push_back(CommandMark {
                                                prompt_abs_line: abs_line,
                                                output_start_abs_line: None,
                                                end_abs_line: None,
                                                exit_code: None,
                                                duration_ms: None,
                                            });
                                        }
                                    }
                                    Some(b'B') => {
                                        let mut marks = s2.cmd_marks.lock().unwrap();
                                        let need_new = marks
                                            .back()
                                            .is_none_or(|last| last.end_abs_line.is_some());
                                        if need_new {
                                            while marks.len() >= MAX_CMD_MARKS {
                                                marks.pop_front();
                                            }
                                            marks.push_back(CommandMark {
                                                prompt_abs_line: abs_line,
                                                output_start_abs_line: None,
                                                end_abs_line: None,
                                                exit_code: None,
                                                duration_ms: None,
                                            });
                                        }
                                    }
                                    Some(b'C') => {
                                        *s2.cmd_started_at.lock().unwrap() = Some(Instant::now());
                                        let mut marks = s2.cmd_marks.lock().unwrap();
                                        if let Some(last) = marks
                                            .back_mut()
                                            .filter(|m| m.end_abs_line.is_none())
                                        {
                                            last.output_start_abs_line = Some(abs_line);
                                        } else {
                                            while marks.len() >= MAX_CMD_MARKS {
                                                marks.pop_front();
                                            }
                                            marks.push_back(CommandMark {
                                                prompt_abs_line: abs_line,
                                                output_start_abs_line: Some(abs_line),
                                                end_abs_line: None,
                                                exit_code: None,
                                                duration_ms: None,
                                            });
                                        }
                                    }
                                    Some(b'D') => {
                                        let code = std::str::from_utf8(payload)
                                            .ok()
                                            .and_then(|p| p.split(';').nth(1))
                                            .and_then(|c| c.trim().parse::<i32>().ok());
                                        *s2.last_exit.lock().unwrap() = code;
                                        s2.exit_seq.fetch_add(1, Ordering::Relaxed);
                                        let duration_ms = s2
                                            .cmd_started_at
                                            .lock()
                                            .unwrap()
                                            .take()
                                            .map(|t0| t0.elapsed().as_millis() as u64);
                                        let mut marks = s2.cmd_marks.lock().unwrap();
                                        if let Some(last) = marks
                                            .back_mut()
                                            .filter(|m| m.end_abs_line.is_none())
                                        {
                                            last.end_abs_line = Some(abs_line);
                                            last.exit_code = code;
                                            last.duration_ms = duration_ms;
                                        }
                                    }
                                    _ => {}
                                }
                            } else if kind == b'7' {
                                if let Some(p) = crate::ctxmenu::parse_osc7(&String::from_utf8_lossy(payload)) { *s2.osc7_cwd.lock().unwrap() = Some(p); }
                            } else if kind == b'c' {
                                if let Some(p) = crate::ctxmenu::parse_osc9_cwd(&String::from_utf8_lossy(payload)) { *s2.osc7_cwd.lock().unwrap() = Some(p); }
                            } else {
                                *s2.shared.progress.lock().unwrap() = String::from_utf8_lossy(payload).into_owned();
                            }
                            advance_tracked(t, parser, scroll_state, &b[st..en]);
                            b = &b[en..];
                        }
                        advance_tracked(t, parser, scroll_state, b);
                    };
                    let mut n = first.0.len();
                    let place = |t: &mut Term<Listener>,
                                 imgs: Vec<crate::graphics::Image>,
                                 parser: &mut Processor,
                                 scroll_state: &mut ScrollTrackState,
                                 next_img: &mut u64| for image in imgs {
                        let (cw, ch) = *s2.cell_px.lock().unwrap();
                        let (pw, ph) = image.size();
                        let (cols, rows) = ((pw as f32 / cw.max(1.)).ceil() as usize, (ph as f32 / ch.max(1.)).ceil().max(1.) as usize);
                        let cur = t.grid().cursor.point;
                        let row = t.grid().history_size() as i64 + cur.line.0 as i64;
                        s2.images.lock().unwrap().push(Placed { id: *next_img, row, col: cur.column.0, image, rows, cols });
                        *next_img += 1;
                        // Reserve the rows so following text starts below the picture.
                        advance_tracked(t, parser, scroll_state, &b"\r\n".repeat(rows));
                    };
                    let run = |t: &mut Term<Listener>,
                               parser: &mut Processor,
                               scroll_state: &mut ScrollTrackState,
                               next_img: &mut u64,
                               (bytes, imgs): (Vec<u8>, Vec<crate::graphics::Image>)| {
                        // feed text up to each image's offset, place the image, continue
                        let mut pos = 0;
                        for im in imgs {
                            let at = im.at.min(bytes.len());
                            feed(t, parser, scroll_state, &bytes[pos..at]);
                            pos = at;
                            place(t, vec![im], parser, scroll_state, next_img);
                        }
                        feed(t, parser, scroll_state, &bytes[pos..]);
                    };
                    run(&mut t, &mut parser, &mut scroll_state, &mut next_img, first);
                    // batch: drain what's already queued, but release the lock every BATCH_BYTES
                    while n < BATCH_BYTES {
                        match out_rx.try_recv() {
                            Ok(more) => {
                                let more = s2.side_effects(more, &mut gfx);
                                n += more.0.len();
                                run(&mut t, &mut parser, &mut scroll_state, &mut next_img, more);
                            }
                            Err(_) => break,
                        }
                    }
                    drop(t);
                    s2.bytes.fetch_add(n as u64, Ordering::Relaxed);
                    if parser.sync_timeout().sync_timeout().is_none() {
                        let _ = wake_tx.try_send(());
                    }
                    if let Ok(more) = out_rx.try_recv() { pending = Some(more); }
                }
                s2.exited.store(true, Ordering::Release);
                let _ = wake_tx.try_send(());
            })
            .expect("spawn parser");
        (s, out_tx, from_ui)
    }

    /// Recorder / notifier taps and graphics extraction on raw output.
    fn side_effects(
        &self,
        b: Vec<u8>,
        gfx: &mut crate::graphics::Extractor,
    ) -> (Vec<u8>, Vec<crate::graphics::Image>) {
        if let Some(r) = self.recorder.lock().unwrap().as_mut() {
            let _ = r.output(&b, false);
        }
        if let Some(n) = self.notifier.lock().unwrap().as_mut() {
            let f = n.feed(&b, std::time::Instant::now());
            if !f.is_empty() {
                self.notices.lock().unwrap().extend(f);
            }
        }
        if !b.contains(&0x1b) && !gfx.busy() {
            return (b, vec![]);
        }
        // Erase display / scrollback / full reset drops inline images (they belong to the erased text).
        if b.windows(4).any(|w| w == b"\x1b[2J" || w == b"\x1b[3J")
            || b.windows(2).any(|w| w == b"\x1bc")
        {
            self.images.lock().unwrap().clear();
        }
        gfx.feed(&b)
    }
    pub fn start_recording(
        &self,
        path: &std::path::Path,
        title: &str,
        redact: bool,
    ) -> std::io::Result<()> {
        let sz = self.size();
        *self.recorder.lock().unwrap() = Some(crate::asciicast::Recorder::create(
            path,
            sz.cols as u16,
            sz.rows as u16,
            title,
            redact,
        )?);
        Ok(())
    }
    pub fn stop_recording(&self) -> bool {
        self.recorder
            .lock()
            .unwrap()
            .take()
            .map(|r| r.finish())
            .is_some()
    }
    pub fn is_recording(&self) -> bool {
        self.recorder.lock().unwrap().is_some()
    }
    /// Feed bytes straight into the parser (playback); goes through the same path as backend output.
    pub fn inject(&self, b: Vec<u8>) -> bool {
        self.inject_tx.send(b).is_ok()
    }

    /// Wake the UI (e.g. after a backend state change that produced no output).
    pub fn close(&self) {
        let _ = self.tx.send(BackendMsg::Close);
    }
    pub fn poke(&self) {
        let _ = self.wake_tx.try_send(());
    }

    pub fn write(&self, bytes: impl Into<Vec<u8>>) {
        let _ = self.tx.send(BackendMsg::Input(bytes.into()));
    }

    pub fn size(&self) -> Size {
        *self.size.lock().unwrap()
    }

    pub fn resize(&self, size: Size) {
        if size.cols == 0 || size.rows == 0 {
            return;
        }
        let mut cur = self.size.lock().unwrap();
        if *cur == size {
            return;
        }
        *cur = size;
        self.term.lock().unwrap().resize(size);
        let _ = self.tx.send(BackendMsg::Resize {
            cols: size.cols as u16,
            rows: size.rows as u16,
        });
    }

    pub fn title(&self) -> String {
        self.shared.title.lock().unwrap().clone()
    }
    pub fn foreground_process(&self) -> Option<String> {
        self.fg_probe.lock().unwrap().as_ref().and_then(|f| f())
    }
    pub fn shell_pid(&self) -> Option<u32> {
        self.pid_probe.lock().unwrap().as_ref().and_then(|f| f())
    }

    /// Clear scrollback history, visible viewport, inline images, and OSC 133 command marks.
    pub fn clear_scrollback(&self) {
        {
            let mut t = self.term.lock().unwrap();
            use alacritty_terminal::vte::ansi::{ClearMode, Handler};
            Handler::clear_screen(&mut *t, ClearMode::All);
            Handler::clear_screen(&mut *t, ClearMode::Saved);
            t.grid_mut().clear_history();
            t.scroll_display(alacritty_terminal::grid::Scroll::Bottom);
        }
        self.cmd_marks.lock().unwrap().clear();
        *self.cmd_started_at.lock().unwrap() = None;
        self.images.lock().unwrap().clear();
        self.poke();
    }

    /// True once shell integration emitted OSC 133;B or OSC 7/9;9 (prompt is ready for input).
    pub fn is_shell_prompt_ready(&self) -> bool {
        self.prompt_mark.lock().unwrap().is_some() || self.osc7_cwd.lock().unwrap().is_some()
    }

    /// Plain-text dump of up to `max_lines` from scrollback + visible screen.
    pub fn recent_text(&self, max_lines: usize) -> String {
        let t = self.term.lock().unwrap();
        let g = t.grid();
        let hist = g.history_size();
        let screen = g.screen_lines();
        let total = hist + screen;
        let take = max_lines.min(total.max(1));
        let start_idx = total.saturating_sub(take);
        let first_line = (start_idx as i32) - (hist as i32);
        let end_line = screen as i32;
        let mut lines = Vec::new();
        for l in first_line..end_line {
            let row = &g[Line(l)];
            let mut line = String::new();
            for col in 0..g.columns() {
                let cell = &row[Column(col)];
                if cell
                    .flags
                    .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
                {
                    continue;
                }
                line.push(if cell.c == '\0' { ' ' } else { cell.c });
            }
            lines.push(line.trim_end().to_string());
        }
        // Trim trailing blank screen rows while keeping at least one line.
        while lines.len() > 1 && lines.last().is_some_and(|s| s.is_empty()) {
            lines.pop();
        }
        lines.join("\n")
    }

    /// Plain-text dump of the visible screen (used by headless tests and agent detection).
    pub fn screen_text(&self) -> String {
        let t = self.term.lock().unwrap();
        let g = t.grid();
        let mut out = String::new();
        for l in 0..g.screen_lines() {
            let row = &g[Line(l as i32)];
            let mut line = String::new();
            for col in 0..g.columns() {
                let cell = &row[Column(col)];
                if cell
                    .flags
                    .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
                {
                    continue;
                }
                line.push(if cell.c == '\0' { ' ' } else { cell.c });
            }
            let end = line.trim_end().len();
            line.truncate(end);
            out.push_str(&line);
            out.push('\n');
        }
        out
    }

    /// Whether the active cursor row is an empty coding-agent prompt (`>` / `❯` / `›`) with no
    /// user-entered draft text. Dimmed placeholder text (`Flags::DIM`) and optional box borders
    /// do not count as user input.
    pub fn is_agent_prompt_empty(&self) -> bool {
        let t = self.term.lock().unwrap();
        let g = t.grid();
        let cols = g.columns();
        if cols == 0 {
            return false;
        }
        let cur_line = g.cursor.point.line;
        let cur_col = g.cursor.point.column.0;
        if cur_line.0 < -(g.history_size() as i32) || cur_line.0 >= g.screen_lines() as i32 {
            return false;
        }
        let row = &g[cur_line];
        let mut prompt_col: Option<usize> = None;
        for col in 0..cols {
            let cell = &row[Column(col)];
            if cell
                .flags
                .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
            {
                continue;
            }
            let ch = if cell.c == '\0' { ' ' } else { cell.c };
            if ch.is_whitespace() || matches!(ch, '│' | '┃' | '▎' | '▍') {
                continue;
            }
            if matches!(ch, '>' | '❯' | '›') {
                prompt_col = Some(col);
            }
            break;
        }
        let Some(pcol) = prompt_col else {
            return false;
        };
        if cur_col > pcol.saturating_add(2) {
            return false;
        }
        for col in (pcol + 1)..cols {
            let cell = &row[Column(col)];
            if cell
                .flags
                .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
            {
                continue;
            }
            let ch = if cell.c == '\0' { ' ' } else { cell.c };
            if ch.is_whitespace() || cell.flags.contains(Flags::DIM) {
                continue;
            }
            // Allow a right-hand box border (e.g. `│` at the edge of a prompt box) if nothing
            // non-dim follows it.
            if matches!(ch, '│' | '┃') {
                let only_trailing_ws = ((col + 1)..cols).all(|rc| {
                    let c = &row[Column(rc)];
                    let rch = if c.c == '\0' { ' ' } else { c.c };
                    rch.is_whitespace()
                });
                if only_trailing_ws {
                    continue;
                }
            }
            return false;
        }
        true
    }
}

/// Smart case (PRD 3.2): a pattern without upper-case letters matches case-insensitively.
pub fn smart_case(p: &str) -> String {
    if p.chars().any(|c| c.is_uppercase()) {
        p.to_string()
    } else {
        format!("(?i){p}")
    }
}

/// Regex search over screen + scrollback. Returns the match as ((line, col), (line, col)) in grid
/// coordinates (negative lines = scrollback). `from` is where the previous match started.
pub fn search<L: alacritty_terminal::event::EventListener>(
    term: &Term<L>,
    pattern: &str,
    from: Option<(i32, usize)>,
    forward: bool,
) -> Option<((i32, usize), (i32, usize))> {
    use alacritty_terminal::index::{Direction, Point, Side};
    use alacritty_terminal::term::search::RegexSearch;
    if pattern.is_empty() {
        return None;
    }
    let mut re = RegexSearch::new(&smart_case(pattern)).ok()?;
    let g = term.grid();
    let origin = match from {
        Some((l, c)) => {
            let p = Point::new(Line(l), Column(c));
            if forward {
                p.add(g, alacritty_terminal::index::Boundary::None, 1)
            } else {
                p.sub(g, alacritty_terminal::index::Boundary::None, 1)
            }
        }
        None => {
            if forward {
                Point::new(g.topmost_line(), Column(0))
            } else {
                Point::new(g.bottommost_line(), Column(g.columns() - 1))
            }
        }
    };
    let m = term.search_next(
        &mut re,
        origin,
        if forward {
            Direction::Right
        } else {
            Direction::Left
        },
        Side::Left,
        None,
    )?;
    Some((
        (m.start().line.0, m.start().column.0),
        (m.end().line.0, m.end().column.0),
    ))
}

/// Options for full-buffer terminal search (`search_all`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SearchOpts {
    pub regex: bool,
    pub case_sensitive: bool,
    pub whole_word: bool,
}

/// A single match returned by [`search_all`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SearchMatch {
    /// Inclusive start `(grid_line, col)` where negative `grid_line` is scrollback.
    pub start: (i32, usize),
    /// Inclusive end `(grid_line, col)`.
    pub end: (i32, usize),
}

/// Search across the entire terminal buffer (scrollback + visible screen), returning up to
/// `max_matches` ordered matches in grid coordinates.
pub fn search_all<L: alacritty_terminal::event::EventListener>(
    term: &Term<L>,
    query: &str,
    opts: SearchOpts,
    max_matches: usize,
) -> Result<Vec<SearchMatch>, String> {
    if query.is_empty() || max_matches == 0 {
        return Ok(Vec::new());
    }
    let mut pat = if opts.regex {
        query.to_string()
    } else {
        regex::escape(query)
    };
    if opts.whole_word {
        pat = format!(r"\b(?:{pat})\b");
    }
    if !opts.case_sensitive {
        pat = format!("(?i){pat}");
    }
    let re = regex::Regex::new(&pat).map_err(|e| e.to_string())?;

    let g = term.grid();
    let cols = g.columns();
    let top = g.topmost_line().0;
    let bottom = g.bottommost_line().0;
    let mut matches = Vec::new();
    let mut line_str = String::with_capacity(cols);
    // (byte_start, start_col, inclusive_end_col) per logical character on the current line.
    let mut char_spans: Vec<(usize, usize, usize)> = Vec::with_capacity(cols);

    'lines: for line_idx in top..=bottom {
        line_str.clear();
        char_spans.clear();
        let row = &g[Line(line_idx)];
        for col in 0..cols {
            let cell = &row[Column(col)];
            if cell
                .flags
                .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
            {
                continue;
            }
            let ch = if cell.c == '\0' { ' ' } else { cell.c };
            let end_col = if cell.flags.contains(Flags::WIDE_CHAR) && col + 1 < cols {
                col + 1
            } else {
                col
            };
            char_spans.push((line_str.len(), col, end_col));
            line_str.push(ch);
        }
        let trimmed_len = line_str.trim_end().len();
        if trimmed_len == 0 {
            continue;
        }
        line_str.truncate(trimmed_len);
        let valid_chars = char_spans.partition_point(|&(bs, _, _)| bs < trimmed_len);
        char_spans.truncate(valid_chars);

        for m in re.find_iter(&line_str) {
            if m.start() == m.end() {
                continue;
            }
            let start_idx = char_spans.partition_point(|&(bs, _, _)| bs < m.start());
            let end_idx = char_spans.partition_point(|&(bs, _, _)| bs < m.end());
            if start_idx >= char_spans.len() || end_idx == 0 {
                continue;
            }
            let start_col = char_spans[start_idx].1;
            let end_col = char_spans[end_idx - 1].2;
            matches.push(SearchMatch {
                start: (line_idx, start_col),
                end: (line_idx, end_col),
            });
            if matches.len() >= max_matches {
                break 'lines;
            }
        }
    }

    Ok(matches)
}

/// Selection hit test; `block` = rectangular (Alt+drag) selection.
pub fn in_selection(
    sel: Option<((i32, usize), (i32, usize))>,
    p: (i32, usize),
    block: bool,
) -> bool {
    let Some((a, b)) = sel else { return false };
    if block {
        let (l0, l1) = (a.0.min(b.0), a.0.max(b.0));
        let (c0, c1) = (a.1.min(b.1), a.1.max(b.1));
        return p.0 >= l0 && p.0 <= l1 && p.1 >= c0 && p.1 <= c1;
    }
    let (s, e) = if a <= b { (a, b) } else { (b, a) };
    p >= s && p <= e
}

/// Plain-text URL under column `col` of `line` (one char per column). Returns (start, end_exclusive, url).
pub fn url_at(line: &str, col: usize) -> Option<(usize, usize, String)> {
    for (a, b, mut url) in find_url_spans(line) {
        if col >= a && col < b {
            if url.starts_with("www.") {
                url = format!("https://{url}");
            }
            return Some((a, b, url));
        }
    }
    None
}

fn find_url_spans(line: &str) -> Vec<(usize, usize, String)> {
    static RE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r#"(?:https?|ftp|file)://[^\s<>"'`|]+|www\.[A-Za-z0-9-]+\.[^\s<>"'`|]+"#)
            .unwrap()
    });
    let mut out = Vec::new();
    for m in RE.find_iter(line) {
        if m.as_str().starts_with("www.") && m.start() > 0 {
            let prev = line[..m.start()].chars().next_back().unwrap_or(' ');
            if prev.is_alphanumeric() || matches!(prev, '_' | '.' | '-' | '/') {
                continue;
            }
        }
        let a = line[..m.start()].chars().count();
        let mut url = m.as_str().to_string();
        // trailing punctuation is usually prose, keep balanced closing parens/brackets
        while let Some(c) = url.chars().last() {
            let unbalanced_paren = c == ')' && url.matches('(').count() < url.matches(')').count();
            let unbalanced_bracket =
                c == ']' && url.matches('[').count() < url.matches(']').count();
            if ".,;:!?'\"".contains(c) || unbalanced_paren || unbalanced_bracket || c == '>' {
                url.pop();
            } else {
                break;
            }
        }
        if let Some(after_scheme) = url.split_once("://").map(|(_, rest)| rest) {
            if after_scheme.is_empty() {
                continue;
            }
        }
        let len = url.chars().count();
        if len > 0 {
            out.push((a, a + len, url));
        }
    }
    out
}

/// Detected file path (with optional `:line` and `:line:col`) at a column in a terminal line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathHit {
    pub start: usize,
    pub end: usize, // exclusive col index
    pub path: String,
    pub line: Option<u32>,
    pub col: Option<u32>,
}

fn is_path_delimiter(c: char) -> bool {
    matches!(
        c,
        ' ' | '\t'
            | '\n'
            | '\r'
            | '('
            | ')'
            | '['
            | ']'
            | '{'
            | '}'
            | '<'
            | '>'
            | '\''
            | '"'
            | '`'
            | '='
            | ','
            | ';'
            | '|'
    )
}

fn split_path_line_col(raw: &str) -> (&str, Option<u32>, Option<u32>) {
    // Support GitHub / Markdown style `#L<line>`, `#L<line>-L<end>`, `#L<line>C<col>`.
    if let Some((body, frag)) = raw.rsplit_once('#') {
        if !body.is_empty() {
            if let Some(rest) = frag.strip_prefix('L').or_else(|| frag.strip_prefix('l')) {
                let first_seg = rest.split('-').next().unwrap_or(rest);
                let (line_part, col_part) = first_seg
                    .split_once('C')
                    .or_else(|| first_seg.split_once('c'))
                    .map(|(l, c)| (l, Some(c)))
                    .unwrap_or((first_seg, None));
                if !line_part.is_empty() && line_part.bytes().all(|b| b.is_ascii_digit()) {
                    if let Ok(line_no) = line_part.parse::<u32>() {
                        let col_no = col_part
                            .filter(|c| !c.is_empty() && c.bytes().all(|b| b.is_ascii_digit()))
                            .and_then(|c| c.parse::<u32>().ok());
                        return (body, Some(line_no), col_no);
                    }
                }
            }
        }
    }
    let b = raw.as_bytes();
    let min_colon =
        if b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b[2] == b'\\' || b[2] == b'/')
        {
            2
        } else {
            0
        };
    if let Some(i2) = raw.rfind(':') {
        if i2 >= min_colon {
            let tail2 = &raw[i2 + 1..];
            if !tail2.is_empty() && tail2.bytes().all(|c| c.is_ascii_digit()) {
                if let Ok(n2) = tail2.parse::<u32>() {
                    let before2 = &raw[..i2];
                    if let Some(i1) = before2.rfind(':') {
                        if i1 >= min_colon {
                            let tail1 = &before2[i1 + 1..];
                            if !tail1.is_empty() && tail1.bytes().all(|c| c.is_ascii_digit()) {
                                if let Ok(n1) = tail1.parse::<u32>() {
                                    return (&raw[..i1], Some(n1), Some(n2));
                                }
                            }
                        }
                    }
                    return (before2, Some(n2), None);
                }
            }
        }
    }
    (raw, None, None)
}

fn is_valid_path_body(path_part: &str, has_line: bool) -> bool {
    if path_part.is_empty() || path_part.contains("://") {
        return false;
    }
    let b = path_part.as_bytes();
    // Windows drive path: C:\... or C:/...
    if b.len() >= 4 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b[2] == b'\\' || b[2] == b'/')
    {
        let rest = &path_part[3..];
        return !rest.is_empty() && rest.chars().any(|c| c != '\\' && c != '/');
    }
    // Home path: ~/...
    if let Some(rest) = path_part.strip_prefix("~/") {
        return !rest.is_empty() && rest.chars().any(|c| c != '/');
    }
    // Explicit relative path: ./... or ../...
    if let Some(rest) = path_part
        .strip_prefix("./")
        .or_else(|| path_part.strip_prefix("../"))
    {
        return !rest.is_empty() && rest.chars().any(|c| c != '/' && c != '.');
    }
    // Absolute Unix path: /...
    if let Some(rest) = path_part.strip_prefix('/') {
        if rest.starts_with('/') {
            return false;
        }
        if !rest.chars().any(|c| c.is_alphanumeric()) {
            return false;
        }
        return rest.contains('/') || rest.chars().count() >= 2;
    }
    // Bare relative path: dir/file.ext or dir/file:line
    if !path_part.contains('/')
        || path_part.starts_with('/')
        || path_part.ends_with('/')
        || path_part.contains("//")
    {
        return false;
    }
    if !path_part.bytes().any(|c| c.is_ascii_alphabetic()) {
        return false;
    }
    if has_line {
        return true;
    }
    let last_seg = path_part.rsplit('/').next().unwrap_or("");
    if let Some((stem, ext)) = last_seg.rsplit_once('.') {
        !stem.is_empty()
            && !ext.is_empty()
            && ext.len() <= 16
            && ext.bytes().all(|c| c.is_ascii_alphanumeric())
    } else {
        false
    }
}

fn find_paths(line: &str, url_spans: &[(usize, usize, String)]) -> Vec<(PathHit, String)> {
    let mut results = Vec::new();
    let mut byte_idx = 0;
    let bytes = line.as_bytes();
    while byte_idx < bytes.len() {
        // Skip delimiter characters.
        let ch = line[byte_idx..].chars().next().unwrap();
        if is_path_delimiter(ch) {
            byte_idx += ch.len_utf8();
            continue;
        }
        let chunk_start = byte_idx;
        while byte_idx < bytes.len() {
            let c = line[byte_idx..].chars().next().unwrap();
            if is_path_delimiter(c) {
                break;
            }
            byte_idx += c.len_utf8();
        }
        let chunk_end = byte_idx;
        let chunk = &line[chunk_start..chunk_end];
        if chunk.contains("://") {
            continue;
        }

        // Split chunk on ':' while keeping Windows drive prefixes (`C:\`, `C:/`) and `:line[:col]` intact.
        let mut parts: Vec<(usize, usize)> = Vec::new();
        let mut p_start = 0;
        for (rel, b) in chunk.bytes().enumerate() {
            if b == b':' {
                parts.push((p_start, rel));
                p_start = rel + 1;
            }
        }
        parts.push((p_start, chunk.len()));

        let mut i = 0;
        while i < parts.len() {
            let cand_start = parts[i].0;
            let mut cand_end = parts[i].1;
            let first_part = &chunk[parts[i].0..parts[i].1];
            // Merge Windows drive letter with `\...` or `/...`.
            if first_part.len() == 1
                && first_part.as_bytes()[0].is_ascii_alphabetic()
                && i + 1 < parts.len()
            {
                let next_part = &chunk[parts[i + 1].0..parts[i + 1].1];
                if next_part.starts_with('\\') || next_part.starts_with('/') {
                    i += 1;
                    cand_end = parts[i].1;
                }
            }
            // Attach up to two numeric `:line` / `:col` suffixes.
            for _ in 0..2 {
                if i + 1 >= parts.len() {
                    break;
                }
                let next_raw = &chunk[parts[i + 1].0..parts[i + 1].1];
                let next_trimmed = next_raw.trim_end_matches(|c: char| ".,;:!?'\"".contains(c));
                if !next_trimmed.is_empty()
                    && next_trimmed.bytes().all(|c| c.is_ascii_digit())
                    && next_trimmed.parse::<u32>().is_ok()
                {
                    i += 1;
                    cand_end = parts[i].0 + next_trimmed.len();
                    if next_trimmed.len() < next_raw.len() {
                        break;
                    }
                } else {
                    break;
                }
            }
            // Strip trailing prose punctuation.
            let mut raw = &chunk[cand_start..cand_end];
            raw = raw.trim_end_matches(|c: char| ".,;:!?'\"".contains(c));
            if !raw.is_empty() {
                let abs_start_byte = chunk_start + cand_start;
                let abs_end_byte = abs_start_byte + raw.len();
                let start_col = line[..abs_start_byte].chars().count();
                let end_col = line[..abs_end_byte].chars().count();
                let overlaps_url = url_spans
                    .iter()
                    .any(|&(us, ue, _)| us < end_col && start_col < ue);
                if !overlaps_url {
                    let (path_body, line_no, col_no) = split_path_line_col(raw);
                    if is_valid_path_body(path_body, line_no.is_some()) {
                        results.push((
                            PathHit {
                                start: start_col,
                                end: end_col,
                                path: path_body.to_string(),
                                line: line_no,
                                col: col_no,
                            },
                            raw.to_string(),
                        ));
                    }
                }
            }
            i += 1;
        }
    }
    results
}

/// Detect a file path (with optional `:line` and `:line:col`) at column `col` of `line`,
/// ignoring URLs (`http://...`, `https://...`, `ftp://...`, `file://...`, `www....`).
pub fn path_at(line: &str, col: usize) -> Option<PathHit> {
    let urls = find_url_spans(line);
    if urls.iter().any(|&(a, b, _)| col >= a && col < b) {
        return None;
    }
    for (hit, _) in find_paths(line, &urls) {
        if col >= hit.start && col < hit.end {
            return Some(hit);
        }
    }
    None
}

/// Token category extracted by [`extract_hints`] for quick-select mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HintKind {
    Url,
    Ip,
    Uuid,
    Path,
    Hash,
}

/// A single selectable hint token on the visible terminal screen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HintItem {
    pub row: usize,
    pub start_col: usize,
    pub end_col: usize, // exclusive char/col index in visible_lines[row]
    pub text: String,
    pub label: String,
    pub kind: HintKind,
}

/// Generate `count` prefix-free ergonomic home-row hint labels.
fn assign_hint_labels(count: usize) -> Vec<String> {
    const ALPHABET: &[char] = &[
        'a', 's', 'd', 'f', 'j', 'k', 'l', 'g', 'h', 'e', 'w', 'r', 't', 'u', 'i', 'o', 'p', 'c',
        'v', 'n', 'm',
    ];
    if count == 0 {
        return Vec::new();
    }
    let mut leaves: Vec<String> = ALPHABET.iter().map(|c| c.to_string()).collect();
    while leaves.len() < count {
        let min_len = leaves.iter().map(|s| s.len()).min().unwrap_or(1);
        let idx = leaves.iter().rposition(|s| s.len() == min_len).unwrap();
        let prefix = leaves.remove(idx);
        for &ch in ALPHABET {
            let mut s = String::with_capacity(prefix.len() + 1);
            s.push_str(&prefix);
            s.push(ch);
            leaves.push(s);
        }
    }
    leaves.truncate(count);
    leaves
}

/// Extract non-overlapping quick-select tokens (URLs, UUIDs, IPv4s, file paths, git/container hashes)
/// from visible terminal lines and assign prefix-free ergonomic keyboard labels.
pub fn extract_hints(visible_lines: &[String]) -> Vec<HintItem> {
    static UUID_RE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(
            r"\b[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}\b",
        )
        .unwrap()
    });
    static IP_RE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"\b(\d{1,3})\.(\d{1,3})\.(\d{1,3})\.(\d{1,3})(?::(\d{1,5}))?\b")
            .unwrap()
    });
    static HASH_RE: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new(r"\b[0-9a-f]{7,40}\b").unwrap());

    let mut items: Vec<HintItem> = Vec::new();

    for (row, line) in visible_lines.iter().enumerate() {
        let mut row_items: Vec<HintItem> = Vec::new();
        let try_push = |row_items: &mut Vec<HintItem>,
                        start_col: usize,
                        end_col: usize,
                        text: String,
                        kind: HintKind| {
            if start_col >= end_col {
                return;
            }
            if row_items
                .iter()
                .any(|e| e.start_col < end_col && start_col < e.end_col)
            {
                return;
            }
            row_items.push(HintItem {
                row,
                start_col,
                end_col,
                text,
                label: String::new(),
                kind,
            });
        };

        // Priority 1: Url
        let urls = find_url_spans(line);
        for &(a, b, ref url) in &urls {
            try_push(&mut row_items, a, b, url.clone(), HintKind::Url);
        }

        // Priority 2: Uuid
        for m in UUID_RE.find_iter(line) {
            let a = line[..m.start()].chars().count();
            let b = line[..m.end()].chars().count();
            try_push(&mut row_items, a, b, m.as_str().to_string(), HintKind::Uuid);
        }

        // Priority 3: Ip (valid IPv4 octets 0..=255 with optional valid :port)
        let bytes = line.as_bytes();
        for caps in IP_RE.captures_iter(line) {
            let m = caps.get(0).unwrap();
            if (m.start() > 0 && bytes[m.start() - 1] == b'.')
                || (m.end() < bytes.len() && bytes[m.end()] == b'.')
            {
                continue;
            }
            let octets_ok = (1..=4).all(|i| {
                caps.get(i)
                    .and_then(|g| g.as_str().parse::<u8>().ok())
                    .is_some()
            });
            if !octets_ok {
                continue;
            }
            let end_byte = if let Some(port_m) = caps.get(5) {
                if port_m.as_str().parse::<u16>().is_ok() {
                    m.end()
                } else {
                    // Drop invalid port (> 65535), keep valid IPv4 address.
                    caps.get(4).unwrap().end()
                }
            } else {
                m.end()
            };
            let a = line[..m.start()].chars().count();
            let b = line[..end_byte].chars().count();
            try_push(
                &mut row_items,
                a,
                b,
                line[m.start()..end_byte].to_string(),
                HintKind::Ip,
            );
        }

        // Priority 4: Path
        for (hit, raw_text) in find_paths(line, &urls) {
            try_push(&mut row_items, hit.start, hit.end, raw_text, HintKind::Path);
        }

        // Priority 5: Hash (7..=40 lowercase hex containing both ASCII digit and a..=f)
        for m in HASH_RE.find_iter(line) {
            let s = m.as_str();
            if s.bytes().any(|b| b.is_ascii_digit())
                && s.bytes().any(|b| (b'a'..=b'f').contains(&b))
            {
                let a = line[..m.start()].chars().count();
                let b = line[..m.end()].chars().count();
                try_push(&mut row_items, a, b, s.to_string(), HintKind::Hash);
            }
        }

        row_items.sort_by_key(|item| item.start_col);
        items.extend(row_items);
    }

    let labels = assign_hint_labels(items.len());
    for (item, label) in items.iter_mut().zip(labels) {
        item.label = label;
    }
    items
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn osc_scan() {
        let b = b"ab\x1b]0;t\x07cd\x1b]133;B\x07ef";
        let (s, e, k, p) = find_osc(b).unwrap();
        assert_eq!((k, p), (b'1', &b"B"[..]));
        assert_eq!(&b[s..e], b"\x1b]133;B\x07");
        let (_, _, k7, p7) = find_osc(b"x\x1b]7;file://h/tmp/a b\x07y").unwrap();
        assert_eq!((k7, p7), (b'7', &b"file://h/tmp/a b"[..]));
        let (_, _, kc, pc) = find_osc(b"x\x1b]9;9;\"C:\\Users\"\x1b\\y").unwrap();
        assert_eq!((kc, pc), (b'c', &b"\"C:\\Users\""[..]));
        let b = b"\x1b]9;4;1;-1\x1b\\";
        let (_, _, k, p) = find_osc(b).unwrap();
        assert_eq!((k, p), (b'9', &b"4;1;-1"[..]));
    }

    #[test]
    fn osc52_store_and_load_reach_listener() {
        let (sess, out, rx) = Session::new(Size { cols: 40, rows: 5 });
        // "hello" = aGVsbG8=
        out.send(b"\x1b]52;c;aGVsbG8=\x07\x1b]52;c;?\x07".to_vec())
            .unwrap();
        let t0 = std::time::Instant::now();
        while sess.shared.clip_load.lock().unwrap().is_empty() && t0.elapsed().as_secs() < 3 {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(
            *sess.shared.clip_store.lock().unwrap(),
            vec!["hello".to_string()]
        );
        let f = sess.shared.clip_load.lock().unwrap().pop().unwrap();
        let reply = f("hi");
        assert!(reply.starts_with("\x1b]52;c;aGk="), "{reply:?}");
        // nothing is sent back by the terminal itself (reads are answered only by the UI)
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn osc52_policy() {
        assert_eq!(osc52_write_decision("allow", 10), ClipDecision::Allow);
        assert_eq!(osc52_write_decision("ask", 10), ClipDecision::Ask);
        assert_eq!(osc52_write_decision("deny", 10), ClipDecision::Deny);
        assert_eq!(
            osc52_write_decision("allow", OSC52_MAX + 1),
            ClipDecision::Allow
        );
        assert!(osc52_is_large(OSC52_MAX + 1));
        assert!(!osc52_is_large(OSC52_MAX));
    }

    #[test]
    fn url_detection() {
        let l = "see https://example.com/a_(b)?x=1, or www.rust-lang.org. done";
        let (a, b, u) = url_at(l, 6).unwrap();
        assert_eq!((a, u.as_str()), (4, "https://example.com/a_(b)?x=1"));
        assert_eq!(b, 4 + u.chars().count());
        assert_eq!(url_at(l, 40).unwrap().2, "https://www.rust-lang.org");
        assert!(url_at(l, 0).is_none());
        assert!(url_at("中文 http://x.cn/路径 尾", 4)
            .unwrap()
            .2
            .starts_with("http://x.cn/"));
    }

    #[test]
    fn block_selection_hit_test() {
        let sel = Some(((0, 5), (2, 2)));
        assert!(in_selection(sel, (1, 3), true));
        assert!(!in_selection(sel, (1, 6), true));
        assert!(in_selection(sel, (1, 6), false)); // linear selection covers the whole middle line
        assert!(!in_selection(sel, (0, 1), false));
    }

    #[test]
    fn regex_search_smart_case_and_direction() {
        let (sess, out, _rx) = Session::new(Size { cols: 30, rows: 4 });
        out.send(b"alpha Foo\r\nbeta foo\r\ngamma FOO\r\n".to_vec())
            .unwrap();
        std::thread::sleep(std::time::Duration::from_millis(200));
        let t = sess.term.lock().unwrap();
        let a = search(&*t, "foo", None, true).unwrap();
        let b = search(&*t, "foo", Some(a.0), true).unwrap();
        assert!(b.0 > a.0, "{a:?} {b:?}");
        // smart case: "Foo" only matches the exact case
        let only: Vec<_> = {
            let mut v = vec![];
            let mut at = None;
            for _ in 0..4 {
                let Some(m) = search(&*t, "Foo", at, true) else {
                    break;
                };
                if v.contains(&m) {
                    break;
                }
                at = Some(m.0);
                v.push(m);
            }
            v
        };
        assert_eq!(only.len(), 1);
        assert_eq!(only[0], ((0, 6), (0, 8)));
        // backwards from the end finds the last one
        assert_eq!(search(&*t, "foo", None, false).unwrap().0 .0, 2);
        assert_eq!(smart_case("abc"), "(?i)abc");
    }

    #[test]
    fn search_all_literal_regex_case_and_whole_word() {
        let (sess, out, _rx) = Session::new(Size { cols: 40, rows: 3 });
        // Emit 5 lines into a 3-row terminal so lines 0..2 scroll into negative scrollback lines.
        let payload = b"line0 foo.bar foobar\r\nline1 Foo foo\r\nline2 \xe4\xb8\xad\xe6\x96\x87 foo\r\nline3 bar foo_1\r\nline4 FOO";
        out.send(payload.to_vec()).unwrap();
        let t0 = Instant::now();
        while sess.bytes.load(Ordering::Relaxed) < payload.len() as u64 && t0.elapsed().as_secs() < 3
        {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let t = sess.term.lock().unwrap();

        // Empty query or zero max_matches returns empty Ok.
        assert_eq!(
            search_all(&*t, "", SearchOpts::default(), 100).unwrap(),
            vec![]
        );
        assert_eq!(
            search_all(&*t, "foo", SearchOpts::default(), 0).unwrap(),
            vec![]
        );

        // Literal mode escapes regex metacharacters (`foo.bar` matches literal dot only).
        let lit = search_all(&*t, "foo.bar", SearchOpts::default(), 100).unwrap();
        assert_eq!(lit.len(), 1);
        assert!(lit[0].start.0 < 0, "expected scrollback line: {lit:?}");
        assert_eq!(lit[0].start.1, 6);
        assert_eq!(lit[0].end.1, 12);

        // Case-insensitive whole-word matches `foo` / `Foo` / `FOO` (not `foobar` or `foo_1`).
        let ww = search_all(
            &*t,
            "foo",
            SearchOpts {
                regex: false,
                case_sensitive: false,
                whole_word: true,
            },
            100,
        )
        .unwrap();
        // Matches: line0 (`foo` before `.`), line1 (`Foo`, `foo`), line2 (`foo`), line4 (`FOO`) = 5.
        assert_eq!(ww.len(), 5, "{ww:?}");

        // Case-sensitive whole-word matches only exact `Foo`.
        let cs = search_all(
            &*t,
            "Foo",
            SearchOpts {
                regex: false,
                case_sensitive: true,
                whole_word: true,
            },
            100,
        )
        .unwrap();
        assert_eq!(cs.len(), 1, "{cs:?}");
        assert_eq!(cs[0].start.1, 6);
        assert_eq!(cs[0].end.1, 8);

        // Wide CJK match covers both cell columns of each wide char (`中文` at cols 6..=9).
        let cjk = search_all(&*t, "中文", SearchOpts::default(), 100).unwrap();
        assert_eq!(cjk.len(), 1, "{cjk:?}");
        assert_eq!(cjk[0].start.1, 6);
        assert_eq!(cjk[0].end.1, 9);

        // Regex mode works and respects max_matches cap.
        let rx_hits = search_all(
            &*t,
            r"line\d",
            SearchOpts {
                regex: true,
                case_sensitive: true,
                whole_word: false,
            },
            3,
        )
        .unwrap();
        assert_eq!(rx_hits.len(), 3);
        assert!(rx_hits[0].start.0 < 0);

        // Invalid regex returns Err.
        let err = search_all(
            &*t,
            "[unclosed",
            SearchOpts {
                regex: true,
                ..SearchOpts::default()
            },
            100,
        );
        assert!(err.is_err());
    }

    #[test]
    fn extract_hints_detects_urls_ips_uuids_paths_hashes_and_prefix_free_labels() {
        let lines = vec![
            "see https://192.168.1.1:8080/a/b.rs, and www.rust-lang.org.".to_string(),
            "id 550e8400-e29b-41d4-a716-446655440000 ip 10.20.30.40:5432 bad 999.999.1.1"
                .to_string(),
            "file /var/log/nginx/error.log:42 and ~/config.toml and ./run.sh and src/main.rs:128:4"
                .to_string(),
            "commit a1b2c3d4e5f6 deadbeef 12345678".to_string(),
        ];
        let hints = extract_hints(&lines);

        // URL wins over embedded IP and path.
        assert!(hints
            .iter()
            .any(|h| h.kind == HintKind::Url && h.text == "https://192.168.1.1:8080/a/b.rs"));
        assert!(hints
            .iter()
            .any(|h| h.kind == HintKind::Url && h.text == "www.rust-lang.org"));
        assert!(!hints
            .iter()
            .any(|h| h.kind == HintKind::Ip && h.text.starts_with("192.168.1.1")));

        // UUID wins over hex chunks inside it.
        assert!(hints
            .iter()
            .any(|h| h.kind == HintKind::Uuid && h.text == "550e8400-e29b-41d4-a716-446655440000"));
        assert!(!hints
            .iter()
            .any(|h| h.kind == HintKind::Hash && h.text == "550e8400"));

        // Valid IP with port matched; bogus 999.999.1.1 rejected.
        assert!(hints
            .iter()
            .any(|h| h.kind == HintKind::Ip && h.text == "10.20.30.40:5432"));
        assert!(!hints.iter().any(|h| h.text.contains("999.999")));

        // Paths detected with line/col intact and prose punctuation trimmed.
        for expected in [
            "/var/log/nginx/error.log:42",
            "~/config.toml",
            "./run.sh",
            "src/main.rs:128:4",
        ] {
            assert!(
                hints
                    .iter()
                    .any(|h| h.kind == HintKind::Path && h.text == expected),
                "missing path {expected} in {hints:?}"
            );
        }

        // Hash matches digit+hexletter, rejects pure letters (`deadbeef`) and pure digits (`12345678`).
        assert!(hints
            .iter()
            .any(|h| h.kind == HintKind::Hash && h.text == "a1b2c3d4e5f6"));
        assert!(!hints.iter().any(|h| h.text == "deadbeef"));
        assert!(!hints.iter().any(|h| h.text == "12345678"));

        // Every hint span matches the substring in its row.
        for h in &hints {
            let sub: String = lines[h.row]
                .chars()
                .skip(h.start_col)
                .take(h.end_col - h.start_col)
                .collect();
            assert_eq!(sub, h.text);
        }

        // Large screen (> 21 tokens) produces strictly prefix-free labels.
        let many_lines: Vec<String> = (0..35)
            .map(|i| format!("host 10.0.0.{i} hash a1b2c3{i:02}"))
            .collect();
        let many = extract_hints(&many_lines);
        assert!(many.len() >= 70, "got {}", many.len());
        for (i, a) in many.iter().enumerate() {
            assert!(!a.label.is_empty());
            for (j, b) in many.iter().enumerate() {
                if i != j {
                    assert!(
                        !b.label.starts_with(&a.label),
                        "label {:?} is a prefix of {:?}",
                        a.label,
                        b.label
                    );
                }
            }
        }
    }

    #[test]
    fn path_at_parses_paths_lines_and_cols_ignoring_urls() {
        let l1 = "error at /var/log/nginx/error.log:42, see ~/config.toml";
        let h1 = path_at(l1, 12).unwrap();
        assert_eq!(h1.path, "/var/log/nginx/error.log");
        assert_eq!(h1.line, Some(42));
        assert_eq!(h1.col, None);
        assert_eq!(
            &l1[h1.start..h1.end],
            "/var/log/nginx/error.log:42"
        );

        let h2 = path_at(l1, 44).unwrap();
        assert_eq!(h2.path, "~/config.toml");
        assert_eq!(h2.line, None);
        assert_eq!(h2.col, None);

        let l2 = "run ./run.sh or ../foo.rs:10:5 and src/main.rs:128:4";
        let h3 = path_at(l2, 5).unwrap();
        assert_eq!(h3.path, "./run.sh");
        assert_eq!((h3.line, h3.col), (None, None));

        let h4 = path_at(l2, 20).unwrap();
        assert_eq!(h4.path, "../foo.rs");
        assert_eq!((h4.line, h4.col), (Some(10), Some(5)));

        let h5 = path_at(l2, 40).unwrap();
        assert_eq!(h5.path, "src/main.rs");
        assert_eq!((h5.line, h5.col), (Some(128), Some(4)));

        // Windows drive path with line & optional col.
        let l3 = r"open C:\foo\bar.rs:12 or D:\a\b.txt:7:3";
        let hw1 = path_at(l3, 8).unwrap();
        assert_eq!(hw1.path, r"C:\foo\bar.rs");
        assert_eq!((hw1.line, hw1.col), (Some(12), None));

        let hw2 = path_at(l3, 28).unwrap();
        assert_eq!(hw2.path, r"D:\a\b.txt");
        assert_eq!((hw2.line, hw2.col), (Some(7), Some(3)));

        // URLs must be ignored by path_at.
        let l4 = "visit http://example.com/foo/bar.rs:10 and https://x.dev/a/b";
        assert!(path_at(l4, 10).is_none());
        assert!(path_at(l4, 28).is_none());
        assert!(path_at(l4, 55).is_none());
    }

    #[test]
    fn osc133_command_marks_track_a_b_c_d_and_clear_scrollback() {
        let (sess, out, _rx) = Session::new(Size { cols: 40, rows: 4 });
        // Command 1: full A -> B -> C -> output -> D;0
        out.send(
            b"\x1b]133;A\x07$ \x1b]133;B\x07echo hi\r\n\x1b]133;C\x07hi\r\nline2\r\n\x1b]133;D;0\x07"
                .to_vec(),
        )
        .unwrap();
        // Wait for command 1 completion.
        let t0 = Instant::now();
        while sess.exit_seq.load(Ordering::Relaxed) < 1 && t0.elapsed().as_secs() < 3 {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }

        // Command 2: scrolls into history and exits with non-zero code (127).
        out.send(
            b"\x1b]133;A\x07$ \x1b]133;B\x07badcmd\r\n\x1b]133;C\x07out1\r\nout2\r\nout3\r\n\x1b]133;D;127\x07"
                .to_vec(),
        )
        .unwrap();
        let t1 = Instant::now();
        while sess.exit_seq.load(Ordering::Relaxed) < 2 && t1.elapsed().as_secs() < 3 {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }

        // Command 3: starts directly at C without A/B (tests fallback creation).
        out.send(b"\x1b]133;C\x07direct\r\n\x1b]133;D;2\x07".to_vec())
            .unwrap();
        let t2 = Instant::now();
        while sess.exit_seq.load(Ordering::Relaxed) < 3 && t2.elapsed().as_secs() < 3 {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }

        {
            let marks = sess.cmd_marks.lock().unwrap();
            assert_eq!(marks.len(), 3, "{marks:?}");

            assert_eq!(marks[0].prompt_abs_line, 0);
            assert_eq!(marks[0].output_start_abs_line, Some(1));
            assert_eq!(marks[0].end_abs_line, Some(3));
            assert_eq!(marks[0].exit_code, Some(0));
            assert!(marks[0].duration_ms.is_some());

            assert_eq!(marks[1].prompt_abs_line, 3);
            assert_eq!(marks[1].output_start_abs_line, Some(4));
            assert_eq!(marks[1].end_abs_line, Some(7));
            assert_eq!(marks[1].exit_code, Some(127));
            assert!(marks[1].duration_ms.is_some());

            assert_eq!(marks[2].prompt_abs_line, 7);
            assert_eq!(marks[2].output_start_abs_line, Some(7));
            assert_eq!(marks[2].end_abs_line, Some(8));
            assert_eq!(marks[2].exit_code, Some(2));
            assert!(marks[2].duration_ms.is_some());
        }

        // Scroll up into history first, then clear_scrollback should reset everything.
        {
            let mut t = sess.term.lock().unwrap();
            assert!(t.grid().history_size() > 0);
            t.scroll_display(alacritty_terminal::grid::Scroll::Delta(2));
            assert!(t.grid().display_offset() > 0);
        }

        sess.clear_scrollback();

        {
            let t = sess.term.lock().unwrap();
            assert_eq!(t.grid().history_size(), 0);
            assert_eq!(t.grid().display_offset(), 0);
        }
        assert!(sess.cmd_marks.lock().unwrap().is_empty());
        assert!(sess.screen_text().trim().is_empty());
    }

    #[test]
    fn osc133_cmd_marks_shift_on_scrollback_cap_and_clear_on_3j_and_ris() {
        let (sess, out, _rx) = Session::new_with_scrollback(Size { cols: 20, rows: 3 }, 4);
        let read_abs_line = |abs_line: usize| -> String {
            let t = sess.term.lock().unwrap();
            let g = t.grid();
            let grid_line = abs_line as i32 - g.history_size() as i32;
            let row = &g[Line(grid_line)];
            let mut s = String::new();
            for c in 0..g.columns() {
                let ch = row[Column(c)].c;
                s.push(if ch == '\0' { ' ' } else { ch });
            }
            s.trim_end().to_string()
        };

        // Cmd 1 + Cmd 2 fill the 4-line scrollback cap exactly.
        out.send(
            b"\x1b]133;A\x07$ cmd1\r\n\x1b]133;C\x07out1a\r\nout1b\r\n\x1b]133;D;0\x07\
              \x1b]133;A\x07$ cmd2\r\n\x1b]133;C\x07out2a\r\nout2b\r\n\x1b]133;D;0\x07"
                .to_vec(),
        )
        .unwrap();
        let t0 = Instant::now();
        while sess.exit_seq.load(Ordering::Relaxed) < 2 && t0.elapsed().as_secs() < 3 {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(sess.term.lock().unwrap().grid().history_size(), 4);

        // Cmd 3 scrolls past the cap (3 lines evicted): cmd1 must be dropped, cmd2 shifted down,
        // and cmd3 must have distinct prompt/output/end lines matching actual grid rows.
        out.send(
            b"\x1b]133;A\x07$ cmd3\r\n\x1b]133;C\x07out3a\r\nout3b\r\n\x1b]133;D;1\x07".to_vec(),
        )
        .unwrap();
        let t1 = Instant::now();
        while sess.exit_seq.load(Ordering::Relaxed) < 3 && t1.elapsed().as_secs() < 3 {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }

        {
            let marks = sess.cmd_marks.lock().unwrap().clone();
            assert_eq!(marks.len(), 2, "cmd1 should be evicted: {marks:?}");
            // cmd2 shifted from (3, 4, 6) -> (0, 1, 3)
            assert_eq!(marks[0].prompt_abs_line, 0);
            assert_eq!(marks[0].output_start_abs_line, Some(1));
            assert_eq!(marks[0].end_abs_line, Some(3));
            assert_eq!(read_abs_line(marks[0].prompt_abs_line), "$ cmd2");
            assert_eq!(read_abs_line(marks[0].output_start_abs_line.unwrap()), "out2a");

            // cmd3 sits at (3, 4, 6) with non-collapsed coordinates
            assert_eq!(marks[1].prompt_abs_line, 3);
            assert_eq!(marks[1].output_start_abs_line, Some(4));
            assert_eq!(marks[1].end_abs_line, Some(6));
            assert_eq!(marks[1].exit_code, Some(1));
            assert_eq!(read_abs_line(marks[1].prompt_abs_line), "$ cmd3");
            assert_eq!(read_abs_line(marks[1].output_start_abs_line.unwrap()), "out3a");
        }

        // Plain CSI 2J clears viewport into scrollback (shifting marks if capped) without wiping marks.
        out.send(b"\x1b[2J".to_vec()).unwrap();
        let target_bytes = sess.bytes.load(Ordering::Relaxed) + 4;
        let t2 = Instant::now();
        while sess.bytes.load(Ordering::Relaxed) < target_bytes && t2.elapsed().as_secs() < 3 {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        {
            let marks = sess.cmd_marks.lock().unwrap().clone();
            // Viewport had 2 non-empty lines (`out3a`, `out3b`), so 2 lines evicted: cmd2 dropped, cmd3 shifted 3->1.
            assert_eq!(marks.len(), 1, "{marks:?}");
            assert_eq!(read_abs_line(marks[0].prompt_abs_line), "$ cmd3");
        }

        // CSI 3J (erase scrollback, e.g. `clear`) in same chunk as next prompt wipes old marks
        // and records the fresh prompt cleanly at abs_line 0.
        out.send(b"\x1b[H\x1b[2J\x1b[3J\x1b]133;A\x07$ after3j\x1b]133;B\x07".to_vec())
            .unwrap();
        let t3 = Instant::now();
        while !sess.screen_text().contains("after3j") && t3.elapsed().as_secs() < 3 {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        {
            let marks = sess.cmd_marks.lock().unwrap().clone();
            assert_eq!(marks.len(), 1, "{marks:?}");
            assert_eq!(marks[0].prompt_abs_line, 0);
            assert_eq!(marks[0].end_abs_line, None);
            assert_eq!(read_abs_line(0), "$ after3j");
        }

        // RIS (\x1bc) full reset clears all cmd_marks and cmd_started_at.
        out.send(b"\x1b]133;C\x07\x1bc".to_vec()).unwrap();
        let t4 = Instant::now();
        while !sess.cmd_marks.lock().unwrap().is_empty() && t4.elapsed().as_secs() < 3 {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(sess.cmd_marks.lock().unwrap().is_empty());
        assert!(sess.cmd_started_at.lock().unwrap().is_none());
    }

    #[test]
    fn agent_prompt_empty_ignores_dim_placeholder_and_rejects_user_draft() {
        let (sess, out, _rx) = Session::new_with_scrollback(Size { cols: 40, rows: 4 }, 0);
        let wait_for = |needle: &str| {
            let t0 = Instant::now();
            while !sess.screen_text().contains(needle) && t0.elapsed().as_secs() < 3 {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        };

        // 1. Bare prompt `> `
        out.send(b"\x1b[H\x1b[2J> ".to_vec()).unwrap();
        wait_for(">");
        std::thread::sleep(std::time::Duration::from_millis(20));
        assert!(sess.is_agent_prompt_empty());

        // 2. Prompt with dimmed placeholder (`Flags::DIM`) and cursor right after `❯ `
        out.send(
            b"\x1b[H\x1b[2J\xe2\x9d\xaf \x1b[2mType a message...\x1b[22m\x1b[1;3H".to_vec(),
        )
        .unwrap();
        wait_for("Type a message");
        std::thread::sleep(std::time::Duration::from_millis(20));
        assert!(sess.is_agent_prompt_empty());

        // 3. Prompt with real user draft text (not DIM) -> must return false
        out.send(b"\x1b[H\x1b[2J\xe2\x9d\xaf fix bug".to_vec()).unwrap();
        wait_for("fix bug");
        std::thread::sleep(std::time::Duration::from_millis(20));
        assert!(!sess.is_agent_prompt_empty());

        // 4. Non-prompt line -> must return false
        out.send(b"\x1b[H\x1b[2JGenerating...".to_vec()).unwrap();
        wait_for("Generating");
        std::thread::sleep(std::time::Duration::from_millis(20));
        assert!(!sess.is_agent_prompt_empty());
    }

    #[test]
    fn legacy_alt_screen_private_modes_47_1047_1048_enter_and_exit_cleanly() {
        let (sess, out, _rx) = Session::new_with_scrollback(Size { cols: 40, rows: 5 }, 50);
        let mut sent = 0usize;
        let mut send_and_wait = |bytes: &[u8]| {
            sent += bytes.len();
            out.send(bytes.to_vec()).unwrap();
            let t0 = Instant::now();
            while (sess.bytes.load(Ordering::Relaxed) as usize) < sent
                && t0.elapsed().as_secs() < 3
            {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            assert!(
                (sess.bytes.load(Ordering::Relaxed) as usize) >= sent,
                "parser timed out"
            );
        };

        // Populate primary scrollback.
        send_and_wait(b"l1\r\nl2\r\nl3\r\nl4\r\nl5\r\nl6\r\n");
        let hist_before = sess.term.lock().unwrap().grid().history_size();
        assert!(hist_before > 0);

        // Redundant ?47l / ?1047l while on primary screen must not enter ALT_SCREEN.
        send_and_wait(b"\x1b[?47l\x1b[?1047l");
        assert!(!sess.term.lock().unwrap().mode().contains(TermMode::ALT_SCREEN));

        // Enter via ?1049h, exit via ?1047l -> must exit ALT_SCREEN and keep primary scrollback.
        send_and_wait(b"\x1b[?1049halt");
        assert!(sess.term.lock().unwrap().mode().contains(TermMode::ALT_SCREEN));
        send_and_wait(b"\x1b[?1047l");
        {
            let t = sess.term.lock().unwrap();
            assert!(!t.mode().contains(TermMode::ALT_SCREEN));
            assert_eq!(t.grid().history_size(), hist_before);
        }

        // Enter via ?1049h, exit via ?47l -> must exit ALT_SCREEN.
        send_and_wait(b"\x1b[?1049halt2\x1b[?47l");
        assert!(!sess.term.lock().unwrap().mode().contains(TermMode::ALT_SCREEN));

        // Save cursor via ?1048h, enter via ?1047h, move cursor, exit via ?1047l + ?1048l.
        send_and_wait(b"\x1b[3;7H\x1b[?1048h\x1b[?1047h\x1b[1;1Hinside");
        assert!(sess.term.lock().unwrap().mode().contains(TermMode::ALT_SCREEN));
        send_and_wait(b"\x1b[?1047l\x1b[?1048l");
        {
            let t = sess.term.lock().unwrap();
            assert!(!t.mode().contains(TermMode::ALT_SCREEN));
            assert_eq!(t.grid().cursor.point.line.0, 2);
            assert_eq!(t.grid().cursor.point.column.0, 6);
        }
    }

    #[test]
    fn dec2026_unclosed_sync_update_flushes_after_timeout() {
        let (sess, out, _rx) = Session::new_with_scrollback(Size { cols: 40, rows: 4 }, 10);
        out.send(b"\x1b[?2026hHello Sync".to_vec()).unwrap();

        // While the sync timeout (~150ms) has not elapsed, bytes remain buffered inside vte.
        std::thread::sleep(std::time::Duration::from_millis(30));
        assert!(!sess.screen_text().contains("Hello Sync"));

        // After the timeout expires, the parser thread must flush the buffered frame without more input.
        let t0 = Instant::now();
        while !sess.screen_text().contains("Hello Sync") && t0.elapsed().as_secs() < 2 {
            std::thread::sleep(std::time::Duration::from_millis(15));
        }
        assert!(
            sess.screen_text().contains("Hello Sync"),
            "screen did not flush after DEC 2026 timeout: {:?}",
            sess.screen_text()
        );
    }

    #[test]
    fn path_at_parses_hash_line_anchors_and_ranges() {
        let line = "see src/main.rs#L42-L58 and ./src/ui.rs#L12C4 now";
        let hit1 = path_at(line, 6).expect("first path hit");
        assert_eq!(hit1.path, "src/main.rs");
        assert_eq!(hit1.line, Some(42));
        assert_eq!(hit1.col, None);

        let pos2 = line.find("./src/ui.rs").unwrap() + 3;
        let hit2 = path_at(line, pos2).expect("second path hit");
        assert_eq!(hit2.path, "./src/ui.rs");
        assert_eq!(hit2.line, Some(12));
        assert_eq!(hit2.col, Some(4));
    }
}
