//! Minimal zero-dependency interactive line editor with persistent command history.
//!
//! - Uses `Vec<char>` everywhere so cursor navigation, backspace, and CJK/emoji input
//!   never slice across UTF-8 character boundaries.
//! - On Windows interactive consoles, switches `STD_INPUT_HANDLE` out of cooked mode
//!   via `SetConsoleMode` and reads `INPUT_RECORD` key events with `ReadConsoleInputW`
//!   (handling UTF-16 surrogate pairs, `↑`/`↓` history with draft preservation, `←`/`→`,
//!   `Home`/`End`, `Backspace`/`Delete`, `Ctrl+A/E/K/U/W/L/C/D/Z`), restoring the
//!   original console mode before returning so child processes behave normally.
//! - On non-console (piped) stdin or non-Windows platforms, falls back seamlessly to
//!   standard `stdin.read_line(...)`.
//! - Persists history in PowerShell 7's standard `PSReadLine` file
//!   (`%APPDATA%\Microsoft\Windows\PowerShell\PSReadLine\ConsoleHost_history.txt`),
//!   overridable via `PWSH_RS_HISTORY_FILE`.

use std::env;
use std::fs::{self, OpenOptions};
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};

const DEFAULT_MAX_HISTORY: usize = 4096;

/// Result of reading a single line from the interactive editor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReadLineResult {
    /// User pressed Enter; contains the line without trailing newline.
    Line(String),
    /// User pressed Ctrl+C while editing; discard current buffer/continuation.
    Interrupted,
    /// EOF (Ctrl+D / Ctrl+Z on empty line, or closed piped stdin).
    Eof,
}

/// Pure, console-independent line editor state machine.
#[derive(Debug, Clone)]
pub struct EditorState {
    buf: Vec<char>,
    cursor: usize,
    history: Vec<String>,
    hist_idx: Option<usize>,
    draft: Vec<char>,
    max_history: usize,
}

impl EditorState {
    pub fn new(history: Vec<String>) -> Self {
        let mut s = Self {
            buf: Vec::new(),
            cursor: 0,
            history,
            hist_idx: None,
            draft: Vec::new(),
            max_history: DEFAULT_MAX_HISTORY,
        };
        if s.history.len() > s.max_history {
            let drain = s.history.len() - s.max_history;
            s.history.drain(0..drain);
        }
        s
    }

    pub fn reset_line(&mut self) {
        self.buf.clear();
        self.cursor = 0;
        self.hist_idx = None;
        self.draft.clear();
    }

    pub fn text(&self) -> String {
        self.buf.iter().collect()
    }

    pub fn is_empty(&self) -> bool {
        self.buf.is_empty()
    }

    pub fn history(&self) -> &[String] {
        &self.history
    }

    pub fn push_history(&mut self, entry: &str) -> bool {
        let normalized = entry.trim_end_matches(['\r', '\n']);
        if normalized.trim().is_empty() {
            return false;
        }
        if self.history.last().is_some_and(|last| last == normalized) {
            return false;
        }
        self.history.push(normalized.to_string());
        if self.history.len() > self.max_history {
            let drain = self.history.len() - self.max_history;
            self.history.drain(0..drain);
        }
        true
    }

    pub fn insert_char(&mut self, ch: char) {
        self.buf.insert(self.cursor, ch);
        self.cursor += 1;
    }

    pub fn backspace(&mut self) {
        if self.cursor > 0 {
            self.cursor -= 1;
            self.buf.remove(self.cursor);
        }
    }

    pub fn delete(&mut self) {
        if self.cursor < self.buf.len() {
            self.buf.remove(self.cursor);
        }
    }

    pub fn move_left(&mut self) {
        if self.cursor > 0 {
            self.cursor -= 1;
        }
    }

    pub fn move_right(&mut self) {
        if self.cursor < self.buf.len() {
            self.cursor += 1;
        }
    }

    pub fn move_home(&mut self) {
        self.cursor = 0;
    }

    pub fn move_end(&mut self) {
        self.cursor = self.buf.len();
    }

    pub fn clear_line(&mut self) {
        self.buf.clear();
        self.cursor = 0;
    }

    pub fn kill_to_end(&mut self) {
        self.buf.truncate(self.cursor);
    }

    pub fn kill_to_start(&mut self) {
        if self.cursor > 0 {
            self.buf.drain(0..self.cursor);
            self.cursor = 0;
        }
    }

    pub fn kill_prev_word(&mut self) {
        if self.cursor == 0 {
            return;
        }
        let end = self.cursor;
        let mut start = end;
        while start > 0 && self.buf[start - 1].is_whitespace() {
            start -= 1;
        }
        while start > 0 && !self.buf[start - 1].is_whitespace() {
            start -= 1;
        }
        self.buf.drain(start..end);
        self.cursor = start;
    }

    pub fn history_up(&mut self) -> bool {
        if self.history.is_empty() {
            return false;
        }
        let next_idx = match self.hist_idx {
            None => {
                self.draft = self.buf.clone();
                self.history.len() - 1
            }
            Some(0) => return false,
            Some(idx) => idx - 1,
        };
        self.hist_idx = Some(next_idx);
        self.buf = self.history[next_idx].chars().collect();
        self.cursor = self.buf.len();
        true
    }

