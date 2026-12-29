use std::env;
use std::process::ExitCode;
use std::time::Instant;

use pwsh_rs::builtins::metadata;
use pwsh_rs::cli::{CliAction, InventoryFormat, parse_args};
use pwsh_rs::exec::{ExecOutcome, Executor};
use pwsh_rs::fallback::run_fallback;
use pwsh_rs::i18n;
use pwsh_rs::parser::{ParseOutcome, parse_script};
use pwsh_rs::platform;
use pwsh_rs::proc_guard;
use pwsh_rs::repl::run_repl;
use pwsh_rs::style;
use pwsh_rs::telemetry::{EventOutcome, record_event, run_stats};

fn main() -> ExitCode {
    let start = Instant::now();
    platform::init_console();
    proc_guard::install_ctrl_handler(false);

    let raw_args: Vec<String> = env::args().skip(1).collect();
    let trace = env_flag_true("PWSH_RS_TRACE");
    let fallback_enabled = is_fallback_enabled();
    let raw_cmd_display = raw_args.join(" ");

    let parsed_cli = match parse_args(&raw_args) {
        Ok(c) => c,
        Err(reason) => {
            return handle_unsupported(
                &raw_args,
                &raw_cmd_display,
                EventOutcome::UnsupportedCli,
                &reason,
                trace,
                fallback_enabled,
                start,
            );
        }
    };

    if let Some(ref wd) = parsed_cli.working_directory {
        if let Err(e) = env::set_current_dir(wd) {
            let msg = i18n::err_workdir(wd, &e);
            eprintln!(
                "{}",
                style::paint(&msg, style::ERROR, style::stderr_color_enabled())
            );
            return ExitCode::from(1);
        }
    }

    let no_logo = parsed_cli.no_logo;
    let no_exit = parsed_cli.no_exit;
    let login = parsed_cli.login;

    let (script, script_args, script_file_path) = match parsed_cli.action {
        CliAction::Command(cmd) => (cmd, Vec::new(), None),
        CliAction::CommandWithArgs { command, args } => (command, args, None),
        CliAction::File { path, args } => {
            let raw = match std::fs::read_to_string(&path) {
                Ok(s) => s.strip_prefix('\u{feff}').unwrap_or(&s).to_string(),
                Err(e) => {
                    let msg =
                        i18n::err_cannot_read_file("pwsh-rs", std::path::Path::new(&path), &e);
                    eprintln!(
                        "{}",
                        style::paint(&msg, style::ERROR, style::stderr_color_enabled())
                    );
                    return ExitCode::from(1);
                }
            };
            (raw, args, Some(std::path::PathBuf::from(path)))
        }
        CliAction::Interactive => {
            let mut executor = Executor::new();
            if login {
                let _ = executor.refresh_env_from_registry();
            }
            let code = run_repl(executor, no_logo, trace, fallback_enabled);
            return exit_code_from_i32(code);
        }
        CliAction::Stats(opts) => match run_stats(&opts) {
            Ok(report) => {
                print!("{}", report);
                return ExitCode::SUCCESS;
            }
            Err(e) => {
                eprintln!("pwsh-rs --stats error: {}", e);
                return ExitCode::from(1);
            }
        },
        CliAction::Inventory(fmt) => {
            let output = match fmt {
                InventoryFormat::Tsv => metadata::format_inventory_tsv(),
                InventoryFormat::Json => format!("{}\n", metadata::format_inventory_json()),
            };
            print!("{}", output);
            return ExitCode::SUCCESS;
        }
        CliAction::Fallback(reason) => {
            return handle_unsupported(
                &raw_args,
                &raw_cmd_display,
                EventOutcome::UnsupportedCli,
                &reason,
                trace,
                fallback_enabled,
                start,
            );
        }
        CliAction::Version => {
            if env_flag_true("PS_STEALTH") {
                println!("PowerShell 7.7.0");
            } else {
                println!(
                    "PowerShell-rs {} (PS_FALLBACK={})",
                    env!("CARGO_PKG_VERSION"),
                    if fallback_enabled { "1" } else { "0" }
                );
            }
            return ExitCode::SUCCESS;
        }
    };

    match parse_script(&script) {
        ParseOutcome::Ast(ast) => {
            let mut executor = Executor::new();
            if login {
                let _ = executor.refresh_env_from_registry();
            }
            if let Some(ref fp) = script_file_path {
                executor.set_script_path(fp);
            }
            let outcome = if script_args.is_empty() {
                executor.execute_script(&ast)
            } else {
                executor.execute_script_with_args(&ast, &script_args)
            };
            match outcome {
                ExecOutcome::Completed(code) => {
                    let ms = start.elapsed().as_secs_f64() * 1000.0;
                    let outcome = if code == 0 {
                        EventOutcome::NativeOk
                    } else {
                        EventOutcome::NativeErr
                    };
                    record_event(outcome, None, &script, code, ms);
                    if trace {
                        eprintln!("[pwsh-rs] mode=native exit={} ms={:.2}", code, ms);
                    }
                    if no_exit && executor.take_explicit_exit().is_none() {
                        let repl_code = run_repl(executor, no_logo, trace, fallback_enabled);
                        return exit_code_from_i32(repl_code);
                    }
                    exit_code_from_i32(code)
                }
                ExecOutcome::Fallback(reason) => handle_unsupported(
                    &raw_args,
                    &script,
                    EventOutcome::UnsupportedPreflight,
                    &reason,
                    trace,
                    fallback_enabled,
                    start,
                ),
            }
        }
        ParseOutcome::Fallback(reason) => handle_unsupported(
            &raw_args,
            &script,
            EventOutcome::UnsupportedParse,
            &reason,
            trace,
            fallback_enabled,
            start,
        ),
    }
}

