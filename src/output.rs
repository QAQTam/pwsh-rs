use std::path::PathBuf;

use crate::platform;
use crate::style;
use crate::value::{FsEntry, Value};

#[derive(Debug, Clone, PartialEq, Eq)]
enum ActiveGroup {
    None,
    PathTable,
    MatchLines,
    FsTable(PathBuf),
    ObjectTable(Vec<String>),
}

/// Emulates PowerShell's top-level `Out-Default` formatter over a `Value` stream:
/// - Consecutive `PathInfo`, `MatchInfo`, `FsEntry`, and same-schema `Object` items
///   coalesce cleanly into shared headers and leading/trailing blank lines.
/// - Objects with <= 4 properties render as a table (`Format-Table`);
///   objects with >= 5 properties (e.g. `Measure-Object`) render as a list (`Format-List`).
/// - When `color` is true (interactive TTY), applies official `$PSStyle` ANSI colors;
///   when `color` is false (pipes, redirections, AI agent captures), emits zero ANSI bytes.
pub struct OutDefaultFormatter {
    active: ActiveGroup,
    pending_objects: Vec<Vec<(String, Value)>>,
    color: bool,
}

impl Default for OutDefaultFormatter {
    fn default() -> Self {
        Self::new()
    }
}

impl OutDefaultFormatter {
    pub fn new() -> Self {
        Self::with_color(false)
    }

    pub fn with_color(color: bool) -> Self {
        Self {
            active: ActiveGroup::None,
            pending_objects: Vec::new(),
            color,
        }
    }

    pub fn push_values(&mut self, values: &[Value], out: &mut Vec<u8>) {
        for v in values {
            self.push_value(v, out);
        }
    }

    pub fn push_value(&mut self, val: &Value, out: &mut Vec<u8>) {
        let eol = if cfg!(windows) { "\r\n" } else { "\n" };

        match val {
            Value::Null => {}
            Value::RawBytes(bytes) => {
                if !bytes.is_empty() {
                    self.finish(out);
                    out.extend_from_slice(bytes);
                }
            }
            Value::Bool(_)
            | Value::Int(_)
            | Value::Float(_)
            | Value::String(_)
            | Value::ScriptBlock(_)
            | Value::Type(_) => {
                self.finish(out);
                out.extend_from_slice(val.to_ps_string().as_bytes());
                out.extend_from_slice(eol.as_bytes());
            }
            Value::DotNetObj(obj) => {
                if let Ok(guard) = obj.lock() {
                    if guard.is_automation_null() {
                        return;
                    }
                    if let Some(items) = guard.as_items() {
                        drop(guard);
                        for item in &items {
                            self.push_value(item, out);
                        }
                        return;
                    }
                }
                self.finish(out);
                out.extend_from_slice(val.to_ps_string().as_bytes());
                out.extend_from_slice(eol.as_bytes());
            }
            Value::Array(items) => {
                for item in items {
                    self.push_value(item, out);
                }
            }
            Value::PathInfo(p) => {
                if self.active != ActiveGroup::PathTable {
                    self.finish(out);
                    out.extend_from_slice(eol.as_bytes());
                    let hdr = style::paint(&format!("Path{eol}----"), style::TABLE_HEADER, self.color);
                    out.extend_from_slice(hdr.as_bytes());
                    out.extend_from_slice(eol.as_bytes());
                    self.active = ActiveGroup::PathTable;
                }
                out.extend_from_slice(p.as_bytes());
                out.extend_from_slice(eol.as_bytes());
            }
            Value::MatchInfo(m) => {
                if self.active != ActiveGroup::MatchLines {
                    self.finish(out);
                    out.extend_from_slice(eol.as_bytes());
                    self.active = ActiveGroup::MatchLines;
                }
                if self.color && !m.has_context {
                    if let Some(ref p) = m.path {
                        let line = format!(
                            "{}:{}:{}",
                            style::paint(p, style::CYAN, true),
                            style::paint(&m.line_number.to_string(), style::TABLE_HEADER, true),
                            m.line
                        );
                        out.extend_from_slice(line.as_bytes());
                    } else {
                        out.extend_from_slice(m.line.as_bytes());
                    }
                } else {
                    out.extend_from_slice(m.display_line().as_bytes());
                }
                out.extend_from_slice(eol.as_bytes());
            }
            Value::FsEntry(e) => {
                self.push_fs_entry(e, out);
            }
            Value::Object(entries) | Value::Hashtable(entries) => {
                if entries.is_empty() {
                    return;
                }
                let projected = project_known_table_view(entries);
                let display_entries = projected.as_deref().unwrap_or(entries);
                if projected.is_none() && display_entries.len() >= 5 {
                    self.finish(out);
                    render_object_list(display_entries, self.color, out);
                    return;
                }
                let keys: Vec<String> = display_entries.iter().map(|(k, _)| k.clone()).collect();
                let same_schema =
                    matches!(&self.active, ActiveGroup::ObjectTable(prev) if *prev == keys);
                if !same_schema {
                    self.finish(out);
                    self.active = ActiveGroup::ObjectTable(keys);
                }
                self.pending_objects.push(display_entries.to_vec());
            }
        }
    }

