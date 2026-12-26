use std::io::{self, BufRead, Write};
use std::time::Instant;

use crate::exec::{ExecOutcome, Executor};
use crate::fallback::run_fallback_with_env;
use crate::i18n;
use crate::parser::{ParseOutcome, parse_script};
use crate::proc_guard;
use crate::style;
use crate::telemetry::{EventOutcome, StatsOptions, record_event, run_stats};

pub fn run_repl(
    mut executor: Executor,
    no_logo: bool,
    trace: bool,
    fallback_enabled: bool,
) -> i32 {
    proc_guard::install_ctrl_handler(true);
    let color_out = style::stdout_color_enabled();
    let color_err = style::stderr_color_enabled();

    if !no_logo {
        let banner = i18n::repl_banner(env!("CARGO_PKG_VERSION"));
        println!("{}", style::paint(&banner, style::DIM, color_out));
    }

    let stdin = io::stdin();
    let mut reader = stdin.lock();
    let mut line_buf = String::new();
    let mut pending = String::new();

    loop {
        proc_guard::clear_interrupted();
        if pending.is_empty() {
            let ps = style::paint("PS ", style::BRIGHT_CYAN, color_out);
            let arrow_color = if executor.last_success() {
                style::TABLE_HEADER
            } else {
                style::ERROR
            };
            let arrow = style::paint("> ", arrow_color, color_out);
            print!("{}{}{}", ps, executor.cwd().display(), arrow);
        } else {
            print!("{}", style::paint(">> ", style::WARNING, color_out));
        }
        let _ = io::stdout().flush();

        line_buf.clear();
        match reader.read_line(&mut line_buf) {
            Ok(0) => {
                // On Windows, Ctrl+C while blocked in ReadConsoleW can return Ok(0) (ERROR_OPERATION_ABORTED).
                // Distinguish Ctrl+C cancellation from true EOF so REPL stays alive!
                if proc_guard::take_interrupted() {
                    pending.clear();
                    println!();
                    continue;
                }
                // EOF (Ctrl+Z / closed stdin)
                if !pending.trim().is_empty() {
                    if let Some(code) = eval_repl_input(
                        &mut executor,
                        pending.trim(),
                        trace,
                        fallback_enabled,
                    ) {
                        return code;
                    }
                }
                return 0;
            }
            Ok(_) => {
                if proc_guard::take_interrupted() {
                    pending.clear();
                    println!();
                    continue;
                }
            }
            Err(e) => {
                // ERROR_OPERATION_ABORTED (995) or Interrupted means Ctrl+C cancelled input
                if proc_guard::take_interrupted()
                    || e.kind() == io::ErrorKind::Interrupted
                    || e.raw_os_error() == Some(995)
                {
                    pending.clear();
                    println!();
                    continue;
                }
                let msg = i18n::err_stdin_read(&e);
                eprintln!("{}", style::paint(&msg, style::ERROR, color_err));
                return 1;
            }
        }

        pending.push_str(&line_buf);
        if needs_continuation(&pending) {
            continue;
        }

        let input = pending.trim().to_string();
        pending.clear();

        if input.is_empty() {
            continue;
        }

        // Built-in REPL convenience commands
        if input.eq_ignore_ascii_case("cls") || input.eq_ignore_ascii_case("clear-host") {
            print!("\x1b[2J\x1b[H");
            let _ = io::stdout().flush();
            continue;
        }
        if input.eq_ignore_ascii_case("--stats") {
            let opts = StatsOptions {
                log_path: None,
                limit: 15,
                reset: false,
                export_toml: false,
                failures_only: false,
            };
            match run_stats(&opts) {
                Ok(report) => print!("{}", report),
                Err(e) => eprintln!("pwsh-rs --stats error: {}", e),
            }
            continue;
        }

        if let Some(code) = eval_repl_input(&mut executor, &input, trace, fallback_enabled) {
            return code;
        }
    }
}

