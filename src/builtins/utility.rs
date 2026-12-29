use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::thread;
use std::time::{Duration, Instant};

use jiff::tz::TimeZone;
use jiff::{Timestamp, ZonedDateTime};
use md5::Md5;
use sha1::Sha1;
use sha2::{Digest, Sha256, Sha384, Sha512};

use crate::i18n;
use crate::output::render_values_standalone;
use crate::value::Value;

use super::{
    BuiltinContext, BuiltinKind, BuiltinResult, EvalArg, ScriptBlockRunner, eol, input_to_lines,
    is_param, normalize_pipeline_input, resolve_path, strip_verbatim_prefix,
};

pub fn run(
    kind: BuiltinKind,
    args: &[EvalArg],
    ctx: &mut BuiltinContext<'_>,
    runner: &mut dyn ScriptBlockRunner,
) -> Result<BuiltinResult, String> {
    match kind {
        BuiltinKind::GetDate => run_get_date(args),
        BuiltinKind::GetFileHash => run_get_file_hash(args, ctx),
        BuiltinKind::StartSleep => run_start_sleep(args),
        BuiltinKind::MeasureCommand => run_measure_command(args, runner),
        BuiltinKind::ConvertFromCsv => run_convert_from_csv(args, ctx),
        BuiltinKind::ConvertToCsv => run_convert_to_csv(args, ctx),
        BuiltinKind::ImportCsv => run_import_csv(args, ctx),
        BuiltinKind::ExportCsv => run_export_csv(args, ctx),
        BuiltinKind::GroupObject => run_group_object(args, ctx),
        BuiltinKind::TeeObject => run_tee_object(args, ctx, runner),
        _ => unreachable!(),
    }
}

// --- Get-Date (jiff 1.1.1) ---

fn run_get_date(args: &[EvalArg]) -> Result<BuiltinResult, String> {
    let mut date_str: Option<String> = None;
    let mut unix_secs: Option<i64> = None;
    let mut year: Option<i16> = None;
    let mut month: Option<i8> = None;
    let mut day: Option<i8> = None;
    let mut hour: Option<i8> = None;
    let mut minute: Option<i8> = None;
    let mut second: Option<i8> = None;
    let mut millisecond: Option<i32> = None;
    let mut format_str: Option<String> = None;
    let mut uformat_str: Option<String> = None;
    let mut as_utc = false;

    let mut i = 0;
    while i < args.len() {
        if let Some(s) = args[i].as_str() {
            if is_param(&s, &["-asutc"]) {
                as_utc = true;
                i += 1;
                continue;
            }
            if is_param(&s, &["-date"]) && i + 1 < args.len() {
                date_str = args[i + 1].as_str();
                i += 2;
                continue;
            }
            if is_param(&s, &["-unixtimeseconds"]) && i + 1 < args.len() {
                unix_secs = args[i + 1].as_str().and_then(|v| v.parse().ok());
                i += 2;
                continue;
            }
            if is_param(&s, &["-year"]) && i + 1 < args.len() {
                year = args[i + 1].as_str().and_then(|v| v.parse().ok());
                i += 2;
                continue;
            }
            if is_param(&s, &["-month"]) && i + 1 < args.len() {
                month = args[i + 1].as_str().and_then(|v| v.parse().ok());
                i += 2;
                continue;
            }
            if is_param(&s, &["-day"]) && i + 1 < args.len() {
                day = args[i + 1].as_str().and_then(|v| v.parse().ok());
                i += 2;
                continue;
            }
            if is_param(&s, &["-hour"]) && i + 1 < args.len() {
                hour = args[i + 1].as_str().and_then(|v| v.parse().ok());
                i += 2;
                continue;
            }
            if is_param(&s, &["-minute"]) && i + 1 < args.len() {
                minute = args[i + 1].as_str().and_then(|v| v.parse().ok());
                i += 2;
                continue;
            }
            if is_param(&s, &["-second"]) && i + 1 < args.len() {
                second = args[i + 1].as_str().and_then(|v| v.parse().ok());
                i += 2;
                continue;
            }
            if is_param(&s, &["-millisecond"]) && i + 1 < args.len() {
                millisecond = args[i + 1].as_str().and_then(|v| v.parse().ok());
                i += 2;
                continue;
            }
            if is_param(&s, &["-format"]) && i + 1 < args.len() {
                format_str = args[i + 1].as_str();
                i += 2;
                continue;
            }
            if is_param(&s, &["-uformat"]) && i + 1 < args.len() {
                uformat_str = args[i + 1].as_str();
                i += 2;
                continue;
            }
            if !s.starts_with('-') && date_str.is_none() {
                date_str = Some(s);
                i += 1;
                continue;
            }
            return Err(format!("Get-Date unsupported arg '{}'", s));
        }
        i += 1;
    }

    let tz = if as_utc {
        TimeZone::UTC
    } else {
        TimeZone::system()
    };

    let mut dt: ZonedDateTime = if let Some(secs) = unix_secs {
        let ts = Timestamp::from_second(secs)
            .map_err(|e| format!("Get-Date invalid UnixTimeSeconds: {}", e))?;
        ZonedDateTime::new(ts, tz.clone())
    } else if let Some(ref raw) = date_str {
        parse_date_input(raw, &tz)?
    } else if as_utc {
        ZonedDateTime::new(Timestamp::now(), TimeZone::UTC)
    } else {
        ZonedDateTime::now()
    };

    if year.is_some()
        || month.is_some()
        || day.is_some()
        || hour.is_some()
        || minute.is_some()
        || second.is_some()
        || millisecond.is_some()
    {
        let y = year.unwrap_or(dt.year());
        let m = month.unwrap_or(dt.month());
        let d = day.unwrap_or(dt.day());
        let h = hour.unwrap_or(dt.hour());
        let min = minute.unwrap_or(dt.minute());
        let s = second.unwrap_or(dt.second());
        let ns = millisecond
            .map(|ms| ms * 1_000_000)
            .unwrap_or(dt.subsec_nanosecond());
        dt = jiff::civil::date(y, m, d)
            .at(h, min, s, ns)
            .to_zoned_datetime(tz)
            .map_err(|e| format!("Get-Date invalid components: {}", e))?;
    }

    if let Some(ref fmt) = format_str {
        let rendered = format_dotnet_datetime(&dt, fmt);
        return Ok(BuiltinResult::values(vec![Value::String(rendered)]));
    }
    if let Some(ref ufmt) = uformat_str {
        let rendered = jiff::fmt::strtime::format(ufmt, &dt)
            .map_err(|e| format!("Get-Date invalid -UFormat '{}': {}", ufmt, e))?;
        return Ok(BuiltinResult::values(vec![Value::String(rendered)]));
    }

    let obj = crate::dotnet::datetime::make_datetime_value(dt, as_utc);
    Ok(BuiltinResult::values(vec![obj]))
}