    fn push_fs_entry(&mut self, e: &FsEntry, out: &mut Vec<u8>) {
        let eol = if cfg!(windows) { "\r\n" } else { "\n" };
        let same_parent =
            matches!(&self.active, ActiveGroup::FsTable(p) if p.as_path() == e.parent.as_path());
        if !same_parent {
            self.finish(out);
            out.extend_from_slice(eol.as_bytes());
            let dir_label = format!("    Directory: {}", e.parent.display());
            out.extend_from_slice(
                format!("{}{eol}{eol}", style::paint(&dir_label, style::FORMAT_ACCENT, self.color))
                    .as_bytes(),
            );
            let h1 = format!(
                "{:<7} {:>26} {:>14} {}",
                "Mode", "LastWriteTime", "Length", "Name"
            );
            let h2 = format!(
                "{:<7} {:>26} {:>14} {}",
                "----", "-------------", "------", "----"
            );
            out.extend_from_slice(
                format!("{}{eol}", style::paint(&h1, style::TABLE_HEADER, self.color)).as_bytes(),
            );
            out.extend_from_slice(
                format!("{}{eol}", style::paint(&h2, style::TABLE_HEADER, self.color)).as_bytes(),
            );
            self.active = ActiveGroup::FsTable(e.parent.clone());
        }

        let mode = platform::format_pwsh_mode(&e.path);
        let dt = platform::format_pwsh_last_write_time(e.mtime);
        let len_str = if e.is_dir {
            String::new()
        } else {
            e.len.to_string()
        };
        let display_name = if self.color {
            if let Some(code) = style::fs_entry_color(&e.path, e.is_dir) {
                style::paint(&e.file_name, code, true)
            } else {
                e.file_name.clone()
            }
        } else {
            e.file_name.clone()
        };
        out.extend_from_slice(
            format!("{:<7} {:>26} {:>14} {}{eol}", mode, dt, len_str, display_name).as_bytes(),
        );
    }

    pub fn finish(&mut self, out: &mut Vec<u8>) {
        let eol = if cfg!(windows) { "\r\n" } else { "\n" };
        match &self.active {
            ActiveGroup::None => {}
            ActiveGroup::ObjectTable(headers) => {
                render_object_table(headers, &self.pending_objects, self.color, out);
                self.pending_objects.clear();
                self.active = ActiveGroup::None;
            }
            ActiveGroup::PathTable | ActiveGroup::MatchLines | ActiveGroup::FsTable(_) => {
                out.extend_from_slice(eol.as_bytes());
                self.active = ActiveGroup::None;
            }
        }
    }
}

/// Render a standalone slice of values into plain UTF-8 bytes (always colorless for pipes/files/Out-String).
pub fn render_values_standalone(values: &[Value]) -> Vec<u8> {
    let mut fmt = OutDefaultFormatter::with_color(false);
    let mut buf = Vec::new();
    fmt.push_values(values, &mut buf);
    fmt.finish(&mut buf);
    buf
}

fn render_object_list(entries: &[(String, Value)], color: bool, out: &mut Vec<u8>) {
    let eol = if cfg!(windows) { "\r\n" } else { "\n" };
    let max_key = entries.iter().map(|(k, _)| k.len()).max().unwrap_or(0);
    out.extend_from_slice(eol.as_bytes());
    for (k, v) in entries {
        let val_str = v.to_ps_string();
        let padded_key = format!("{:<width$}", k, width = max_key);
        let styled_key = style::paint(&padded_key, style::FORMAT_ACCENT, color);
        out.extend_from_slice(format!("{} : {}{eol}", styled_key, val_str).as_bytes());
    }
    out.extend_from_slice(eol.as_bytes());
}

