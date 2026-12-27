#![cfg(windows)]

use std::fs::File;
use std::io::{self, Read, Write};
use std::os::windows::io::FromRawHandle;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::Console::{
    COORD, ClosePseudoConsole, CreatePseudoConsole, HPCON,
};
use windows_sys::Win32::System::Pipes::CreatePipe;
use windows_sys::Win32::System::Threading::{
    CreateProcessW, DeleteProcThreadAttributeList, EXTENDED_STARTUPINFO_PRESENT,
    InitializeProcThreadAttributeList, PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE, PROCESS_INFORMATION,
    STARTUPINFOEXW, STARTUPINFOW, TerminateProcess, UpdateProcThreadAttribute,
};

use pwsh_rs::line_editor::char_display_width;

const REPRO_CMD: &str =
    r#"rg -n "终端|\+ pwsh|\+ bash|\+ cmd|PowerShell-rs|niubash" --glob '!target' --glob '!node_modules' -g '*.{rs,ts,tsx,js,jsx,md}'"#;

#[derive(Clone, Copy)]
struct Cell {
    ch: char,
    wide_cont: bool,
}

impl Default for Cell {
    fn default() -> Self {
        Self {
            ch: ' ',
            wide_cont: false,
        }
    }
}

struct VtScreen {
    width: usize,
    height: usize,
    cells: Vec<Vec<Cell>>,
    row: usize,
    col: usize,
    pending_wrap: bool,
}

impl VtScreen {
    fn new(width: usize, height: usize) -> Self {
        Self {
            width,
            height,
            cells: vec![vec![Cell::default(); width]; height],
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
            self.cells.push(vec![Cell::default(); self.width]);
        }
    }

    fn clear_row(&mut self, r: usize) {
        for c in &mut self.cells[r] {
            *c = Cell::default();
        }
    }

    fn feed(&mut self, input: &str) {
        let chars: Vec<char> = input.chars().collect();
        let mut i = 0;
        while i < chars.len() {
            let ch = chars[i];
            if ch == '\x1b' {
                if i + 1 < chars.len() && chars[i + 1] == '[' {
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
                if i + 1 < chars.len() && chars[i + 1] == ']' {
                    // OSC sequence terminated by BEL or ST (ESC \)
                    i += 2;
                    while i < chars.len() {
                        if chars[i] == '\x07' {
                            i += 1;
                            break;
                        }
                        if chars[i] == '\x1b' && i + 1 < chars.len() && chars[i + 1] == '\\' {
                            i += 2;
                            break;
                        }
                        i += 1;
                    }
                    continue;
                }
                i += 1;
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
                '\x08' => {
                    self.pending_wrap = false;
                    self.col = self.col.saturating_sub(1);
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
                        self.cells[self.row][self.col] = Cell::default();
                        self.col = 0;
                        self.line_feed();
                    }
                    self.cells[self.row][self.col] = Cell {
                        ch,
                        wide_cont: false,
                    };
                    if w == 2 && self.col + 1 < self.width {
                        self.cells[self.row][self.col + 1] = Cell {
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
        if params.starts_with('?') {
            return;
        }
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
            'H' | 'f' => {
                self.pending_wrap = false;
                self.row = n_or_1(0).saturating_sub(1).min(self.height - 1);
                self.col = n_or_1(1).saturating_sub(1).min(self.width - 1);
            }
            'J' => {
                self.pending_wrap = false;
                match n_or_0(0) {
                    0 => {
                        for c in self.col..self.width {
                            self.cells[self.row][c] = Cell::default();
                        }
                        for r in (self.row + 1)..self.height {
                            self.clear_row(r);
                        }
                    }
                    2 | 3 => {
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
                            self.cells[self.row][c] = Cell::default();
                        }
                    }
                    2 => self.clear_row(self.row),
                    _ => {}
                }
            }
            _ => {}
        }
    }

    fn text(&self) -> String {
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
            .collect::<Vec<_>>()
            .join("\n")
    }
}

fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

struct OwnedHandle(HANDLE);
impl Drop for OwnedHandle {
    fn drop(&mut self) {
        if !self.0.is_null() && self.0 != INVALID_HANDLE_VALUE {
            unsafe {
                CloseHandle(self.0);
            }
        }
    }
}

#[test]
fn conpty_paste_long_cjk_command_does_not_duplicate_prompt() {
    let width: i16 = 120;
    let height: i16 = 30;

    let mut pty_in_read: HANDLE = std::ptr::null_mut();
    let mut pty_in_write: HANDLE = std::ptr::null_mut();
    let mut pty_out_read: HANDLE = std::ptr::null_mut();
    let mut pty_out_write: HANDLE = std::ptr::null_mut();

    unsafe {
        assert_ne!(
            CreatePipe(&mut pty_in_read, &mut pty_in_write, std::ptr::null(), 0),
            0,
            "CreatePipe(in) failed"
        );
        assert_ne!(
            CreatePipe(&mut pty_out_read, &mut pty_out_write, std::ptr::null(), 0),
            0,
            "CreatePipe(out) failed"
        );
    }

    let pty_in_read = OwnedHandle(pty_in_read);
    let mut pty_in_write = unsafe { File::from_raw_handle(pty_in_write) };
    let mut pty_out_read = unsafe { File::from_raw_handle(pty_out_read) };
    let pty_out_write = OwnedHandle(pty_out_write);

    let mut hpc: HPCON = 0;
    let hr = unsafe {
        CreatePseudoConsole(
            COORD {
                X: width,
                Y: height,
            },
            pty_in_read.0,
            pty_out_write.0,
            0,
            &mut hpc,
        )
    };
    assert_eq!(hr, 0, "CreatePseudoConsole failed with HRESULT {hr:#x}");

    struct OwnedHpcon(HPCON);
    impl Drop for OwnedHpcon {
        fn drop(&mut self) {
            unsafe {
                ClosePseudoConsole(self.0);
            }
        }
    }
    let _hpc = OwnedHpcon(hpc);

    let captured = Arc::new(Mutex::new(Vec::<u8>::new()));
    let captured_bg = Arc::clone(&captured);
    let reader_handle = thread::spawn(move || {
        let mut buf = [0u8; 4096];
        loop {
            match pty_out_read.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    captured_bg.lock().unwrap().extend_from_slice(&buf[..n]);
                }
            }
        }
    });

    // Build STARTUPINFOEXW with PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE.
    let mut attr_size: usize = 0;
    unsafe {
        InitializeProcThreadAttributeList(std::ptr::null_mut(), 1, 0, &mut attr_size);
    }
    let mut attr_buf = vec![0u8; attr_size];
    let attr_list = attr_buf.as_mut_ptr() as _;
    unsafe {
        assert_ne!(
            InitializeProcThreadAttributeList(attr_list, 1, 0, &mut attr_size),
            0
        );
        assert_ne!(
            UpdateProcThreadAttribute(
                attr_list,
                0,
                PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE as usize,
                hpc as *const _,
                std::mem::size_of::<HPCON>(),
                std::ptr::null_mut(),
                std::ptr::null(),
            ),
            0
        );
    }

    let mut si_ex: STARTUPINFOEXW = unsafe { std::mem::zeroed() };
    si_ex.StartupInfo.cb = std::mem::size_of::<STARTUPINFOEXW>() as u32;
    si_ex.StartupInfo.dwFlags = 0x0000_0100; // STARTF_USESTDHANDLES (with null std handles so child binds to ConPTY)
    si_ex.lpAttributeList = attr_list;

    let exe = env!("CARGO_BIN_EXE_pwsh-rs");
    let mut cmdline = to_wide_null(&format!("\"{exe}\" -NoLogo"));
    let mut pi: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };

    let ok = unsafe {
        CreateProcessW(
            std::ptr::null(),
            cmdline.as_mut_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            0,
            EXTENDED_STARTUPINFO_PRESENT,
            std::ptr::null(),
            std::ptr::null(),
            &si_ex.StartupInfo as *const STARTUPINFOW,
            &mut pi,
        )
    };
    unsafe {
        DeleteProcThreadAttributeList(attr_list);
    }
    assert_ne!(ok, 0, "CreateProcessW failed: {}", io::Error::last_os_error());

    let process = OwnedHandle(pi.hProcess);
    let _thread = OwnedHandle(pi.hThread);

    // Wait for the initial prompt `PS ...> ` to appear in ConPTY output.
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let bytes = captured.lock().unwrap().clone();
        let raw = String::from_utf8_lossy(&bytes);
        let mut screen = VtScreen::new(width as usize, height as usize);
        screen.feed(&raw);
        let txt = screen.text();
        if txt.contains("PS ") && txt.contains('>') {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "Timed out waiting for prompt (raw_bytes={}). Raw:\n{raw:?}\nScreen:\n{txt}",
            bytes.len()
        );
        thread::sleep(Duration::from_millis(25));
    }

    // Feed the exact command one character at a time (mimicking right-click paste events).
    for ch in REPRO_CMD.chars() {
        let mut utf8 = [0u8; 4];
        let s = ch.encode_utf8(&mut utf8);
        pty_in_write
            .write_all(s.as_bytes())
            .expect("write to pty_in failed");
        pty_in_write.flush().expect("flush pty_in failed");
        thread::sleep(Duration::from_millis(12));
    }

    // Wait briefly for ConPTY to flush all redraw frames.
    thread::sleep(Duration::from_millis(250));

    let bytes = captured.lock().unwrap().clone();
    let raw = String::from_utf8_lossy(&bytes);
    let mut screen = VtScreen::new(width as usize, height as usize);
    screen.feed(&raw);
    let final_text = screen.text();
    let prompt_count = final_text.matches("PS ").count();

    unsafe {
        let _ = TerminateProcess(process.0, 0);
    }
    drop(_hpc);
    drop(pty_in_write);
    drop(pty_in_read);
    drop(pty_out_write);
    let _ = reader_handle.join();

    assert_eq!(
        prompt_count, 1,
        "Expected prompt `PS ` to appear once on 120x30 ConPTY screen, got {prompt_count}.\nScreen:\n{final_text}"
    );
    let compact: String = final_text.lines().collect();
    assert!(
        compact.contains(REPRO_CMD),
        "Expected full pasted command on screen.\nCompact screen:\n{compact}"
    );
}