    pub fn history_down(&mut self) -> bool {
        let Some(idx) = self.hist_idx else {
            return false;
        };
        if idx + 1 < self.history.len() {
            let next_idx = idx + 1;
            self.hist_idx = Some(next_idx);
            self.buf = self.history[next_idx].chars().collect();
        } else {
            self.hist_idx = None;
            self.buf = std::mem::take(&mut self.draft);
        }
        self.cursor = self.buf.len();
        true
    }

    /// Number of terminal display columns strictly after the cursor.
    pub fn cols_after_cursor(&self) -> usize {
        self.buf[self.cursor..]
            .iter()
            .map(|&ch| char_display_width(ch))
            .sum()
    }
}

/// Approximate terminal cell width for cursor positioning (1 for ASCII/combining, 2 for wide CJK/emoji).
pub fn char_display_width(ch: char) -> usize {
    let cp = ch as u32;
    if cp < 0x20 || cp == 0x7F {
        return 0;
    }
    // Common CJK Unified Ideographs, Kana, Hangul, Fullwidth Forms, and Emoji ranges
    let is_wide = (0x1100..=0x115F).contains(&cp)
        || (0x2E80..=0x303E).contains(&cp)
        || (0x3041..=0x33FF).contains(&cp)
        || (0x3400..=0x4DBF).contains(&cp)
        || (0x4E00..=0x9FFF).contains(&cp)
        || (0xA000..=0xA4CF).contains(&cp)
        || (0xAC00..=0xD7A3).contains(&cp)
        || (0xF900..=0xFAFF).contains(&cp)
        || (0xFE10..=0xFE19).contains(&cp)
        || (0xFE30..=0xFE6F).contains(&cp)
        || (0xFF01..=0xFF60).contains(&cp)
        || (0xFFE0..=0xFFE6).contains(&cp)
        || (0x1F300..=0x1FAFF).contains(&cp)
        || (0x20000..=0x2FFFD).contains(&cp)
        || (0x30000..=0x3FFFD).contains(&cp);
    if is_wide { 2 } else { 1 }
}

/// Resolve the persistent history file path.
/// Honors `PWSH_RS_HISTORY_FILE` first, then PowerShell 7's `PSReadLine` path.
pub fn default_history_path() -> Option<PathBuf> {
    if let Some(custom) = env::var_os("PWSH_RS_HISTORY_FILE") {
        if !custom.is_empty() {
            return Some(PathBuf::from(custom));
        }
    }
    #[cfg(windows)]
    {
        let appdata = env::var_os("APPDATA")?;
        Some(
            PathBuf::from(appdata)
                .join("Microsoft")
                .join("Windows")
                .join("PowerShell")
                .join("PSReadLine")
                .join("ConsoleHost_history.txt"),
        )
    }
    #[cfg(not(windows))]
    {
        let home = env::var_os("HOME")?;
        Some(
            PathBuf::from(home)
                .join(".local")
                .join("share")
                .join("powershell")
                .join("PSReadLine")
                .join("ConsoleHost_history.txt"),
        )
    }
}

/// Load history entries from disk (lossy UTF-8 safe; ignores missing files).
pub fn load_history_file(path: &Path, max_entries: usize) -> Vec<String> {
    let Ok(bytes) = fs::read(path) else {
        return Vec::new();
    };
    let text = String::from_utf8_lossy(&bytes);
    let mut entries: Vec<String> = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim_end_matches('\r');
        if trimmed.trim().is_empty() {
            continue;
        }
        if entries.last().is_some_and(|last| last == trimmed) {
            continue;
        }
        entries.push(trimmed.to_string());
    }
    if entries.len() > max_entries {
        let drain = entries.len() - max_entries;
        entries.drain(0..drain);
    }
    entries
}

/// Append a single command entry to the history file, encoding embedded newlines with `` ` ``.
pub fn append_history_file(path: &Path, entry: &str) {
    let normalized = entry.trim_end_matches(['\r', '\n']);
    if normalized.trim().is_empty() {
        return;
    }
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() && !parent.exists() {
            let _ = fs::create_dir_all(parent);
        }
    }
    // Keep one physical line per entry (matching PSReadLine's backtick continuation format).
    let encoded = normalized.replace("\r\n", "`\n").replace('\n', "`\n");
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(file, "{}", encoded);
    }
}

/// Interactive line editor wrapping `EditorState` and optional history persistence.
pub struct LineEditor {
    state: EditorState,
    history_path: Option<PathBuf>,
}

impl LineEditor {
    pub fn new() -> Self {
        let history_path = default_history_path();
        let loaded = history_path
            .as_deref()
            .map(|p| load_history_file(p, DEFAULT_MAX_HISTORY))
            .unwrap_or_default();
        Self {
            state: EditorState::new(loaded),
            history_path,
        }
    }

    /// Record an executed command into in-memory history and append it to disk.
    pub fn add_history(&mut self, entry: &str) {
        if self.state.push_history(entry) {
            if let Some(ref path) = self.history_path {
                append_history_file(path, entry);
            }
        }
    }