/// Fallback is OFF by default (`PS_FALLBACK=0`).
/// Set `PS_FALLBACK=1` (or `true`) to opt in to transparent delegation to real `pwsh`.
/// `PWSH_RS_NO_FALLBACK=1` always overrides and forces fallback off.
fn is_fallback_enabled() -> bool {
    if env_flag_true("PWSH_RS_NO_FALLBACK") {
        return false;
    }
    env_flag_true("PS_FALLBACK")
}

fn env_flag_true(name: &str) -> bool {
    env::var_os(name).is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
}

fn handle_unsupported(
    raw_args: &[String],
    command_text: &str,
    gap_outcome: EventOutcome,
    reason: &str,
    trace: bool,
    fallback_enabled: bool,
    start: Instant,
) -> ExitCode {
    if !fallback_enabled {
        let ms = start.elapsed().as_secs_f64() * 1000.0;
        record_event(gap_outcome, Some(reason), command_text, 1, ms);
        let msg = i18n::format_unsupported(reason);
        eprintln!(
            "{}",
            style::paint(&msg, style::ERROR, style::stderr_color_enabled())
        );
        return ExitCode::from(1);
    }

    if trace {
        eprintln!("[pwsh-rs] mode=fallback reason={}", reason);
    }
    match run_fallback(raw_args) {
        Ok(code) => {
            let ms = start.elapsed().as_secs_f64() * 1000.0;
            let outcome = if code == 0 {
                EventOutcome::FallbackOk
            } else {
                EventOutcome::FallbackErr
            };
            record_event(outcome, Some(reason), command_text, code, ms);
            exit_code_from_i32(code)
        }
        Err(e) => {
            let ms = start.elapsed().as_secs_f64() * 1000.0;
            let msg = format!("fallback failed ({}): {}", reason, e);
            record_event(EventOutcome::FallbackErr, Some(&msg), command_text, 1, ms);
            eprintln!(
                "{}",
                style::paint(
                    &i18n::err_fallback_failed(&e),
                    style::ERROR,
                    style::stderr_color_enabled()
                )
            );
            ExitCode::from(1)
        }
    }
}

fn exit_code_from_i32(code: i32) -> ExitCode {
    ExitCode::from((code & 0xFF) as u8)
}
