use std::io::{self, Read};
use std::path::PathBuf;

use base64::Engine;

use crate::telemetry::StatsOptions;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InventoryFormat {
    Tsv,
    Json,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CliAction {
    Command(String),
    CommandWithArgs { command: String, args: Vec<String> },
    File { path: String, args: Vec<String> },
    Interactive,
    Version,
    Stats(StatsOptions),
    Inventory(InventoryFormat),
    Fallback(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedCli {
    pub no_profile: bool,
    pub non_interactive: bool,
    pub no_logo: bool,
    pub no_exit: bool,
    pub login: bool,
    pub working_directory: Option<String>,
    pub action: CliAction,
}

/// Parse pwsh-compatible CLI flags.
/// Supports case-insensitive flags and common PowerShell short prefixes (-c, -nop, -noni, -nol, -ep, -enc, -wd).
pub fn parse_args(args: &[String]) -> Result<ParsedCli, String> {
    if args.is_empty() {
        return Ok(ParsedCli {
            no_profile: false,
            non_interactive: false,
            no_logo: false,
            no_exit: false,
            login: false,
            working_directory: None,
            action: CliAction::Interactive,
        });
    }

    let mut no_profile = false;
    let mut non_interactive = false;
    let mut no_logo = false;
    let mut no_exit = false;
    let mut login = false;
    let mut working_directory = None;

    let mut i = 0;
    // Handle `pwsh-rs --inventory [--json|--tsv]`
    if args
        .first()
        .is_some_and(|a| a.eq_ignore_ascii_case("--inventory"))
    {
        let mut fmt = InventoryFormat::Tsv;
        for opt in &args[1..] {
            match opt.to_ascii_lowercase().as_str() {
                "--json" => fmt = InventoryFormat::Json,
                "--tsv" => fmt = InventoryFormat::Tsv,
                other => return Err(format!("unknown --inventory option '{}'", other)),
            }
        }
        return Ok(ParsedCli {
            no_profile: true,
            non_interactive: true,
            no_logo: true,
            no_exit: false,
            login: false,
            working_directory: None,
            action: CliAction::Inventory(fmt),
        });
    }

    // Handle `pwsh-rs --stats [--failures] [--reset] [--export-toml] [--limit N] [--log PATH]`
    if args
        .first()
        .is_some_and(|a| a.eq_ignore_ascii_case("--stats"))
    {
        let mut opts = StatsOptions {
            log_path: None,
            limit: 15,
            reset: false,
            export_toml: false,
            failures_only: false,
        };
        let mut j = 1;
        while j < args.len() {
            match args[j].to_ascii_lowercase().as_str() {
                "--reset" | "--clear" => {
                    opts.reset = true;
                    j += 1;
                }
                "--export-toml" => {
                    opts.export_toml = true;
                    j += 1;
                }
                "--failures" => {
                    opts.failures_only = true;
                    j += 1;
                }
                "--limit" if j + 1 < args.len() => {
                    opts.limit = args[j + 1].parse().unwrap_or(15);
                    j += 2;
                }
                "--log" if j + 1 < args.len() => {
                    opts.log_path = Some(PathBuf::from(&args[j + 1]));
                    j += 2;
                }
                other => return Err(format!("unknown --stats option '{}'", other)),
            }
        }
        return Ok(ParsedCli {
            no_profile: true,
            non_interactive: true,
            no_logo: true,
            no_exit: false,
            login: false,
            working_directory: None,
            action: CliAction::Stats(opts),
        });
    }

    while i < args.len() {
        let arg = &args[i];
        if let Some(flag_raw) = strip_flag_prefix(arg) {
            let flag = flag_raw.to_ascii_lowercase();
            if is_flag(&flag, "noprofile", "nop") {
                no_profile = true;
                i += 1;
            } else if is_flag(&flag, "noninteractive", "noni") {
                non_interactive = true;
                i += 1;
            } else if is_flag(&flag, "nologo", "nol") {
                no_logo = true;
                i += 1;
            } else if is_flag(&flag, "noexit", "noe") {
                no_exit = true;
                i += 1;
            } else if is_flag(&flag, "login", "l") {
                login = true;
                i += 1;
            } else if is_flag(&flag, "executionpolicy", "ep") {
                if i + 1 >= args.len() {
                    return Err("missing value for -ExecutionPolicy".into());
                }
                i += 2;
            } else if is_flag(&flag, "workingdirectory", "wd") {
                if i + 1 >= args.len() {
                    return Err("missing value for -WorkingDirectory".into());
                }
                working_directory = Some(args[i + 1].clone());
                i += 2;
            } else if is_flag(&flag, "outputformat", "o") || flag == "of" {
                if i + 1 >= args.len() {
                    return Err(format!("missing value for {}", arg));
                }
                if !args[i + 1].eq_ignore_ascii_case("text") {
                    return Ok(ParsedCli {
                        no_profile,
                        non_interactive,
                        no_logo,
                        no_exit,
                        login,
                        working_directory,
                        action: CliAction::Fallback(format!(
                            "unsupported {} value '{}'",
                            arg,
                            args[i + 1]
                        )),
                    });
                }
                i += 2;
            } else if is_flag(&flag, "inputformat", "inp") || flag == "if" {
                if i + 1 >= args.len() {
                    return Err(format!("missing value for {}", arg));
                }
                if !args[i + 1].eq_ignore_ascii_case("text") {
                    return Ok(ParsedCli {
                        no_profile,
                        non_interactive,
                        no_logo,
                        no_exit,
                        login,
                        working_directory,
                        action: CliAction::Fallback(format!(
                            "unsupported {} value '{}'",
                            arg,
                            args[i + 1]
                        )),
                    });
                }
                i += 2;
            } else if is_flag(&flag, "version", "v") {
                return Ok(ParsedCli {
                    no_profile,
                    non_interactive,
                    no_logo,
                    no_exit,
                    login,
                    working_directory,
                    action: CliAction::Version,
                });
            } else if flag == "commandwithargs" || flag == "cwa" {
                if i + 1 >= args.len() {
                    return Err("missing command for -CommandWithArgs".into());
                }
                if args[i + 1] == "-" {
                    if i + 2 != args.len() {
                        return Err("too many parameters for -CommandWithArgs -".into());
                    }
                    let mut buf = String::new();
                    io::stdin()
                        .read_to_string(&mut buf)
                        .map_err(|e| format!("failed reading stdin: {}", e))?;
                    return Ok(ParsedCli {
                        no_profile,
                        non_interactive,
                        no_logo,
                        no_exit,
                        login,
                        working_directory,
                        action: CliAction::CommandWithArgs {
                            command: buf,
                            args: Vec::new(),
                        },
                    });
                }
                let command = args[i + 1].clone();
                let cmd_args = args[i + 2..].to_vec();
                return Ok(ParsedCli {
                    no_profile,
                    non_interactive,
                    no_logo,
                    no_exit,
                    login,
                    working_directory,
                    action: CliAction::CommandWithArgs {
                        command,
                        args: cmd_args,
                    },
                });
            } else if is_flag(&flag, "command", "c") {
                let rest = &args[i + 1..];
                if rest.is_empty() {
                    return Ok(ParsedCli {
                        no_profile,
                        non_interactive,
                        no_logo,
                        no_exit,
                        login,
                        working_directory,
                        action: CliAction::Command(String::new()),
                    });
                }
                if rest.len() == 1 && rest[0] == "-" {
                    let mut buf = String::new();
                    io::stdin()
                        .read_to_string(&mut buf)
                        .map_err(|e| format!("failed reading stdin: {}", e))?;
                    return Ok(ParsedCli {
                        no_profile,
                        non_interactive,
                        no_logo,
                        no_exit,
                        login,
                        working_directory,
                        action: CliAction::Command(buf),
                    });
                }
                // In pwsh, all remaining arguments after -Command are joined by a single space.
                let cmd = rest.join(" ");
                return Ok(ParsedCli {
                    no_profile,
                    non_interactive,
                    no_logo,
                    no_exit,
                    login,
                    working_directory,
                    action: CliAction::Command(cmd),
                });
            } else if is_flag(&flag, "encodedcommand", "e") {
                if i + 1 >= args.len() {
                    return Err("missing value for -EncodedCommand".into());
                }
                let decoded = decode_encoded_command(&args[i + 1])?;
                return Ok(ParsedCli {
                    no_profile,
                    non_interactive,
                    no_logo,
                    no_exit,
                    login,
                    working_directory,
                    action: CliAction::Command(decoded),
                });
            } else if is_flag(&flag, "file", "f") {
                if i + 1 >= args.len() {
                    return Err("missing path for -File".into());
                }
                let path = args[i + 1].clone();
                let script_args = args[i + 2..].to_vec();
                return Ok(ParsedCli {
                    no_profile,
                    non_interactive,
                    no_logo,
                    no_exit,
                    login,
                    working_directory,
                    action: CliAction::File {
                        path,
                        args: script_args,
                    },
                });
            } else {
                return Ok(ParsedCli {
                    no_profile,
                    non_interactive,
                    no_logo,
                    no_exit,
                    login,
                    working_directory,
                    action: CliAction::Fallback(format!("unrecognized CLI flag '{}'", arg)),
                });
            }
        } else {
            // Bare positional argument in pwsh defaults to -File (or -Command in some contexts); fallback safely.
            return Ok(ParsedCli {
                no_profile,
                non_interactive,
                no_logo,
                no_exit,
                login,
                working_directory,
                action: CliAction::Fallback(format!("positional CLI argument '{}'", arg)),
            });
        }
    }

    Ok(ParsedCli {
        no_profile,
        non_interactive,
        no_logo,
        no_exit,
        login,
        working_directory,
        action: CliAction::Interactive,
    })
}

fn strip_flag_prefix(arg: &str) -> Option<&str> {
    if let Some(rest) = arg.strip_prefix("--") {
        if !rest.is_empty() {
            return Some(rest);
        }
    }
    if let Some(rest) = arg.strip_prefix('-') {
        if !rest.is_empty() {
            return Some(rest);
        }
    }
    if let Some(rest) = arg.strip_prefix('/') {
        if !rest.is_empty() {
            return Some(rest);
        }
    }
    None
}

fn is_flag(flag: &str, full: &str, min_prefix: &str) -> bool {
    flag.len() >= min_prefix.len() && full.starts_with(flag)
}

pub fn decode_encoded_command(b64: &str) -> Result<String, String> {
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(b64.trim())
        .map_err(|e| format!("invalid base64 in -EncodedCommand: {}", e))?;
    if bytes.len() % 2 != 0 {
        return Err("invalid UTF-16LE byte length in -EncodedCommand".into());
    }
    let u16s: Vec<u16> = bytes
        .chunks_exact(2)
        .map(|chunk| u16::from_le_bytes([chunk[0], chunk[1]]))
        .collect();
    String::from_utf16(&u16s).map_err(|e| format!("invalid UTF-16LE in -EncodedCommand: {}", e))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_typical_agent_invocation() {
        let args: Vec<String> = vec!["-NoProfile", "-NonInteractive", "-Command", "echo hi"]
            .into_iter()
            .map(String::from)
            .collect();
        let parsed = parse_args(&args).unwrap();
        assert!(parsed.no_profile);
        assert!(parsed.non_interactive);
        assert_eq!(parsed.action, CliAction::Command("echo hi".into()));
    }

    #[test]
    fn decodes_encoded_command() {
        // "echo ok" in UTF-16LE base64
        let utf16: Vec<u8> = "echo ok"
            .encode_utf16()
            .flat_map(|c| c.to_le_bytes())
            .collect();
        let b64 = base64::engine::general_purpose::STANDARD.encode(utf16);
        let decoded = decode_encoded_command(&b64).unwrap();
        assert_eq!(decoded, "echo ok");
    }

    #[test]
    fn accepts_text_input_and_output_formats() {
        let args: Vec<String> = vec![
            "-NoProfile",
            "-NonInteractive",
            "-InputFormat",
            "Text",
            "-OutputFormat",
            "Text",
            "-Command",
            "echo ok",
        ]
        .into_iter()
        .map(String::from)
        .collect();
        let parsed = parse_args(&args).unwrap();
        assert!(parsed.no_profile);
        assert!(parsed.non_interactive);
        assert_eq!(parsed.action, CliAction::Command("echo ok".into()));

        let short_args: Vec<String> = vec!["-if", "text", "-of", "TEXT", "-c", "1+1"]
            .into_iter()
            .map(String::from)
            .collect();
        assert_eq!(
            parse_args(&short_args).unwrap().action,
            CliAction::Command("1+1".into())
        );

        let xml_out: Vec<String> = vec!["-OutputFormat", "Xml", "-Command", "echo ok"]
            .into_iter()
            .map(String::from)
            .collect();
        assert!(matches!(
            parse_args(&xml_out).unwrap().action,
            CliAction::Fallback(_)
        ));

        let xml_in: Vec<String> = vec!["-InputFormat", "XML", "-Command", "echo ok"]
            .into_iter()
            .map(String::from)
            .collect();
        assert!(matches!(
            parse_args(&xml_in).unwrap().action,
            CliAction::Fallback(_)
        ));

        let missing: Vec<String> = vec!["-InputFormat"].into_iter().map(String::from).collect();
        assert!(parse_args(&missing).is_err());

        let missing_out: Vec<String> = vec!["-OutputFormat"]
            .into_iter()
            .map(String::from)
            .collect();
        assert!(parse_args(&missing_out).is_err());
    }

    #[test]
    fn parses_command_with_args() {
        let args: Vec<String> = vec![
            "-NoProfile",
            "-InputFormat",
            "Text",
            "-OutputFormat",
            "Text",
            "-CommandWithArgs",
            "$args -join '|'",
            "hello world",
            "-flag",
            "$literal",
        ]
        .into_iter()
        .map(String::from)
        .collect();
        let parsed = parse_args(&args).unwrap();
        assert_eq!(
            parsed.action,
            CliAction::CommandWithArgs {
                command: "$args -join '|'".into(),
                args: vec!["hello world".into(), "-flag".into(), "$literal".into()],
            }
        );

        let cwa: Vec<String> = vec!["-cwa", "Write-Output $args.Count"]
            .into_iter()
            .map(String::from)
            .collect();
        assert_eq!(
            parse_args(&cwa).unwrap().action,
            CliAction::CommandWithArgs {
                command: "Write-Output $args.Count".into(),
                args: Vec::new(),
            }
        );

        let missing: Vec<String> = vec!["-CommandWithArgs"]
            .into_iter()
            .map(String::from)
            .collect();
        assert!(parse_args(&missing).is_err());
    }
}