fn parse_date_input(raw: &str, tz: &TimeZone) -> Result<ZonedDateTime, String> {
    let trimmed = raw.trim();
    if let Ok(z) = trimmed.parse::<ZonedDateTime>() {
        return Ok(z.with_time_zone(tz.clone()));
    }
    if let Ok(ts) = trimmed.parse::<Timestamp>() {
        return Ok(ZonedDateTime::new(ts, tz.clone()));
    }
    if let Ok(cdt) = trimmed.parse::<jiff::civil::DateTime>() {
        return cdt
            .to_zoned_datetime(tz.clone())
            .map_err(|e| format!("Get-Date timezone error: {}", e));
    }
    if let Ok(cd) = trimmed.parse::<jiff::civil::Date>() {
        return cd
            .at(0, 0, 0, 0)
            .to_zoned_datetime(tz.clone())
            .map_err(|e| format!("Get-Date timezone error: {}", e));
    }
    // Support US slash dates like `11/1/2019` or `2019/11/1` (common in PowerShell scripts & tests)
    if let Some(cd) = parse_slash_date(trimmed) {
        return cd
            .at(0, 0, 0, 0)
            .to_zoned_datetime(tz.clone())
            .map_err(|e| format!("Get-Date timezone error: {}", e));
    }
    Err(format!("Get-Date cannot parse '{}'", raw))
}

fn parse_slash_date(s: &str) -> Option<jiff::civil::Date> {
    let date_part = s.split_whitespace().next()?;
    let parts: Vec<&str> = date_part.split('/').collect();
    if parts.len() != 3 {
        return None;
    }
    let a: i32 = parts[0].parse().ok()?;
    let b: i32 = parts[1].parse().ok()?;
    let c: i32 = parts[2].parse().ok()?;
    let (y, m, d) = if a >= 1000 {
        (a, b, c)
    } else if c >= 1000 {
        (c, a, b)
    } else {
        return None;
    };
    jiff::civil::Date::new(y as i16, m as i8, d as i8).ok()
}