    /// Read one line with interactive editing when stdin is a real console,
    /// or via standard `read_line` when stdin is piped/redirected.
    pub fn read_line(&mut self, prompt: &str) -> io::Result<ReadLineResult> {
        #[cfg(windows)]
        {
            if let Some(res) = read_line_win32_console(&mut self.state, prompt)? {
                return Ok(res);
            }
        }
        read_line_fallback(prompt)
    }
}

impl Default for LineEditor {
    fn default() -> Self {
        Self::new()
    }
}

fn read_line_fallback(prompt: &str) -> io::Result<ReadLineResult> {
    print!("{}", prompt);
    let _ = io::stdout().flush();

    let stdin = io::stdin();
    let mut reader = stdin.lock();
    let mut line = String::new();
    match reader.read_line(&mut line) {
        Ok(0) => {
            if crate::proc_guard::take_interrupted() {
                println!();
                return Ok(ReadLineResult::Interrupted);
            }
            Ok(ReadLineResult::Eof)
        }
        Ok(_) => {
            if crate::proc_guard::take_interrupted() {
                println!();
                return Ok(ReadLineResult::Interrupted);
            }
            let trimmed = line.trim_end_matches(['\r', '\n']).to_string();
            Ok(ReadLineResult::Line(trimmed))
        }
        Err(e) => {
            if crate::proc_guard::take_interrupted()
                || e.kind() == io::ErrorKind::Interrupted
                || e.raw_os_error() == Some(995)
            {
                println!();
                return Ok(ReadLineResult::Interrupted);
            }
            Err(e)
        }
    }
}

/// Tracks how many rows the previous redraw occupied and which row the cursor rests on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RenderState {
    pub cursor_row: usize,
    pub total_rows: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CursorLayout {
    row: usize,
    col: usize,
    pending_wrap: bool,
}

/// Advance a virtual cursor across `text`, ignoring ANSI CSI sequences and honoring
/// VT deferred-wrap semantics and double-width CJK/emoji cells.
fn advance_layout(mut cur: CursorLayout, text: &str, term_cols: usize) -> CursorLayout {
    if term_cols == 0 {
        return cur;
    }
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let ch = chars[i];
        if ch == '\x1b' && i + 1 < chars.len() && chars[i + 1] == '[' {
            i += 2;
            while i < chars.len() {
                let c = chars[i];
                i += 1;
                if ('@'..='~').contains(&c) {
                    break;
                }
            }
            continue;
        }
        match ch {
            '\r' => {
                cur.col = 0;
                cur.pending_wrap = false;
            }
            '\n' => {
                cur.row += 1;
                cur.col = 0;
                cur.pending_wrap = false;
            }
            _ => {
                let w = char_display_width(ch);
                if w == 0 {
                    i += 1;
                    continue;
                }
                if cur.pending_wrap {
                    cur.pending_wrap = false;
                    cur.row += 1;
                    cur.col = 0;
                }
                if w == 2 && term_cols >= 2 && cur.col == term_cols - 1 {
                    cur.row += 1;
                    cur.col = 0;
                }
                if cur.col + w >= term_cols {
                    cur.col = term_cols - 1;
                    cur.pending_wrap = true;
                } else {
                    cur.col += w;
                }
            }
        }
        i += 1;
    }
    cur
}

fn format_redraw(
    prompt: &str,
    state: &EditorState,
    term_cols: usize,
    prev: RenderState,
) -> (String, RenderState) {
    let text = state.text();
    if term_cols == 0 {
        let move_back = state.cols_after_cursor();
        let seq = if move_back > 0 {
            format!("\r\x1b[2K{}{}\x1b[{}D", prompt, text, move_back)
        } else {
            format!("\r\x1b[2K{}{}", prompt, text)
        };
        return (seq, RenderState::default());
    }

    let origin = CursorLayout {
        row: 0,
        col: 0,
        pending_wrap: false,
    };
    let after_prompt = advance_layout(origin, prompt, term_cols);

    let before_cursor: String = state.buf[..state.cursor].iter().collect();
    let after_cursor: String = state.buf[state.cursor..].iter().collect();
    let cursor_pos = advance_layout(after_prompt, &before_cursor, term_cols);
    let end_pos = advance_layout(cursor_pos, &after_cursor, term_cols);

    let mut out = String::new();
    out.push('\r');
    if prev.cursor_row > 0 {
        out.push_str(&format!("\x1b[{}A", prev.cursor_row));
    }
    // Clear from prompt start down through any previously wrapped rows.
    out.push_str("\x1b[J");
    out.push_str(prompt);
    out.push_str(&text);

    let new_cursor_row = if state.cursor == state.buf.len() {
        end_pos.row
    } else {
        let (target_row, target_col) = if cursor_pos.pending_wrap {
            (cursor_pos.row + 1, 0)
        } else {
            (cursor_pos.row, cursor_pos.col)
        };
        out.push('\r');
        if end_pos.row > target_row {
            out.push_str(&format!("\x1b[{}A", end_pos.row - target_row));
        } else if target_row > end_pos.row {
            out.push_str(&format!("\x1b[{}B", target_row - end_pos.row));
        }
        if target_col > 0 {
            out.push_str(&format!("\x1b[{}C", target_col));
        }
        target_row
    };

    (
        out,
        RenderState {
            cursor_row: new_cursor_row,
            total_rows: end_pos.row + 1,
        },
    )
}