/// Returns `Some(exit_code)` only when the user explicitly ran `exit [N]`.
fn eval_repl_input(
    executor: &mut Executor,
    input: &str,
    trace: bool,
    fallback_enabled: bool,
) -> Option<i32> {
    let start = Instant::now();
    proc_guard::clear_interrupted();

    match parse_script(input) {
        ParseOutcome::Ast(ast) => match executor.execute_script(&ast) {
            ExecOutcome::Completed(code) => {
                let ms = start.elapsed().as_secs_f64() * 1000.0;
                let outcome = if code == 0 {
                    EventOutcome::NativeOk
                } else {
                    EventOutcome::NativeErr
                };
                record_event(outcome, None, input, code, ms);
                if trace {
                    eprintln!("[pwsh-rs] mode=native exit={} ms={:.2}", code, ms);
                }
                executor.take_explicit_exit()
            }
            ExecOutcome::Fallback(reason) => {
                handle_repl_unsupported(
                    executor,
                    input,
                    EventOutcome::UnsupportedPreflight,
                    &reason,
                    trace,
                    fallback_enabled,
                    start,
                );
                None
            }
        },
        ParseOutcome::Fallback(reason) => {
            handle_repl_unsupported(
                executor,
                input,
                EventOutcome::UnsupportedParse,
                &reason,
                trace,
                fallback_enabled,
                start,
            );
            None
        }
    }
}

fn handle_repl_unsupported(
    executor: &Executor,
    input: &str,
    gap_outcome: EventOutcome,
    reason: &str,
    trace: bool,
    fallback_enabled: bool,
    start: Instant,
) {
    if !fallback_enabled {
        let ms = start.elapsed().as_secs_f64() * 1000.0;
        record_event(gap_outcome, Some(reason), input, 1, ms);
        let msg = i18n::format_unsupported(reason);
        eprintln!("{}", style::paint(&msg, style::ERROR, style::stderr_color_enabled()));
        return;
    }

    if trace {
        eprintln!("[pwsh-rs] mode=fallback reason={}", reason);
    }
    let args = vec![
        "-NoProfile".to_string(),
        "-NonInteractive".to_string(),
        "-Command".to_string(),
        input.to_string(),
    ];
    let env_map = executor.env_overrides();
    match run_fallback_with_env(&args, Some(executor.cwd()), Some(&env_map)) {
        Ok(code) => {
            let ms = start.elapsed().as_secs_f64() * 1000.0;
            let outcome = if code == 0 {
                EventOutcome::FallbackOk
            } else {
                EventOutcome::FallbackErr
            };
            record_event(outcome, Some(reason), input, code, ms);
        }
        Err(e) => {
            let ms = start.elapsed().as_secs_f64() * 1000.0;
            let msg = format!("fallback failed ({}): {}", reason, e);
            record_event(EventOutcome::FallbackErr, Some(&msg), input, 1, ms);
            eprintln!(
                "{}",
                style::paint(&i18n::err_fallback_failed(&e), style::ERROR, style::stderr_color_enabled())
            );
        }
    }
}

/// Check if `{`, `(` are still unclosed (outside quotes) or line ends with backtick continuation.
fn needs_continuation(src: &str) -> bool {
    let trimmed = src.trim_end_matches(['\r', '\n']);
    if trimmed.ends_with('`') {
        return true;
    }
    let mut brace_depth = 0i32;
    let mut paren_depth = 0i32;
    let mut in_single = false;
    let mut in_double = false;
    let chars: Vec<char> = trimmed.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let ch = chars[i];
        if in_single {
            if ch == '\'' {
                if i + 1 < chars.len() && chars[i + 1] == '\'' {
                    i += 2;
                    continue;
                }
                in_single = false;
            }
            i += 1;
            continue;
        }
        if in_double {
            if ch == '`' && i + 1 < chars.len() {
                i += 2;
                continue;
            }
            if ch == '"' {
                in_double = false;
            }
            i += 1;
            continue;
        }
        match ch {
            '\'' => in_single = true,
            '"' => in_double = true,
            '{' => brace_depth += 1,
            '}' => brace_depth -= 1,
            '(' => paren_depth += 1,
            ')' => paren_depth -= 1,
            _ => {}
        }
        i += 1;
    }
    brace_depth > 0 || paren_depth > 0
}