fn format_dotnet_datetime(dt: &ZonedDateTime, fmt: &str) -> String {
    if fmt == "s" {
        return format!(
            "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}",
            dt.year(),
            dt.month(),
            dt.day(),
            dt.hour(),
            dt.minute(),
            dt.second()
        );
    }
    if fmt == "o" || fmt == "O" {
        return dt.timestamp().to_string();
    }

    let chars: Vec<char> = fmt.chars().collect();
    let mut out = String::with_capacity(fmt.len() + 16);
    let mut i = 0;

    let hour24 = dt.hour();
    let hour12 = match hour24 % 12 {
        0 => 12,
        h => h,
    };
    let ms = dt.subsec_nanosecond() / 1_000_000;

    while i < chars.len() {
        let ch = chars[i];
        if ch == '\\' && i + 1 < chars.len() {
            out.push(chars[i + 1]);
            i += 2;
            continue;
        }
        if ch == '\'' {
            i += 1;
            while i < chars.len() && chars[i] != '\'' {
                out.push(chars[i]);
                i += 1;
            }
            if i < chars.len() {
                i += 1;
            }
            continue;
        }

        let mut run = 1;
        while i + run < chars.len() && chars[i + run] == ch {
            run += 1;
        }

        match (ch, run) {
            ('y', 4..) => {
                out.push_str(&format!("{:04}", dt.year()));
                i += 4;
            }
            ('y', 2) => {
                out.push_str(&format!("{:02}", dt.year() % 100));
                i += 2;
            }
            ('M', 2) => {
                out.push_str(&format!("{:02}", dt.month()));
                i += 2;
            }
            ('M', 1) => {
                out.push_str(&format!("{}", dt.month()));
                i += 1;
            }
            ('d', 2) => {
                out.push_str(&format!("{:02}", dt.day()));
                i += 2;
            }
            ('d', 1) => {
                out.push_str(&format!("{}", dt.day()));
                i += 1;
            }
            ('H', 2) => {
                out.push_str(&format!("{:02}", hour24));
                i += 2;
            }
            ('H', 1) => {
                out.push_str(&format!("{}", hour24));
                i += 1;
            }
            ('h', 2) => {
                out.push_str(&format!("{:02}", hour12));
                i += 2;
            }
            ('h', 1) => {
                out.push_str(&format!("{}", hour12));
                i += 1;
            }
            ('m', 2) => {
                out.push_str(&format!("{:02}", dt.minute()));
                i += 2;
            }
            ('m', 1) => {
                out.push_str(&format!("{}", dt.minute()));
                i += 1;
            }
            ('s', 2) => {
                out.push_str(&format!("{:02}", dt.second()));
                i += 2;
            }
            ('s', 1) => {
                out.push_str(&format!("{}", dt.second()));
                i += 1;
            }
            ('f', 3) => {
                out.push_str(&format!("{:03}", ms));
                i += 3;
            }
            ('t', 2) => {
                out.push_str(if hour24 < 12 { "AM" } else { "PM" });
                i += 2;
            }
            ('z', 3..) => {
                let off_secs = dt.offset().seconds();
                let sign = if off_secs < 0 { '-' } else { '+' };
                let abs = off_secs.abs();
                out.push_str(&format!(
                    "{}{:02}:{:02}",
                    sign,
                    abs / 3600,
                    (abs % 3600) / 60
                ));
                i += 3;
            }
            _ => {
                out.push(ch);
                i += 1;
            }
        }
    }
    out
}

// --- Get-FileHash (RustCrypto sha2 0.11, sha1 0.11, md-5 0.11) ---

fn run_get_file_hash(
    args: &[EvalArg],
    ctx: &mut BuiltinContext<'_>,
) -> Result<BuiltinResult, String> {
    let eol = eol();
    let mut paths: Vec<String> = Vec::new();
    let mut algo = "SHA256".to_string();

    let mut i = 0;
    while i < args.len() {
        if let Some(s) = args[i].as_str() {
            if is_param(&s, &["-path", "-literalpath"]) && i + 1 < args.len() {
                if let Some(list) = args[i + 1].as_str_list() {
                    paths.extend(list);
                }
                i += 2;
                continue;
            }
            if is_param(&s, &["-algorithm"]) && i + 1 < args.len() {
                if let Some(a) = args[i + 1].as_str() {
                    algo = a.to_ascii_uppercase();
                }
                i += 2;
                continue;
            }
            if s.starts_with('-') {
                return Err(format!("Get-FileHash unsupported arg '{}'", s));
            }
        }
        if let Some(list) = args[i].as_str_list() {
            paths.extend(list);
        }
        i += 1;
    }

    if paths.is_empty() {
        for v in ctx.input {
            match v {
                Value::FsEntry(e) if !e.is_dir => {
                    paths.push(e.path.to_string_lossy().into_owned());
                }
                Value::String(s) => paths.push(s.clone()),
                _ => {}
            }
        }
    }

    if paths.is_empty() {
        return Err("Get-FileHash missing path".into());
    }

    let mut out = Vec::new();
    for raw in paths {
        let full = resolve_path(ctx.cwd, &raw);
        let mut file = match File::open(&full) {
            Ok(f) => f,
            Err(e) => {
                return Ok(BuiltinResult::error(format!(
                    "{}{eol}",
                    i18n::err_cannot_read_file("Get-FileHash", &full, &e)
                )));
            }
        };

        let hash_hex = match algo.as_str() {
            "SHA256" => hash_stream::<Sha256>(&mut file)?,
            "SHA384" => hash_stream::<Sha384>(&mut file)?,
            "SHA512" => hash_stream::<Sha512>(&mut file)?,
            "SHA1" => hash_stream::<Sha1>(&mut file)?,
            "MD5" => hash_stream::<Md5>(&mut file)?,
            other => return Err(format!("Get-FileHash unsupported algorithm '{}'", other)),
        };

        let canon = fs::canonicalize(&full).unwrap_or(full);
        let display = strip_verbatim_prefix(&canon).to_string_lossy().into_owned();

        out.push(Value::Object(vec![
            ("Algorithm".into(), Value::String(algo.clone())),
            ("Hash".into(), Value::String(hash_hex)),
            ("Path".into(), Value::String(display)),
        ]));
    }

    Ok(BuiltinResult::values(out))
}