#[cfg(windows)]
fn query_console_width() -> usize {
    use windows_sys::Win32::Foundation::{HANDLE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Console::{
        CONSOLE_SCREEN_BUFFER_INFO, GetConsoleScreenBufferInfo, GetStdHandle, STD_OUTPUT_HANDLE,
    };

    let stdout_handle: HANDLE = unsafe { GetStdHandle(STD_OUTPUT_HANDLE) };
    if stdout_handle.is_null() || stdout_handle == INVALID_HANDLE_VALUE {
        return 0;
    }
    let mut info: CONSOLE_SCREEN_BUFFER_INFO = unsafe { std::mem::zeroed() };
    let ok = unsafe { GetConsoleScreenBufferInfo(stdout_handle, &mut info) != 0 };
    if ok && info.dwSize.X > 0 {
        info.dwSize.X as usize
    } else {
        0
    }
}

fn redraw_line(prompt: &str, state: &EditorState, render_state: &mut RenderState) {
    #[cfg(windows)]
    let term_cols = query_console_width();
    #[cfg(not(windows))]
    let term_cols = 0;

    let (seq, next_state) = format_redraw(prompt, state, term_cols, *render_state);
    *render_state = next_state;
    let mut stdout = io::stdout().lock();
    let _ = stdout.write_all(seq.as_bytes());
    let _ = stdout.flush();
}

#[cfg(windows)]
fn read_line_win32_console(
    state: &mut EditorState,
    prompt: &str,
) -> io::Result<Option<ReadLineResult>> {
    use windows_sys::Win32::Foundation::{HANDLE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Console::{
        ENABLE_ECHO_INPUT, ENABLE_LINE_INPUT, ENABLE_PROCESSED_INPUT, GetConsoleMode,
        GetNumberOfConsoleInputEvents, GetStdHandle, INPUT_RECORD, KEY_EVENT, ReadConsoleInputW,
        STD_INPUT_HANDLE, SetConsoleMode,
    };

    // Standard Win32 virtual-key and control-key-state constants (stable ABI).
    const VK_BACK: u16 = 0x08;
    const VK_RETURN: u16 = 0x0D;
    const VK_ESCAPE: u16 = 0x1B;
    const VK_END: u16 = 0x23;
    const VK_HOME: u16 = 0x24;
    const VK_LEFT: u16 = 0x25;
    const VK_UP: u16 = 0x26;
    const VK_RIGHT: u16 = 0x27;
    const VK_DOWN: u16 = 0x28;
    const VK_DELETE: u16 = 0x2E;
    const RIGHT_CTRL_PRESSED: u32 = 0x0004;
    const LEFT_CTRL_PRESSED: u32 = 0x0008;
    const RIGHT_ALT_PRESSED: u32 = 0x0001;
    const LEFT_ALT_PRESSED: u32 = 0x0002;

    let stdin_handle: HANDLE = unsafe { GetStdHandle(STD_INPUT_HANDLE) };
    if stdin_handle.is_null() || stdin_handle == INVALID_HANDLE_VALUE {
        return Ok(None);
    }

    let mut orig_mode: u32 = 0;
    let is_console = unsafe { GetConsoleMode(stdin_handle, &mut orig_mode) != 0 };
    if !is_console {
        return Ok(None);
    }

    struct ConsoleModeGuard {
        handle: HANDLE,
        orig_mode: u32,
    }
    impl Drop for ConsoleModeGuard {
        fn drop(&mut self) {
            unsafe {
                let _ = SetConsoleMode(self.handle, self.orig_mode);
            }
        }
    }

    let raw_mode = orig_mode & !(ENABLE_LINE_INPUT | ENABLE_ECHO_INPUT | ENABLE_PROCESSED_INPUT);
    unsafe {
        let _ = SetConsoleMode(stdin_handle, raw_mode);
    }
    let _guard = ConsoleModeGuard {
        handle: stdin_handle,
        orig_mode,
    };

    state.reset_line();
    let mut render_state = RenderState::default();
    redraw_line(prompt, state, &mut render_state);

    let mut high_surrogate: Option<u16> = None;
    let mut dirty = false;
    let mut batched_events: usize = 0;

    loop {
        if dirty {
            let mut queued: u32 = 0;
            let has_more = unsafe { GetNumberOfConsoleInputEvents(stdin_handle, &mut queued) != 0 }
                && queued > 0;
            if !has_more || batched_events >= 256 {
                redraw_line(prompt, state, &mut render_state);
                dirty = false;
                batched_events = 0;
            }
        }

        let mut record: INPUT_RECORD = unsafe { std::mem::zeroed() };
        let mut read_count: u32 = 0;
        let ok = unsafe { ReadConsoleInputW(stdin_handle, &mut record, 1, &mut read_count) != 0 };
        if !ok {
            let err = io::Error::last_os_error();
            if crate::proc_guard::take_interrupted() || err.raw_os_error() == Some(995) {
                println!();
                return Ok(Some(ReadLineResult::Interrupted));
            }
            return Err(err);
        }
        if read_count == 0 || record.EventType != KEY_EVENT as u16 {
            continue;
        }

        let key = unsafe { record.Event.KeyEvent };
        if key.bKeyDown == 0 {
            continue;
        }

        let vk = key.wVirtualKeyCode;
        let mods = key.dwControlKeyState;
        let ctrl = (mods & (LEFT_CTRL_PRESSED | RIGHT_CTRL_PRESSED)) != 0;
        let alt = (mods & (LEFT_ALT_PRESSED | RIGHT_ALT_PRESSED)) != 0;
        let utf16_unit = unsafe { key.uChar.UnicodeChar };

        if ctrl && !alt {
            match vk as u8 {
                b'C' => {
                    if dirty {
                        redraw_line(prompt, state, &mut render_state);
                    }
                    state.reset_line();
                    println!("^C");
                    return Ok(Some(ReadLineResult::Interrupted));
                }
                b'D' | b'Z' => {
                    if state.is_empty() {
                        println!();
                        return Ok(Some(ReadLineResult::Eof));
                    }
                    continue;
                }
                b'A' => {
                    state.move_home();
                    dirty = true;
                    batched_events += 1;
                }
                b'E' => {
                    state.move_end();
                    dirty = true;
                    batched_events += 1;
                }
                b'K' => {
                    state.kill_to_end();
                    dirty = true;
                    batched_events += 1;
                }
                b'U' => {
                    state.kill_to_start();
                    dirty = true;
                    batched_events += 1;
                }
                b'W' => {
                    state.kill_prev_word();
                    dirty = true;
                    batched_events += 1;
                }
                b'L' => {
                    let mut stdout = io::stdout().lock();
                    let _ = write!(stdout, "\x1b[2J\x1b[H");
                    let _ = stdout.flush();
                    render_state = RenderState::default();
                    dirty = false;
                    redraw_line(prompt, state, &mut render_state);
                    batched_events = 0;
                    continue;
                }
                _ => {}
            }
        } else {
            match vk {
                VK_RETURN => {
                    if dirty {
                        redraw_line(prompt, state, &mut render_state);
                    }
                    let line = state.text();
                    state.reset_line();
                    println!();
                    return Ok(Some(ReadLineResult::Line(line)));
                }
                VK_UP => {
                    if state.history_up() {
                        dirty = true;
                        batched_events += 1;
                    }
                }
                VK_DOWN => {
                    if state.history_down() {
                        dirty = true;
                        batched_events += 1;
                    }
                }
                VK_LEFT => {
                    state.move_left();
                    dirty = true;
                    batched_events += 1;
                }
                VK_RIGHT => {
                    state.move_right();
                    dirty = true;
                    batched_events += 1;
                }
                VK_HOME => {
                    state.move_home();
                    dirty = true;
                    batched_events += 1;
                }
                VK_END => {
                    state.move_end();
                    dirty = true;
                    batched_events += 1;
                }
                VK_BACK => {
                    state.backspace();
                    dirty = true;
                    batched_events += 1;
                }
                VK_DELETE => {
                    state.delete();
                    dirty = true;
                    batched_events += 1;
                }
                VK_ESCAPE => {
                    if !state.is_empty() {
                        state.clear_line();
                        dirty = true;
                        batched_events += 1;
                    }
                }
                _ => {
                    if utf16_unit == 0 {
                        continue;
                    }
                    // Handle UTF-16 surrogate pairs (emoji, CJK Extension B, etc.)
                    if (0xD800..=0xDBFF).contains(&utf16_unit) {
                        high_surrogate = Some(utf16_unit);
                        continue;
                    }
                    let decoded = if (0xDC00..=0xDFFF).contains(&utf16_unit) {
                        let Some(hi) = high_surrogate.take() else {
                            continue;
                        };
                        let cp = 0x10000
                            + (((hi as u32 - 0xD800) << 10) | (utf16_unit as u32 - 0xDC00));
                        char::from_u32(cp)
                    } else {
                        high_surrogate = None;
                        if utf16_unit < 0x20 {
                            None
                        } else {
                            char::from_u32(utf16_unit as u32)
                        }
                    };
                    if let Some(ch) = decoded {
                        state.insert_char(ch);
                        dirty = true;
                        batched_events += 1;
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_up_down_preserves_draft() {
        let mut ed = EditorState::new(vec!["first".into(), "second".into()]);
        for ch in "git ".chars() {
            ed.insert_char(ch);
        }
        assert!(ed.history_up());
        assert_eq!(ed.text(), "second");
        assert!(ed.history_up());
        assert_eq!(ed.text(), "first");
        assert!(!ed.history_up()); // stays at oldest
        assert!(ed.history_down());
        assert_eq!(ed.text(), "second");
        assert!(ed.history_down());
        assert_eq!(ed.text(), "git "); // draft restored!
        assert!(!ed.history_down());
    }

    #[test]
    fn cjk_cursor_editing_and_display_width() {
        let mut ed = EditorState::new(vec![]);
        for ch in "你好a".chars() {
            ed.insert_char(ch);
        }
        assert_eq!(ed.cols_after_cursor(), 0);
        ed.move_left(); // before 'a'
        assert_eq!(ed.cols_after_cursor(), 1);
        ed.move_left(); // before '好'
        assert_eq!(ed.cols_after_cursor(), 3); // '好'(2) + 'a'(1)
        ed.backspace(); // removes '你'
        assert_eq!(ed.text(), "好a");
        assert_eq!(ed.cols_after_cursor(), 3);
    }

    #[test]
    fn push_history_dedups_and_ignores_blank() {
        let mut ed = EditorState::new(vec![]);
        assert!(!ed.push_history(""));
        assert!(!ed.push_history("   "));
        assert!(ed.push_history("ls"));
        assert!(!ed.push_history("ls"));
        assert!(ed.push_history("pwd"));
        assert!(ed.push_history("ls")); // non-consecutive duplicate allowed
        assert_eq!(ed.history(), &["ls", "pwd", "ls"]);
    }

    #[test]
    fn kill_commands_work() {
        let mut ed = EditorState::new(vec![]);
        for ch in "git status --short".chars() {
            ed.insert_char(ch);
        }
        ed.kill_prev_word();
        assert_eq!(ed.text(), "git status ");
        ed.move_home();
        ed.move_right();
        ed.move_right();
        ed.move_right();
        ed.move_right();
        ed.kill_to_end();
        assert_eq!(ed.text(), "git ");
        ed.insert_char('!');
        ed.kill_to_start();
        assert_eq!(ed.text(), "");
    }

    #[test]
    fn history_file_roundtrip_and_dedup() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("PSReadLine").join("ConsoleHost_history.txt");
        append_history_file(&path, "Get-Date");
        append_history_file(&path, "Get-Date");
        append_history_file(&path, "echo 你好");
        let loaded = load_history_file(&path, 100);
        assert_eq!(loaded, vec!["Get-Date", "echo 你好"]);
    }

    #[derive(Clone, Copy)]
    struct TestCell {
        ch: char,
        wide_cont: bool,
    }

    impl Default for TestCell {
        fn default() -> Self {
            Self {
                ch: ' ',
                wide_cont: false,
            }
        }
    }

    struct TestVtGrid {
        width: usize,
        height: usize,
        cells: Vec<Vec<TestCell>>,
        row: usize,
        col: usize,
        pending_wrap: bool,
    }

    impl TestVtGrid {
        fn new(width: usize, height: usize) -> Self {
            Self {
                width,
                height,
                cells: vec![vec![TestCell::default(); width]; height],
                row: 0,
                col: 0,
                pending_wrap: false,
            }
        }

        fn line_feed(&mut self) {
            if self.row + 1 < self.height {
                self.row += 1;
            } else {
                self.cells.remove(0);
                self.cells.push(vec![TestCell::default(); self.width]);
            }
        }

        fn clear_row(&mut self, r: usize) {
            for c in &mut self.cells[r] {
                *c = TestCell::default();
            }
        }

        fn feed(&mut self, input: &str) {
            let chars: Vec<char> = input.chars().collect();
            let mut i = 0;
            while i < chars.len() {
                let ch = chars[i];
                if ch == '\x1b' && i + 1 < chars.len() && chars[i + 1] == '[' {
                    i += 2;
                    let mut params = String::new();
                    while i < chars.len() {
                        let c = chars[i];
                        if ('@'..='~').contains(&c) {
                            self.handle_csi(&params, c);
                            i += 1;
                            break;
                        }
                        params.push(c);
                        i += 1;
                    }
                    continue;
                }
                match ch {
                    '\r' => {
                        self.col = 0;
                        self.pending_wrap = false;
                    }
                    '\n' => {
                        self.pending_wrap = false;
                        self.line_feed();
                    }
                    _ => {
                        let w = char_display_width(ch);
                        if w == 0 {
                            i += 1;
                            continue;
                        }
                        if self.pending_wrap {
                            self.pending_wrap = false;
                            self.col = 0;
                            self.line_feed();
                        }
                        if w == 2 && self.width >= 2 && self.col == self.width - 1 {
                            self.cells[self.row][self.col] = TestCell::default();
                            self.col = 0;
                            self.line_feed();
                        }
                        self.cells[self.row][self.col] = TestCell {
                            ch,
                            wide_cont: false,
                        };
                        if w == 2 && self.col + 1 < self.width {
                            self.cells[self.row][self.col + 1] = TestCell {
                                ch: '\0',
                                wide_cont: true,
                            };
                        }
                        if self.col + w >= self.width {
                            self.col = self.width - 1;
                            self.pending_wrap = true;
                        } else {
                            self.col += w;
                        }
                    }
                }
                i += 1;
            }
        }

        fn handle_csi(&mut self, params: &str, final_ch: char) {
            let nums: Vec<usize> = if params.is_empty() {
                Vec::new()
            } else {
                params
                    .split(';')
                    .map(|p| p.parse::<usize>().unwrap_or(0))
                    .collect()
            };
            let n_or_1 = |idx: usize| -> usize {
                nums.get(idx).copied().filter(|&v| v > 0).unwrap_or(1)
            };
            let n_or_0 = |idx: usize| -> usize { nums.get(idx).copied().unwrap_or(0) };

            match final_ch {
                'm' => {}
                'A' => {
                    self.pending_wrap = false;
                    self.row = self.row.saturating_sub(n_or_1(0));
                }
                'B' => {
                    self.pending_wrap = false;
                    self.row = (self.row + n_or_1(0)).min(self.height - 1);
                }
                'C' => {
                    self.pending_wrap = false;
                    self.col = (self.col + n_or_1(0)).min(self.width - 1);
                }
                'D' => {
                    self.pending_wrap = false;
                    self.col = self.col.saturating_sub(n_or_1(0));
                }
                'G' => {
                    self.pending_wrap = false;
                    self.col = n_or_1(0).saturating_sub(1).min(self.width - 1);
                }
                'J' => {
                    self.pending_wrap = false;
                    match n_or_0(0) {
                        0 => {
                            for c in self.col..self.width {
                                self.cells[self.row][c] = TestCell::default();
                            }
                            for r in (self.row + 1)..self.height {
                                self.clear_row(r);
                            }
                        }
                        2 => {
                            for r in 0..self.height {
                                self.clear_row(r);
                            }
                        }
                        _ => {}
                    }
                }
                'K' => {
                    self.pending_wrap = false;
                    match n_or_0(0) {
                        0 => {
                            for c in self.col..self.width {
                                self.cells[self.row][c] = TestCell::default();
                            }
                        }
                        2 => self.clear_row(self.row),
                        _ => {}
                    }
                }
                _ => {}
            }
        }

        fn non_empty_lines(&self) -> Vec<String> {
            self.cells
                .iter()
                .map(|row| {
                    let s: String = row
                        .iter()
                        .filter(|c| !c.wide_cont)
                        .map(|c| c.ch)
                        .collect();
                    s.trim_end().to_string()
                })
                .filter(|s| !s.is_empty())
                .collect()
        }

        fn text(&self) -> String {
            self.non_empty_lines().join("\n")
        }
    }

    #[test]
    fn repro_wrapped_paste_does_not_repeat_prompt_at_120_cols() {
        let prompt = "\x1b[36;1mPS \x1b[0mD:\\QAQHarness\x1b[32;1m> \x1b[0m";
        let cmd = r#"rg -n "终端|\+ pwsh|\+ bash|\+ cmd|PowerShell-rs|niubash" --glob '!target' --glob '!node_modules' -g '*.{rs,ts,tsx,js,jsx,md}'"#;

        let mut grid = TestVtGrid::new(120, 40);
        let mut ed = EditorState::new(vec![]);
        let mut rs = RenderState::default();
        let (seq, next) = format_redraw(prompt, &ed, 120, rs);
        rs = next;
        grid.feed(&seq);
        for ch in cmd.chars() {
            ed.insert_char(ch);
            let (seq, next) = format_redraw(prompt, &ed, 120, rs);
            rs = next;
            grid.feed(&seq);
        }

        let screen = grid.text();
        let prompt_count = screen.matches("PS D:\\QAQHarness>").count();
        assert_eq!(
            prompt_count, 1,
            "Prompt duplicated {prompt_count} times on 120-col screen:\n{screen}"
        );
        let joined: String = grid.non_empty_lines().concat();
        assert_eq!(joined, format!("PS D:\\QAQHarness> {cmd}"));
        assert_eq!((grid.row, grid.col), (1, 24));
    }

    #[test]
    fn exact_width_boundary_and_backspace_across_wrap() {
        let prompt = "PS> "; // 4 cols
        let width = 10;
        let mut grid = TestVtGrid::new(width, 10);
        let mut ed = EditorState::new(vec![]);
        let mut rs = RenderState::default();

        let step = |ed: &EditorState, rs: &mut RenderState, grid: &mut TestVtGrid| {
            let (seq, next) = format_redraw(prompt, ed, width, *rs);
            *rs = next;
            grid.feed(&seq);
        };
        step(&ed, &mut rs, &mut grid);

        for ch in "123456".chars() {
            ed.insert_char(ch);
            step(&ed, &mut rs, &mut grid);
        }
        // Exactly fills row 0 (10 cols), deferred wrap active.
        assert_eq!(grid.non_empty_lines(), vec!["PS> 123456"]);
        assert_eq!(grid.row, 0);
        assert!(grid.pending_wrap);

        // Next char wraps to row 1 col 0.
        ed.insert_char('7');
        step(&ed, &mut rs, &mut grid);
        assert_eq!(grid.non_empty_lines(), vec!["PS> 123456", "7"]);
        assert_eq!((grid.row, grid.col), (1, 1));

        // Backspace returns to row 0 (10 cols exact) and clears row 1.
        ed.backspace();
        step(&ed, &mut rs, &mut grid);
        assert_eq!(grid.non_empty_lines(), vec!["PS> 123456"]);
        assert_eq!(grid.row, 0);

        // One more backspace brings cursor to row 0 col 9.
        ed.backspace();
        step(&ed, &mut rs, &mut grid);
        assert_eq!(grid.non_empty_lines(), vec!["PS> 12345"]);
        assert_eq!((grid.row, grid.col), (0, 9));
    }

    #[test]
    fn wide_cjk_char_at_last_column_wraps_cleanly() {
        let prompt = "PS> "; // 4 cols
        let width = 10;
        let mut grid = TestVtGrid::new(width, 10);
        let mut ed = EditorState::new(vec![]);
        let mut rs = RenderState::default();

        // Fill 5 ASCII chars -> col = 9 (last column).
        for ch in "12345终端x".chars() {
            ed.insert_char(ch);
            let (seq, next) = format_redraw(prompt, &ed, width, rs);
            rs = next;
            grid.feed(&seq);
        }
        // '终' (width 2) cannot fit at col 9, so it wraps to row 1 cols 0..2.
        assert_eq!(grid.non_empty_lines(), vec!["PS> 12345", "终端x"]);
        assert_eq!((grid.row, grid.col), (1, 5));

        // Move left across 'x' and '端', confirm cursor sits on '端' at (1, 2).
        ed.move_left();
        ed.move_left();
        let (seq, next) = format_redraw(prompt, &ed, width, rs);
        rs = next;
        grid.feed(&seq);
        assert_eq!((grid.row, grid.col), (1, 2));

        // Move left past '终' (now right after '5' at the end of row 0, col 9).
        ed.move_left();
        let (seq, next) = format_redraw(prompt, &ed, width, rs);
        rs = next;
        grid.feed(&seq);
        assert_eq!((grid.row, grid.col), (0, 9));

        // Backspace removes '5', bringing '终' back to row 0 cols 8..10.
        ed.backspace();
        let (seq, _next) = format_redraw(prompt, &ed, width, rs);
        grid.feed(&seq);
        assert_eq!(grid.non_empty_lines(), vec!["PS> 1234终", "端x"]);
    }

    #[test]
    fn cursor_movement_and_mid_line_edit_across_wrap() {
        let prompt = "PS> "; // 4 cols
        let width = 10;
        let mut grid = TestVtGrid::new(width, 10);
        let mut ed = EditorState::new(vec![]);
        let mut rs = RenderState::default();

        for ch in "abcdefghijklmnop".chars() {
            ed.insert_char(ch);
        }
        let step = |ed: &EditorState, rs: &mut RenderState, grid: &mut TestVtGrid| {
            let (seq, next) = format_redraw(prompt, ed, width, *rs);
            *rs = next;
            grid.feed(&seq);
        };
        step(&ed, &mut rs, &mut grid);
        assert_eq!(grid.non_empty_lines(), vec!["PS> abcdef", "ghijklmnop"]);

        // Home puts cursor right after "PS> " on row 0 col 4.
        ed.move_home();
        step(&ed, &mut rs, &mut grid);
        assert_eq!((grid.row, grid.col), (0, 4));

        // Insert '!' at start shifts everything smoothly across wrap.
        ed.insert_char('!');
        step(&ed, &mut rs, &mut grid);
        assert_eq!(grid.non_empty_lines(), vec!["PS> !abcde", "fghijklmno", "p"]);
        assert_eq!((grid.row, grid.col), (0, 5));

        // End jumps to row 2 col 1.
        ed.move_end();
        step(&ed, &mut rs, &mut grid);
        assert_eq!((grid.row, grid.col), (2, 1));
    }

    #[test]
    fn history_switch_from_multiline_to_short_clears_stale_rows() {
        let prompt = "PS> ";
        let width = 12;
        let long_cmd = "echo this-is-a-very-long-command-spanning-rows";
        let mut grid = TestVtGrid::new(width, 10);
        let mut ed = EditorState::new(vec!["ls".into(), long_cmd.into()]);
        let mut rs = RenderState::default();

        let step = |ed: &EditorState, rs: &mut RenderState, grid: &mut TestVtGrid| {
            let (seq, next) = format_redraw(prompt, ed, width, *rs);
            *rs = next;
            grid.feed(&seq);
        };

        assert!(ed.history_up());
        step(&ed, &mut rs, &mut grid);
        assert!(grid.non_empty_lines().len() >= 4);

        assert!(ed.history_up());
        step(&ed, &mut rs, &mut grid);
        assert_eq!(grid.non_empty_lines(), vec!["PS> ls"]);
        assert_eq!((grid.row, grid.col), (0, 6));
    }

    #[test]
    fn scrolling_at_bottom_of_viewport_preserves_prompt() {
        let prompt = "PS> ";
        let width = 10;
        let height = 5;
        let mut grid = TestVtGrid::new(width, height);
        // Move cursor to the very last row of the viewport.
        grid.row = height - 1;
        let mut ed = EditorState::new(vec![]);
        let mut rs = RenderState::default();

        let cmd = "1234567890abcdef";
        for ch in cmd.chars() {
            ed.insert_char(ch);
            let (seq, next) = format_redraw(prompt, &ed, width, rs);
            rs = next;
            grid.feed(&seq);
        }

        let screen = grid.text();
        assert_eq!(
            screen.matches("PS> ").count(),
            1,
            "Prompt duplicated after bottom scroll:\n{screen}"
        );
        assert_eq!(grid.non_empty_lines().concat(), format!("PS> {cmd}"));
    }
}
