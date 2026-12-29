use std::collections::HashMap;
use std::env;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Value as JsonValue, json};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogMode {
    Off,
    FailuresOnly,
    All,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EventOutcome {
    NativeOk,
    NativeErr,
    UnsupportedCli,
    UnsupportedParse,
    UnsupportedPreflight,
    UnsupportedRuntime,
    FallbackOk,
    FallbackErr,
}

impl EventOutcome {
    pub fn as_str(self) -> &'static str {
        match self {
            EventOutcome::NativeOk => "native_ok",
            EventOutcome::NativeErr => "native_err",
            EventOutcome::UnsupportedCli => "unsupported_cli",
            EventOutcome::UnsupportedParse => "unsupported_parse",
            EventOutcome::UnsupportedPreflight => "unsupported_preflight",
            EventOutcome::UnsupportedRuntime => "unsupported_runtime",
            EventOutcome::FallbackOk => "fallback_ok",
            EventOutcome::FallbackErr => "fallback_err",
        }
    }

    pub fn is_failure_or_gap(self) -> bool {
        !matches!(self, EventOutcome::NativeOk)
    }
}

#[derive(Debug, Clone)]
pub struct TelemetryEvent {
    pub ts_unix_ms: u64,
    pub outcome: String,
    pub reason: Option<String>,
    pub bucket: String,
    pub command: String,
    pub exit_code: i32,
    pub duration_ms: f64,
    pub cwd: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatsOptions {
    pub log_path: Option<PathBuf>,
    pub limit: usize,
    pub reset: bool,
    pub export_toml: bool,
    pub failures_only: bool,
}

/// Determine active log mode from `PS_LOG`:
/// - unset or `"failures"` (default): record failures, unsupported gaps, and fallbacks (0 I/O on native success!)
/// - `"all"` / `"1"` / `"true"`: record every invocation including native successes
/// - `"0"` / `"off"` / `"false"`: disable logging completely
pub fn current_log_mode() -> LogMode {
    match env::var("PS_LOG") {
        Ok(val) => match val.trim().to_ascii_lowercase().as_str() {
            "0" | "off" | "false" | "none" => LogMode::Off,
            "all" | "1" | "true" => LogMode::All,
            _ => LogMode::FailuresOnly,
        },
        Err(_) => LogMode::FailuresOnly,
    }
}

pub fn default_log_path() -> PathBuf {
    if let Ok(custom) = env::var("PS_LOG_PATH") {
        if !custom.trim().is_empty() {
            return PathBuf::from(custom);
        }
    }
    if let Ok(local_app) = env::var("LOCALAPPDATA") {
        return PathBuf::from(local_app)
            .join("pwsh-rs")
            .join("events.jsonl");
    }
    if let Ok(home) = env::var("HOME") {
        return PathBuf::from(home)
            .join(".local")
            .join("share")
            .join("pwsh-rs")
            .join("events.jsonl");
    }
    env::temp_dir().join("pwsh-rs-events.jsonl")
}

/// Normalize a raw reason string into an actionable aggregation bucket for prioritizing missing features.
pub fn classify_bucket(outcome: EventOutcome, reason: Option<&str>) -> String {
    let Some(r) = reason else {
        return match outcome {
            EventOutcome::NativeOk => "native_ok".into(),
            EventOutcome::NativeErr => "native_nonzero_exit".into(),
            _ => outcome.as_str().into(),
        };
    };

    if let Some(rest) = r.strip_prefix("unknown command '") {
        if let Some(cmd) = rest.split('\'').next() {
            return format!("unknown_cmd:{}", cmd);
        }
    }
    if let Some(rest) = r.strip_prefix("keyword '") {
        if let Some(kw) = rest.split('\'').next() {
            return format!("keyword:{}", kw);
        }
    }
    if let Some(rest) = r.strip_prefix("method invocation '") {
        if let Some(m) = rest.split('\'').next() {
            return format!("method:{}", m);
        }
    }
    if let Some(rest) = r.strip_prefix("unsupported type cast '") {
        if let Some(t) = rest.split('\'').next() {
            return format!("type_cast:{}", t);
        }
    }
    if r.contains(".NET static member access") {
        return "dotnet_static_member".into();
    }
    if r.contains(" parameter '") {
        // e.g. `Get-ChildItem parameter '-Include'`
        let parts: Vec<&str> = r.splitn(2, " parameter '").collect();
        if parts.len() == 2 {
            let cmd = parts[0].trim();
            let param = parts[1].split('\'').next().unwrap_or("");
            return format!("param:{}:{}", cmd, param);
        }
    }
    if r.contains("PowerShell script '") {
        return "ps1_script_file".into();
    }
    if r.contains("-File") {
        return "cli_file_flag".into();
    }
    if r.contains("interactive") {
        return "interactive_session".into();
    }

    format!("{}:{}", outcome.as_str(), truncate(r, 60))
}

pub fn record_event(
    outcome: EventOutcome,
    reason: Option<&str>,
    command: &str,
    exit_code: i32,
    duration_ms: f64,
) {
    let mode = current_log_mode();
    match mode {
        LogMode::Off => return,
        LogMode::FailuresOnly if !outcome.is_failure_or_gap() => return,
        _ => {}
    }

    let path = default_log_path();
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }

    let ts_unix_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    let cwd = env::current_dir()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    let bucket = classify_bucket(outcome, reason);

    let line = json!({
        "ts_unix_ms": ts_unix_ms,
        "outcome": outcome.as_str(),
        "bucket": bucket,
        "reason": reason,
        "command": truncate(command, 500),
        "exit_code": exit_code,
        "duration_ms": (duration_ms * 100.0).round() / 100.0,
        "cwd": cwd,
    });

    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(&path) {
        let _ = writeln!(file, "{}", line);
    }
}

pub fn load_events(path: &Path) -> Result<Vec<TelemetryEvent>, String> {
    if !path.exists() {
        return Ok(Vec::new());
    }
    let content = fs::read_to_string(path)
        .map_err(|e| format!("failed reading log '{}': {}", path.display(), e))?;
    let mut out = Vec::new();
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(v) = serde_json::from_str::<JsonValue>(trimmed) else {
            continue;
        };
        out.push(TelemetryEvent {
            ts_unix_ms: v.get("ts_unix_ms").and_then(|x| x.as_u64()).unwrap_or(0),
            outcome: v
                .get("outcome")
                .and_then(|x| x.as_str())
                .unwrap_or("unknown")
                .to_string(),
            reason: v
                .get("reason")
                .and_then(|x| x.as_str())
                .map(|s| s.to_string()),
            bucket: v
                .get("bucket")
                .and_then(|x| x.as_str())
                .unwrap_or("unknown")
                .to_string(),
            command: v
                .get("command")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string(),
            exit_code: v.get("exit_code").and_then(|x| x.as_i64()).unwrap_or(0) as i32,
            duration_ms: v.get("duration_ms").and_then(|x| x.as_f64()).unwrap_or(0.0),
            cwd: v
                .get("cwd")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string(),
        });
    }
    Ok(out)
}

