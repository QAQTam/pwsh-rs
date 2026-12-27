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

fn redraw_line(prompt: &str, state: &EditorState) {
    let text = state.text();
    let move_back = state.cols_after_cursor();
    let mut stdout = io::stdout().lock();
    if move_back > 0 {
        let _ = write!(stdout, "\r\x1b[2K{}{}\x1b[{}D", prompt, text, move_back);
    } else {
        let _ = write!(stdout, "\r\x1b[2K{}{}", prompt, text);
    }
    let _ = stdout.flush();
}

#[cfg(windows)]
fn read_line_win32_console(
    state: &mut EditorState,
    prompt: &str,
) -> io::Result<Option<ReadLineResult>> {
    use windows_sys::Win32::Foundation::{HANDLE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Console::{
        ENABLE_ECHO_INPUT, ENABLE_LINE_INPUT, ENABLE_PROCESSED_INPUT, GetConsoleMode, GetStdHandle,
        INPUT_RECORD, KEY_EVENT, ReadConsoleInputW, STD_INPUT_HANDLE, SetConsoleMode,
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
    redraw_line(prompt, state);

    let mut high_surrogate: Option<u16> = None;

    loop {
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
                    redraw_line(prompt, state);
                    continue;
                }
                b'E' => {
                    state.move_end();
                    redraw_line(prompt, state);
                    continue;
                }
                b'K' => {
                    state.kill_to_end();
                    redraw_line(prompt, state);
                    continue;
                }
                b'U' => {
                    state.kill_to_start();
                    redraw_line(prompt, state);
                    continue;
                }
                b'W' => {
                    state.kill_prev_word();
                    redraw_line(prompt, state);
                    continue;
                }
                b'L' => {
                    let mut stdout = io::stdout().lock();
                    let _ = write!(stdout, "\x1b[2J\x1b[H");
                    let _ = stdout.flush();
                    redraw_line(prompt, state);
                    continue;
                }
                _ => {}
            }
        }

        match vk {
            VK_RETURN => {
                let line = state.text();
                state.reset_line();
                println!();
                return Ok(Some(ReadLineResult::Line(line)));
            }
            VK_UP => {
                if state.history_up() {
                    redraw_line(prompt, state);
                }
            }
            VK_DOWN => {
                if state.history_down() {
                    redraw_line(prompt, state);
                }
            }
            VK_LEFT => {
                state.move_left();
                redraw_line(prompt, state);
            }
            VK_RIGHT => {
                state.move_right();
                redraw_line(prompt, state);
            }
            VK_HOME => {
                state.move_home();
                redraw_line(prompt, state);
            }
            VK_END => {
                state.move_end();
                redraw_line(prompt, state);
            }
            VK_BACK => {
                state.backspace();
                redraw_line(prompt, state);
            }
            VK_DELETE => {
                state.delete();
                redraw_line(prompt, state);
            }
            VK_ESCAPE => {
                if !state.is_empty() {
                    state.clear_line();
                    redraw_line(prompt, state);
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
                    redraw_line(prompt, state);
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
}