fn hash_stream<D: Digest>(file: &mut File) -> Result<String, String> {
    let mut hasher = D::new();
    let mut buf = [0u8; 65536];
    loop {
        let n = file
            .read(&mut buf)
            .map_err(|e| format!("Get-FileHash read error: {}", e))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(digest.len() * 2);
    for b in digest {
        hex.push_str(&format!("{:02X}", b));
    }
    Ok(hex)
}

// --- Start-Sleep ---

fn run_start_sleep(args: &[EvalArg]) -> Result<BuiltinResult, String> {
    let mut duration: Option<Duration> = None;

    let mut i = 0;
    while i < args.len() {
        if let Some(s) = args[i].as_str() {
            if is_param(&s, &["-seconds", "-s"]) && i + 1 < args.len() {
                let secs: f64 = args[i + 1]
                    .as_str()
                    .and_then(|v| v.parse().ok())
                    .ok_or("Start-Sleep invalid -Seconds")?;
                duration = Some(Duration::from_secs_f64(secs.max(0.0)));
                i += 2;
                continue;
            }
            if is_param(&s, &["-milliseconds", "-m"]) && i + 1 < args.len() {
                let ms: u64 = args[i + 1]
                    .as_str()
                    .and_then(|v| v.parse().ok())
                    .ok_or("Start-Sleep invalid -Milliseconds")?;
                duration = Some(Duration::from_millis(ms));
                i += 2;
                continue;
            }
            if !s.starts_with('-') && duration.is_none() {
                let secs: f64 = s
                    .parse()
                    .map_err(|_| format!("Start-Sleep invalid seconds '{}'", s))?;
                duration = Some(Duration::from_secs_f64(secs.max(0.0)));
                i += 1;
                continue;
            }
            return Err(format!("Start-Sleep unsupported arg '{}'", s));
        }
        i += 1;
    }

    if let Some(d) = duration {
        let deadline = std::time::Instant::now() + d;
        while std::time::Instant::now() < deadline {
            if crate::proc_guard::is_interrupted() {
                return Ok(BuiltinResult::empty(false));
            }
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            thread::sleep(remaining.min(Duration::from_millis(50)));
        }
    }
    Ok(BuiltinResult::empty(true))
}

// --- Measure-Command ---

fn run_measure_command(
    args: &[EvalArg],
    runner: &mut dyn ScriptBlockRunner,
) -> Result<BuiltinResult, String> {
    let mut block = None;
    let mut i = 0;
    while i < args.len() {
        match &args[i] {
            EvalArg::ScriptBlock(b) => {
                block = Some(b);
                i += 1;
            }
            EvalArg::Value(v) => {
                let s = v.to_ps_string();
                if is_param(&s, &["-expression"]) && i + 1 < args.len() {
                    if let EvalArg::ScriptBlock(b) = &args[i + 1] {
                        block = Some(b);
                        i += 2;
                        continue;
                    }
                    return Err("Measure-Command -Expression expects ScriptBlock".into());
                }
                return Err(format!("Measure-Command unsupported arg '{}'", s));
            }
            _ => return Err("Measure-Command unsupported arg".into()),
        }
    }

    let Some(script) = block else {
        return Err("Measure-Command missing script block".into());
    };

    let start = Instant::now();
    // Measure-Command discards the script block's pipeline output, matching PowerShell.
    let _ = runner.eval_block_with_item(script, &Value::Null)?;
    let elapsed = start.elapsed();

    let total_secs = elapsed.as_secs_f64();
    let total_ms = total_secs * 1000.0;
    let secs_u64 = elapsed.as_secs();
    let days = (secs_u64 / 86400) as i64;
    let hours = ((secs_u64 % 86400) / 3600) as i64;
    let minutes = ((secs_u64 % 3600) / 60) as i64;
    let seconds = (secs_u64 % 60) as i64;
    let millis = elapsed.subsec_millis() as i64;
    let ticks = (elapsed.as_nanos() / 100) as i64;

    let obj = Value::Object(vec![
        ("Days".into(), Value::Int(days)),
        ("Hours".into(), Value::Int(hours)),
        ("Minutes".into(), Value::Int(minutes)),
        ("Seconds".into(), Value::Int(seconds)),
        ("Milliseconds".into(), Value::Int(millis)),
        ("Ticks".into(), Value::Int(ticks)),
        ("TotalSeconds".into(), Value::Float(total_secs)),
        ("TotalMilliseconds".into(), Value::Float(total_ms)),
    ]);
    Ok(BuiltinResult::values(vec![obj]))
}

// --- ConvertFrom-Csv / ConvertTo-Csv (csv 1.4.0) ---

fn run_convert_from_csv(
    args: &[EvalArg],
    ctx: &mut BuiltinContext<'_>,
) -> Result<BuiltinResult, String> {
    let mut delimiter = b',';
    let mut custom_headers: Option<Vec<String>> = None;
    let mut input_lines: Option<Vec<String>> = None;

    let mut i = 0;
    while i < args.len() {
        if let Some(s) = args[i].as_str() {
            if is_param(&s, &["-delimiter"]) && i + 1 < args.len() {
                if let Some(d) = args[i + 1].as_str() {
                    delimiter = d.bytes().next().unwrap_or(b',');
                }
                i += 2;
                continue;
            }
            if is_param(&s, &["-header"]) && i + 1 < args.len() {
                custom_headers = args[i + 1].as_str_list();
                i += 2;
                continue;
            }
            if is_param(&s, &["-inputobject"]) && i + 1 < args.len() {
                input_lines = args[i + 1].as_str_list();
                i += 2;
                continue;
            }
            if s.starts_with('-') {
                return Err(format!("ConvertFrom-Csv unsupported arg '{}'", s));
            }
        }
        if input_lines.is_none() {
            input_lines = args[i].as_str_list();
        }
        i += 1;
    }

    let raw = match input_lines {
        Some(lines) => lines.join("\n"),
        None => input_to_lines(ctx.input).join("\n"),
    };
    match parse_csv_text("ConvertFrom-Csv", &raw, delimiter, custom_headers) {
        Ok(out) => Ok(BuiltinResult::values(out)),
        Err(e) => Ok(BuiltinResult::error(format!("{e}{}", eol()))),
    }
}

fn run_convert_to_csv(
    args: &[EvalArg],
    ctx: &mut BuiltinContext<'_>,
) -> Result<BuiltinResult, String> {
    let mut delimiter = b',';
    let mut quote_style = csv::QuoteStyle::Always; // PowerShell 7 default
    let mut explicit_input: Option<Vec<Value>> = None;

    let mut i = 0;
    while i < args.len() {
        if let Some(s) = args[i].as_str() {
            if is_param(&s, &["-notypeinformation"]) {
                i += 1;
                continue;
            }
            if is_param(&s, &["-delimiter"]) && i + 1 < args.len() {
                if let Some(d) = args[i + 1].as_str() {
                    delimiter = d.bytes().next().unwrap_or(b',');
                }
                i += 2;
                continue;
            }
            if is_param(&s, &["-usequotes"]) && i + 1 < args.len() {
                if let Some(q) = args[i + 1].as_str() {
                    quote_style = match q.to_ascii_lowercase().as_str() {
                        "always" => csv::QuoteStyle::Always,
                        "asneeded" => csv::QuoteStyle::Necessary,
                        "never" => csv::QuoteStyle::Never,
                        other => {
                            return Err(format!("ConvertTo-Csv invalid -UseQuotes '{}'", other));
                        }
                    };
                }
                i += 2;
                continue;
            }
            if is_param(&s, &["-inputobject"]) && i + 1 < args.len() {
                if let EvalArg::Value(v) = &args[i + 1] {
                    explicit_input = Some(match v {
                        Value::Array(a) => a.clone(),
                        other => vec![other.clone()],
                    });
                }
                i += 2;
                continue;
            }
            if s.starts_with('-') {
                return Err(format!("ConvertTo-Csv unsupported arg '{}'", s));
            }
        }
        i += 1;
    }

    let items = explicit_input.unwrap_or_else(|| normalize_pipeline_input(ctx.input));
    if items.is_empty() {
        return Ok(BuiltinResult::empty(true));
    }
    let text = objects_to_csv("ConvertTo-Csv", &items, delimiter, quote_style, true)?;
    let lines: Vec<Value> = text.lines().map(|l| Value::String(l.to_string())).collect();
    Ok(BuiltinResult::values(lines))
}

fn run_import_csv(args: &[EvalArg], ctx: &mut BuiltinContext<'_>) -> Result<BuiltinResult, String> {
    let mut delimiter = b',';
    let mut custom_headers: Option<Vec<String>> = None;
    let mut paths: Vec<(String, bool)> = Vec::new();

    let mut i = 0;
    while i < args.len() {
        if let Some(s) = args[i].as_str() {
            if is_param(&s, &["-delimiter"]) && i + 1 < args.len() {
                if let Some(d) = args[i + 1].as_str() {
                    delimiter = d.bytes().next().unwrap_or(b',');
                }
                i += 2;
                continue;
            }
            if is_param(&s, &["-header"]) && i + 1 < args.len() {
                custom_headers = args[i + 1].as_str_list();
                i += 2;
                continue;
            }
            if is_param(&s, &["-encoding"]) && i + 1 < args.len() {
                i += 2;
                continue;
            }
            if is_param(&s, &["-literalpath"]) && i + 1 < args.len() {
                if let Some(list) = args[i + 1].as_str_list() {
                    paths.extend(list.into_iter().map(|p| (p, true)));
                }
                i += 2;
                continue;
            }
            if is_param(&s, &["-path"]) && i + 1 < args.len() {
                if let Some(list) = args[i + 1].as_str_list() {
                    paths.extend(list.into_iter().map(|p| (p, false)));
                }
                i += 2;
                continue;
            }
            if s.starts_with('-') {
                return Err(format!("Import-Csv unsupported arg '{}'", s));
            }
        }
        if let Some(list) = args[i].as_str_list() {
            paths.extend(list.into_iter().map(|p| (p, false)));
        }
        i += 1;
    }
    if paths.is_empty() {
        return Ok(BuiltinResult::error(format!(
            "Import-Csv: Missing a path argument.{eol}",
            eol = eol()
        )));
    }

    let mut out = Vec::new();
    for (raw, _literal) in paths {
        let full = resolve_path(ctx.cwd, &raw);
        let bytes = match fs::read(&full) {
            Ok(b) => b,
            Err(e) => {
                return Ok(BuiltinResult::error(format!(
                    "Import-Csv: Cannot read '{}': {e}{}",
                    full.display(),
                    eol()
                )));
            }
        };
        let text = decode_text(&bytes);
        let rows = match parse_csv_text("Import-Csv", &text, delimiter, custom_headers.clone()) {
            Ok(rows) => rows,
            Err(e) => return Ok(BuiltinResult::error(format!("{e}{}", eol()))),
        };
        out.extend(rows);
    }
    Ok(BuiltinResult::values(out))
}

fn run_export_csv(args: &[EvalArg], ctx: &mut BuiltinContext<'_>) -> Result<BuiltinResult, String> {
    let mut delimiter = b',';
    let mut quote_style = csv::QuoteStyle::Always;
    let mut path: Option<(String, bool)> = None;
    let mut append = false;
    let mut noclobber = false;
    let mut explicit_input: Option<Vec<Value>> = None;

    let mut i = 0;
    while i < args.len() {
        if let Some(s) = args[i].as_str() {
            if is_param(&s, &["-notypeinformation", "-append", "-force"]) {
                if is_param(&s, &["-append"]) {
                    append = true;
                }
                i += 1;
                continue;
            }
            if is_param(&s, &["-noclobber"]) {
                noclobber = true;
                i += 1;
                continue;
            }
            if is_param(&s, &["-delimiter"]) && i + 1 < args.len() {
                if let Some(d) = args[i + 1].as_str() {
                    delimiter = d.bytes().next().unwrap_or(b',');
                }
                i += 2;
                continue;
            }
            if is_param(&s, &["-usequotes"]) && i + 1 < args.len() {
                if let Some(q) = args[i + 1].as_str() {
                    quote_style = match q.to_ascii_lowercase().as_str() {
                        "always" => csv::QuoteStyle::Always,
                        "asneeded" => csv::QuoteStyle::Necessary,
                        "never" => csv::QuoteStyle::Never,
                        other => {
                            return Err(format!("Export-Csv invalid -UseQuotes '{}'", other));
                        }
                    };
                }
                i += 2;
                continue;
            }
            if is_param(&s, &["-encoding"]) && i + 1 < args.len() {
                i += 2;
                continue;
            }
            if is_param(&s, &["-inputobject"]) && i + 1 < args.len() {
                if let EvalArg::Value(v) = &args[i + 1] {
                    explicit_input = Some(match v {
                        Value::Array(a) => a.clone(),
                        other => vec![other.clone()],
                    });
                }
                i += 2;
                continue;
            }
            if is_param(&s, &["-literalpath"]) && i + 1 < args.len() {
                path = args[i + 1].as_str().map(|p| (p, true));
                i += 2;
                continue;
            }
            if is_param(&s, &["-path"]) && i + 1 < args.len() {
                path = args[i + 1].as_str().map(|p| (p, false));
                i += 2;
                continue;
            }
            if s.starts_with('-') {
                return Err(format!("Export-Csv unsupported arg '{}'", s));
            }
            if path.is_none() {
                path = Some((s, false));
            }
        }
        i += 1;
    }

    let Some((raw, _)) = path else {
        return Ok(BuiltinResult::error(format!(
            "Export-Csv: Missing a path argument.{eol}",
            eol = eol()
        )));
    };
    let full = resolve_path(ctx.cwd, &raw);
    if noclobber && !append && full.exists() {
        return Ok(BuiltinResult::error(format!(
            "Export-Csv: The file '{}' already exists.{eol}",
            full.display(),
            eol = eol()
        )));
    }
    let items = explicit_input.unwrap_or_else(|| normalize_pipeline_input(ctx.input));
    if items.is_empty() {
        return Ok(BuiltinResult::empty(true));
    }

    let existing_nonempty =
        append && full.is_file() && fs::metadata(&full).is_ok_and(|m| m.len() > 0);
    let text = objects_to_csv(
        "Export-Csv",
        &items,
        delimiter,
        quote_style,
        !existing_nonempty,
    )?;
    let payload = if cfg!(windows) {
        text.replace("\r\n", "\n").replace('\n', "\r\n")
    } else {
        text
    };
    let mut file = if append {
        OpenOptions::new().create(true).append(true).open(&full)
    } else {
        OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&full)
    }
    .map_err(|e| format!("Export-Csv: Cannot open '{}': {e}", full.display()))?;
    file.write_all(payload.as_bytes())
        .map_err(|e| format!("Export-Csv: Cannot write '{}': {e}", full.display()))?;
    Ok(BuiltinResult::empty(true))
}