fn render_object_table(
    headers: &[String],
    rows: &[Vec<(String, Value)>],
    color: bool,
    out: &mut Vec<u8>,
) {
    if headers.is_empty() || rows.is_empty() {
        return;
    }
    let eol = if cfg!(windows) { "\r\n" } else { "\n" };
    let ncols = headers.len();

    let mut widths: Vec<usize> = headers.iter().map(|h| h.len()).collect();
    let mut right_align: Vec<bool> = vec![true; ncols];

    let mut cell_rows: Vec<Vec<String>> = Vec::with_capacity(rows.len());
    for row in rows {
        let mut cells = Vec::with_capacity(ncols);
        for (c, (_, val)) in row.iter().enumerate().take(ncols) {
            if !val.is_numeric() && !val.is_null() {
                right_align[c] = false;
            }
            let s = val.to_ps_string();
            if s.len() > widths[c] {
                widths[c] = s.len();
            }
            cells.push(s);
        }
        cell_rows.push(cells);
    }

    for c in 0..ncols {
        let any_num = rows
            .iter()
            .any(|r| r.get(c).is_some_and(|(_, v)| v.is_numeric()));
        if !any_num {
            right_align[c] = false;
        }
    }

    out.extend_from_slice(eol.as_bytes());

    let mut header_line = String::new();
    let mut sep_line = String::new();
    for c in 0..ncols {
        if c > 0 {
            header_line.push(' ');
            sep_line.push(' ');
        }
        let h = &headers[c];
        let dashes = "-".repeat(h.len());
        let is_last = c + 1 == ncols;
        if right_align[c] {
            header_line.push_str(&format!("{:>width$}", h, width = widths[c]));
            sep_line.push_str(&format!("{:>width$}", dashes, width = widths[c]));
        } else if is_last {
            header_line.push_str(h);
            sep_line.push_str(&dashes);
        } else {
            header_line.push_str(&format!("{:<width$}", h, width = widths[c]));
            sep_line.push_str(&format!("{:<width$}", dashes, width = widths[c]));
        }
    }
    out.extend_from_slice(
        format!("{}{eol}", style::paint(&header_line, style::TABLE_HEADER, color)).as_bytes(),
    );
    out.extend_from_slice(
        format!("{}{eol}", style::paint(&sep_line, style::TABLE_HEADER, color)).as_bytes(),
    );

    for cells in &cell_rows {
        let mut line = String::new();
        for c in 0..ncols {
            if c > 0 {
                line.push(' ');
            }
            let s = &cells[c];
            let is_last = c + 1 == ncols;
            if right_align[c] {
                line.push_str(&format!("{:>width$}", s, width = widths[c]));
            } else if is_last {
                line.push_str(s);
            } else {
                line.push_str(&format!("{:<width$}", s, width = widths[c]));
            }
        }
        out.extend_from_slice(line.as_bytes());
        out.extend_from_slice(eol.as_bytes());
    }

    out.extend_from_slice(eol.as_bytes());
}

/// Provide PowerShell-like compact default table views for well-known multi-column
/// system objects (`Get-Process`, `Get-NetTCPConnection`, `Start-Process -PassThru`)
/// while preserving all raw properties on the underlying `Value::Object` for pipelines.
fn project_known_table_view(entries: &[(String, Value)]) -> Option<Vec<(String, Value)>> {
    let get = |name: &str| -> Option<&Value> {
        entries
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v)
    };

    // Get-Process record
    if entries.len() == 9
        && get("Id").is_some()
        && get("ProcessName").is_some()
        && get("WS").is_some()
        && get("CPU").is_some()
        && get("ParentId").is_some()
    {
        let id = get("Id").cloned().unwrap_or(Value::Null);
        let ws_bytes = get("WS").and_then(|v| v.to_f64()).unwrap_or(0.0);
        let ws_mb = ((ws_bytes / (1024.0 * 1024.0)) * 10.0).round() / 10.0;
        let cpu = get("CPU").cloned().unwrap_or(Value::Float(0.0));
        let threads = get("Threads").cloned().unwrap_or(Value::Int(0));
        let name = get("ProcessName").cloned().unwrap_or(Value::Null);
        return Some(vec![
            ("Id".into(), id),
            ("Threads".into(), threads),
            ("WS(MB)".into(), Value::Float(ws_mb)),
            ("CPU(s)".into(), cpu),
            ("ProcessName".into(), name),
        ]);
    }

    // Get-NetTCPConnection record
    if entries.len() == 6
        && get("LocalAddress").is_some()
        && get("LocalPort").is_some()
        && get("RemoteAddress").is_some()
        && get("RemotePort").is_some()
        && get("State").is_some()
        && get("OwningProcess").is_some()
    {
        return Some(entries.to_vec());
    }

    // Start-Process -PassThru record
    if entries.len() == 6
        && get("Id").is_some()
        && get("ProcessName").is_some()
        && get("HasExited").is_some()
        && get("ExitCode").is_some()
    {
        return Some(vec![
            ("Id".into(), get("Id").cloned().unwrap_or(Value::Null)),
            (
                "ProcessName".into(),
                get("ProcessName").cloned().unwrap_or(Value::Null),
            ),
            (
                "HasExited".into(),
                get("HasExited").cloned().unwrap_or(Value::Null),
            ),
            (
                "ExitCode".into(),
                get("ExitCode").cloned().unwrap_or(Value::Null),
            ),
        ]);
    }

    None
}