pub fn run_stats(opts: &StatsOptions) -> Result<String, String> {
    let path = opts.log_path.clone().unwrap_or_else(default_log_path);

    if opts.reset {
        if path.exists() {
            fs::remove_file(&path)
                .map_err(|e| format!("failed removing '{}': {}", path.display(), e))?;
        }
        return Ok(format!("Cleared telemetry log: {}", path.display()));
    }

    let events = load_events(&path)?;
    if events.is_empty() {
        return Ok(format!(
            "No telemetry events recorded yet.\nLog file: {}\nTip: Failures/gaps are logged automatically by default (PS_LOG=failures). Set PS_LOG=all to also log successful native runs.",
            path.display()
        ));
    }

    if opts.export_toml {
        return Ok(render_failure_toml_draft(&events, opts.limit));
    }

    let total = events.len();
    let mut by_outcome: HashMap<&str, usize> = HashMap::new();
    let mut failure_buckets: HashMap<String, (usize, String, Option<String>)> = HashMap::new();
    let mut failure_events: Vec<&TelemetryEvent> = Vec::new();
    let mut native_ok_ms_sum = 0.0;
    let mut native_ok_count = 0usize;

    for ev in &events {
        *by_outcome.entry(ev.outcome.as_str()).or_insert(0) += 1;
        if ev.outcome == "native_ok" {
            native_ok_ms_sum += ev.duration_ms;
            native_ok_count += 1;
        } else {
            failure_events.push(ev);
            let entry = failure_buckets
                .entry(ev.bucket.clone())
                .or_insert_with(|| (0, ev.command.clone(), ev.reason.clone()));
            entry.0 += 1;
        }
    }

    let mut ranked: Vec<(String, usize, String, Option<String>)> = failure_buckets
        .into_iter()
        .map(|(b, (cnt, sample, reason))| (b, cnt, sample, reason))
        .collect();
    ranked.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

    let mut out = String::new();
    out.push_str(&format!("=== pwsh-rs Telemetry Report ===\n"));
    out.push_str(&format!("Log file      : {}\n", path.display()));
    out.push_str(&format!(
        "Total events  : {} (failures/gaps/fallbacks: {})\n",
        total,
        failure_events.len()
    ));

    if native_ok_count > 0 {
        let hit_rate = (native_ok_count as f64 / total as f64) * 100.0;
        let avg_ms = native_ok_ms_sum / native_ok_count as f64;
        out.push_str(&format!(
            "Native OK     : {} ({:.1}%), avg {:.2} ms\n",
            native_ok_count, hit_rate, avg_ms
        ));
    }

    if !opts.failures_only {
        out.push_str("\nOutcome breakdown:\n");
        let mut outcome_list: Vec<(&&str, &usize)> = by_outcome.iter().collect();
        outcome_list.sort_by(|a, b| b.1.cmp(a.1));
        for (k, v) in outcome_list {
            out.push_str(&format!("  {:<22} {:>5}\n", k, v));
        }
    }

    if ranked.is_empty() {
        out.push_str("\nNo failures or unsupported gaps recorded!\n");
        return Ok(out);
    }

    out.push_str(&format!(
        "\nTop Failure / Unsupported Buckets (top {}):\n",
        opts.limit
    ));
    for (idx, (bucket, count, sample, reason)) in ranked.iter().take(opts.limit).enumerate() {
        let pct = (*count as f64 / failure_events.len().max(1) as f64) * 100.0;
        out.push_str(&format!(
            "  {:>2}. [{:>4}x | {:>5.1}%] {}\n",
            idx + 1,
            count,
            pct,
            bucket
        ));
        if let Some(r) = reason {
            out.push_str(&format!("      reason : {}\n", truncate(r, 120)));
        }
        out.push_str(&format!("      sample : {}\n", truncate(sample, 120)));
    }

    out.push_str(&format!(
        "\nRecent Failures (last {}):\n",
        opts.limit.min(failure_events.len())
    ));
    for ev in failure_events.iter().rev().take(opts.limit) {
        out.push_str(&format!(
            "  - [{} | exit={} | {:.1}ms] {}\n",
            ev.outcome,
            ev.exit_code,
            ev.duration_ms,
            truncate(&ev.command, 120)
        ));
        if let Some(ref r) = ev.reason {
            out.push_str(&format!("    reason: {}\n", truncate(r, 120)));
        }
    }

    out.push_str("\nTip: Run `pwsh-rs --stats --export-toml` to export unique failure commands as conformance test drafts.\n");
    Ok(out)
}

fn render_failure_toml_draft(events: &[TelemetryEvent], limit: usize) -> String {
    let mut seen = HashMap::<String, &TelemetryEvent>::new();
    let mut ordered = Vec::new();
    for ev in events {
        if ev.outcome == "native_ok" || ev.command.trim().is_empty() {
            continue;
        }
        if !seen.contains_key(&ev.command) {
            seen.insert(ev.command.clone(), ev);
            ordered.push(ev);
        }
    }

    let mut out = String::new();
    out.push_str("suite = \"captured_failures\"\n\n");
    for (idx, ev) in ordered.into_iter().take(limit).enumerate() {
        let safe_bucket = ev
            .bucket
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
            .collect::<String>();
        let cmd_escaped = ev.command.replace('\\', "\\\\").replace('"', "\\\"");
        out.push_str(&format!("# bucket: {}\n", ev.bucket));
        if let Some(ref r) = ev.reason {
            out.push_str(&format!("# reason: {}\n", r));
        }
        out.push_str("[[cases]]\n");
        out.push_str(&format!(
            "id = \"gap_{:02}_{}\"\n",
            idx + 1,
            truncate(&safe_bucket, 40)
        ));
        out.push_str("category = \"captured\"\n");
        out.push_str(&format!("command = \"{}\"\n", cmd_escaped));
        out.push_str("mode = \"native\"\n\n");
    }
    out
}

fn truncate(s: &str, max_chars: usize) -> String {
    let single_line = s.replace('\r', " ").replace('\n', " ");
    if single_line.chars().count() <= max_chars {
        single_line
    } else {
        let cut: String = single_line.chars().take(max_chars).collect();
        format!("{}...", cut)
    }
}