fn decode_text(bytes: &[u8]) -> String {
    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    String::from_utf8_lossy(bytes).into_owned()
}

fn parse_csv_text(
    cmd: &str,
    raw: &str,
    delimiter: u8,
    custom_headers: Option<Vec<String>>,
) -> Result<Vec<Value>, String> {
    if raw.trim().is_empty() {
        return Ok(Vec::new());
    }
    let has_headers = custom_headers.is_none();
    let mut rdr = csv::ReaderBuilder::new()
        .delimiter(delimiter)
        .has_headers(has_headers)
        .flexible(true)
        .from_reader(raw.as_bytes());
    let headers: Vec<String> = match custom_headers {
        Some(h) => h,
        None => rdr
            .headers()
            .map_err(|e| format!("{cmd} header error: {e}"))?
            .iter()
            .map(String::from)
            .collect(),
    };
    let mut out = Vec::new();
    for rec in rdr.records() {
        let record = rec.map_err(|e| format!("{cmd} parse error: {e}"))?;
        let mut props = Vec::with_capacity(headers.len());
        for (idx, col) in headers.iter().enumerate() {
            let val = record.get(idx).unwrap_or("").to_string();
            props.push((col.clone(), Value::String(val)));
        }
        out.push(Value::Object(props));
    }
    Ok(out)
}

fn csv_headers(item: &Value) -> Vec<String> {
    match item {
        Value::Object(e) => e.iter().map(|(k, _)| k.clone()).collect(),
        Value::Hashtable(ht) => ht.iter().map(|(k, _)| k.clone()).collect(),
        Value::FsEntry(_) => vec!["Name".into(), "FullName".into(), "Length".into()],
        _ => vec!["Length".into()],
    }
}

fn objects_to_csv(
    cmd: &str,
    items: &[Value],
    delimiter: u8,
    quote_style: csv::QuoteStyle,
    include_header: bool,
) -> Result<String, String> {
    let headers = csv_headers(&items[0]);
    let mut wtr = csv::WriterBuilder::new()
        .delimiter(delimiter)
        .quote_style(quote_style)
        .from_writer(Vec::new());
    if include_header {
        wtr.write_record(&headers)
            .map_err(|e| format!("{cmd} write error: {e}"))?;
    }
    for item in items {
        let row: Vec<String> = headers
            .iter()
            .map(|h| item.get_property(h).to_ps_string())
            .collect();
        wtr.write_record(&row)
            .map_err(|e| format!("{cmd} write error: {e}"))?;
    }
    let bytes = wtr
        .into_inner()
        .map_err(|e| format!("{cmd} flush error: {e}"))?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

// --- Group-Object ---

fn run_group_object(
    args: &[EvalArg],
    ctx: &mut BuiltinContext<'_>,
) -> Result<BuiltinResult, String> {
    let mut props: Vec<String> = Vec::new();
    let mut no_element = false;
    let mut as_hashtable = false;
    let mut case_sensitive = false;

    let mut i = 0;
    while i < args.len() {
        if let Some(s) = args[i].as_str() {
            if is_param(&s, &["-noelement"]) {
                no_element = true;
                i += 1;
                continue;
            }
            if is_param(&s, &["-ashashtable"]) {
                as_hashtable = true;
                i += 1;
                continue;
            }
            if is_param(&s, &["-casesensitive"]) {
                case_sensitive = true;
                i += 1;
                continue;
            }
            if is_param(&s, &["-property"]) && i + 1 < args.len() {
                if let Some(list) = args[i + 1].as_str_list() {
                    props.extend(list);
                }
                i += 2;
                continue;
            }
            if s.starts_with('-') {
                return Err(format!("Group-Object unsupported arg '{}'", s));
            }
        }
        if let Some(list) = args[i].as_str_list() {
            props.extend(list);
        }
        i += 1;
    }

    let items = normalize_pipeline_input(ctx.input);
    // Preserve first-seen group order (matches PowerShell Group-Object)
    let mut groups: Vec<(String, String, Vec<Value>)> = Vec::new();

    for item in items {
        let display_key = if props.is_empty() {
            item.to_ps_string()
        } else {
            props
                .iter()
                .map(|p| item.get_property(p).to_ps_string())
                .collect::<Vec<_>>()
                .join(", ")
        };
        let norm_key = if case_sensitive {
            display_key.clone()
        } else {
            display_key.to_lowercase()
        };

        if let Some(entry) = groups.iter_mut().find(|(k, _, _)| k == &norm_key) {
            entry.2.push(item);
        } else {
            groups.push((norm_key, display_key, vec![item]));
        }
    }

    if as_hashtable {
        let entries = groups
            .into_iter()
            .map(|(_, display, vals)| (display, Value::Array(vals)))
            .collect();
        return Ok(BuiltinResult::values(vec![Value::Hashtable(
            crate::value::PsHashtable::from_entries(entries),
        )]));
    }

    let out: Vec<Value> = groups
        .into_iter()
        .map(|(_, display, vals)| {
            let count = vals.len() as i64;
            let mut fields = vec![
                ("Count".into(), Value::Int(count)),
                ("Name".into(), Value::String(display)),
            ];
            if !no_element {
                fields.push(("Group".into(), Value::Array(vals)));
            }
            Value::Object(fields)
        })
        .collect();

    Ok(BuiltinResult::values(out))
}

// --- Tee-Object ---

fn run_tee_object(
    args: &[EvalArg],
    ctx: &mut BuiltinContext<'_>,
    runner: &mut dyn ScriptBlockRunner,
) -> Result<BuiltinResult, String> {
    let mut file_path: Option<String> = None;
    let mut variable: Option<String> = None;
    let mut append = false;

    let mut i = 0;
    while i < args.len() {
        if let Some(s) = args[i].as_str() {
            if is_param(&s, &["-append"]) {
                append = true;
                i += 1;
                continue;
            }
            if is_param(&s, &["-filepath", "-literalpath"]) && i + 1 < args.len() {
                file_path = args[i + 1].as_str();
                i += 2;
                continue;
            }
            if is_param(&s, &["-variable"]) && i + 1 < args.len() {
                variable = args[i + 1].as_str();
                i += 2;
                continue;
            }
            if !s.starts_with('-') && file_path.is_none() && variable.is_none() {
                file_path = Some(s);
                i += 1;
                continue;
            }
            return Err(format!("Tee-Object unsupported arg '{}'", s));
        }
        i += 1;
    }

    let passthrough = ctx.input.to_vec();

    if let Some(ref var_name) = variable {
        let val = match passthrough.len() {
            0 => Value::Null,
            1 => passthrough[0].clone(),
            _ => Value::Array(passthrough.clone()),
        };
        runner.set_var(var_name, val);
    } else if let Some(ref path_str) = file_path {
        let full = resolve_path(ctx.cwd, path_str);
        let bytes = render_values_standalone(&passthrough);
        let mut f = OpenOptions::new()
            .create(true)
            .write(true)
            .append(append)
            .truncate(!append)
            .open(&full)
            .map_err(|e| format!("Tee-Object failed opening '{}': {}", full.display(), e))?;
        f.write_all(&bytes)
            .map_err(|e| format!("Tee-Object failed writing '{}': {}", full.display(), e))?;
    } else {
        return Err("Tee-Object requires -FilePath or -Variable".into());
    }

    Ok(BuiltinResult::values(passthrough))
}
