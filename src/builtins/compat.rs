use std::fs::{self, OpenOptions};
use std::io::Write;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::Value as JsonValue;

use crate::dotnet::datetime::make_timespan_ticks;
use crate::i18n;
use crate::value::{Value, make_fs_entry};

use super::{
    BuiltinContext, BuiltinResult, EvalArg, eol, expand_wildcard_paths, has_wildcard, is_param,
    resolve_path, strip_verbatim_prefix,
};

const TICKS_PER_MS: i64 = 10_000;
const TICKS_PER_SEC: i64 = 10_000_000;
const TICKS_PER_MIN: i64 = 60 * TICKS_PER_SEC;
const TICKS_PER_HOUR: i64 = 3600 * TICKS_PER_SEC;
const TICKS_PER_DAY: i64 = 86400 * TICKS_PER_SEC;

pub fn run_get_random(
    args: &[EvalArg],
    ctx: &mut BuiltinContext<'_>,
) -> Result<BuiltinResult, String> {
    let mut minimum: Option<i64> = None;
    let mut maximum: Option<i64> = None;
    let mut count: Option<usize> = None;
    let mut seed: Option<u64> = None;
    let mut explicit: Option<Vec<Value>> = None;

    let mut i = 0;
    while i < args.len() {
        if let Some(s) = args[i].as_str() {
            if is_param(&s, &["-minimum"]) && i + 1 < args.len() {
                minimum = Some(parse_i64_arg(&args[i + 1], "Minimum")?);
                i += 2;
                continue;
            }
            if is_param(&s, &["-maximum"]) && i + 1 < args.len() {
                maximum = Some(parse_i64_arg(&args[i + 1], "Maximum")?);
                i += 2;
                continue;
            }
            if is_param(&s, &["-count"]) && i + 1 < args.len() {
                let n = parse_i64_arg(&args[i + 1], "Count")?;
                if n < 0 {
                    return Ok(err("Get-Random: Count cannot be negative."));
                }
                count = Some(n as usize);
                i += 2;
                continue;
            }
            if is_param(&s, &["-setseed"]) && i + 1 < args.len() {
                let n = parse_i64_arg(&args[i + 1], "SetSeed")?;
                seed = Some(n as u64);
                i += 2;
                continue;
            }
            if is_param(&s, &["-inputobject"]) && i + 1 < args.len() {
                explicit = Some(flatten_arg_values(&args[i + 1]));
                i += 2;
                continue;
            }
            if s.starts_with('-') {
                return Err(format!("Get-Random unsupported arg '{}'", s));
            }
        }
        if explicit.is_none() {
            explicit = Some(flatten_arg_values(&args[i]));
        }
        i += 1;
    }

    if let Some(seed) = seed {
        reseed(seed);
    }

    if minimum.is_some() && maximum.is_none() {
        return Ok(err(
            "Get-Random: Minimum requires Maximum. The Maximum parameter is exclusive.",
        ));
    }
    if let (Some(min), Some(max)) = (minimum, maximum)
        && max <= min
    {
        return Ok(err(
            "Get-Random: Maximum must be greater than Minimum. Maximum is exclusive.",
        ));
    }

    let picked = if let Some(items) = explicit {
        sample_values(&items, count)
    } else if !ctx.input.is_empty() {
        sample_values(ctx.input, count)
    } else {
        let n = count.unwrap_or(1);
        let min = minimum.unwrap_or(0);
        let max = maximum.unwrap_or(i32::MAX as i64);
        let mut out = Vec::with_capacity(n);
        with_rng(|rng| {
            for _ in 0..n {
                out.push(Value::Int(rng.gen_range(min, max)));
            }
        });
        out
    };
    Ok(BuiltinResult::values(picked))
}

pub fn run_test_json(
    args: &[EvalArg],
    ctx: &mut BuiltinContext<'_>,
) -> Result<BuiltinResult, String> {
    let mut texts: Vec<String> = Vec::new();
    let mut i = 0;
    while i < args.len() {
        if let Some(s) = args[i].as_str() {
            if is_param(&s, &["-json"]) && i + 1 < args.len() {
                if let Some(list) = args[i + 1].as_str_list() {
                    texts.extend(list);
                }
                i += 2;
                continue;
            }
            if s.starts_with('-') {
                return Err(format!("Test-Json unsupported arg '{}'", s));
            }
        }
        if let Some(list) = args[i].as_str_list() {
            texts.extend(list);
        }
        i += 1;
    }
    if texts.is_empty() {
        texts = ctx
            .input
            .iter()
            .map(|v| v.to_ps_string())
            .filter(|s| !s.is_empty())
            .collect();
    }
    if texts.is_empty() {
        return Ok(err("Test-Json: Missing an argument for parameter 'Json'."));
    }

    let mut values = Vec::with_capacity(texts.len());
    let mut stderr = String::new();
    for text in texts {
        let ok = serde_json::from_str::<JsonValue>(text.trim()).is_ok();
        if !ok {
            stderr.push_str("Test-Json: Cannot parse the JSON.");
            stderr.push_str(eol());
        }
        values.push(Value::Bool(ok));
    }
    Ok(BuiltinResult {
        values,
        stderr: stderr.into_bytes(),
        success: true,
    })
}

pub fn run_new_temporary_file() -> Result<BuiltinResult, String> {
    static SEQ: AtomicU32 = AtomicU32::new(1);
    let dir = std::env::temp_dir();
    let mut last_err = String::from("failed to create a temporary file");
    for _ in 0..64 {
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let mixed = n ^ std::process::id().rotate_left(16);
        let path = dir.join(format!("tmp{mixed:08x}.tmp"));
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(mut file) => {
                let _ = file.flush();
                drop(file);
                let clean = fs::canonicalize(&path).unwrap_or(path);
                let shown = strip_verbatim_prefix(&clean);
                if let Some(entry) = make_fs_entry(&shown, &shown) {
                    return Ok(BuiltinResult::values(vec![Value::FsEntry(entry)]));
                }
                return Ok(BuiltinResult::values(vec![Value::String(
                    shown.to_string_lossy().into_owned(),
                )]));
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => last_err = e.to_string(),
        }
    }
    Ok(err(&format!("New-TemporaryFile: {last_err}")))
}

pub fn run_new_timespan(args: &[EvalArg]) -> Result<BuiltinResult, String> {
    let mut days = 0i64;
    let mut hours = 0i64;
    let mut minutes = 0i64;
    let mut seconds = 0i64;
    let mut millis = 0i64;
    let mut start: Option<Value> = None;
    let mut end: Option<Value> = None;
    let mut saw_component = false;

    let mut i = 0;
    while i < args.len() {
        if let Some(s) = args[i].as_str() {
            if is_param(&s, &["-days"]) && i + 1 < args.len() {
                days = parse_i64_arg(&args[i + 1], "Days")?;
                saw_component = true;
                i += 2;
                continue;
            }
            if is_param(&s, &["-hours"]) && i + 1 < args.len() {
                hours = parse_i64_arg(&args[i + 1], "Hours")?;
                saw_component = true;
                i += 2;
                continue;
            }
            if is_param(&s, &["-minutes"]) && i + 1 < args.len() {
                minutes = parse_i64_arg(&args[i + 1], "Minutes")?;
                saw_component = true;
                i += 2;
                continue;
            }
            if is_param(&s, &["-seconds"]) && i + 1 < args.len() {
                seconds = parse_i64_arg(&args[i + 1], "Seconds")?;
                saw_component = true;
                i += 2;
                continue;
            }
            if is_param(&s, &["-milliseconds"]) && i + 1 < args.len() {
                millis = parse_i64_arg(&args[i + 1], "Milliseconds")?;
                saw_component = true;
                i += 2;
                continue;
            }
            if is_param(&s, &["-start"]) && i + 1 < args.len() {
                start = arg_value(&args[i + 1]);
                i += 2;
                continue;
            }
            if is_param(&s, &["-end"]) && i + 1 < args.len() {
                end = arg_value(&args[i + 1]);
                i += 2;
                continue;
            }
            if s.starts_with('-') {
                return Err(format!("New-TimeSpan unsupported arg '{}'", s));
            }
        }
        i += 1;
    }

    if start.is_some() != end.is_some() {
        return Ok(err(
            "New-TimeSpan: -Start and -End must be specified together.",
        ));
    }
    let ticks = if let (Some(start), Some(end)) = (start, end) {
        let start_ticks = datetime_ticks(&start).ok_or_else(|| {
            "New-TimeSpan: -Start must be a DateTime (expected a Ticks property)".to_string()
        })?;
        let end_ticks = datetime_ticks(&end).ok_or_else(|| {
            "New-TimeSpan: -End must be a DateTime (expected a Ticks property)".to_string()
        })?;
        end_ticks.saturating_sub(start_ticks)
    } else if saw_component {
        days.saturating_mul(TICKS_PER_DAY)
            .saturating_add(hours.saturating_mul(TICKS_PER_HOUR))
            .saturating_add(minutes.saturating_mul(TICKS_PER_MIN))
            .saturating_add(seconds.saturating_mul(TICKS_PER_SEC))
            .saturating_add(millis.saturating_mul(TICKS_PER_MS))
    } else {
        0
    };
    Ok(BuiltinResult::values(vec![make_timespan_ticks(ticks)]))
}

pub fn run_convert_path(
    args: &[EvalArg],
    ctx: &mut BuiltinContext<'_>,
) -> Result<BuiltinResult, String> {
    let mut paths: Vec<(String, bool)> = Vec::new();
    let mut i = 0;
    while i < args.len() {
        if let Some(s) = args[i].as_str() {
            if is_param(&s, &["-path"]) && i + 1 < args.len() {
                if let Some(list) = args[i + 1].as_str_list() {
                    paths.extend(list.into_iter().map(|p| (p, false)));
                }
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
            if s.starts_with('-') {
                return Err(format!("Convert-Path unsupported arg '{}'", s));
            }
        }
        if let Some(list) = args[i].as_str_list() {
            paths.extend(list.into_iter().map(|p| (p, false)));
        }
        i += 1;
    }
    if paths.is_empty() {
        paths = ctx
            .input
            .iter()
            .map(|v| (v.to_ps_string(), false))
            .filter(|(s, _)| !s.is_empty())
            .collect();
    }
    if paths.is_empty() {
        return Ok(err("Convert-Path: Missing a path argument."));
    }

    let mut out = Vec::new();
    let mut stderr = String::new();
    let mut all_ok = true;
    for (raw, literal) in paths {
        let targets = if !literal && has_wildcard(&raw) {
            let hits = expand_wildcard_paths(ctx.cwd, &raw, false);
            if hits.is_empty() {
                all_ok = false;
                stderr.push_str(&i18n::err_path_not_found(
                    "Convert-Path",
                    &resolve_path(ctx.cwd, &raw),
                ));
                stderr.push_str(eol());
                continue;
            }
            hits
        } else {
            vec![resolve_path(ctx.cwd, &raw)]
        };
        for full in targets {
            match fs::canonicalize(&full) {
                Ok(canon) => {
                    let clean = strip_verbatim_prefix(&canon);
                    out.push(Value::String(clean.to_string_lossy().into_owned()));
                }
                Err(_) => {
                    all_ok = false;
                    stderr.push_str(&i18n::err_path_not_found("Convert-Path", &full));
                    stderr.push_str(eol());
                }
            }
        }
    }
    Ok(BuiltinResult {
        values: out,
        stderr: stderr.into_bytes(),
        success: all_ok,
    })
}

fn datetime_ticks(val: &Value) -> Option<i64> {
    let ticks = val.get_property("Ticks");
    if matches!(ticks, Value::Null) {
        None
    } else {
        ticks.to_i64()
    }
}

fn arg_value(arg: &EvalArg) -> Option<Value> {
    match arg {
        EvalArg::Value(v) => Some(v.clone()),
        EvalArg::List(v) => v.first().cloned(),
        EvalArg::ScriptBlock(_) => None,
    }
}

fn flatten_arg_values(arg: &EvalArg) -> Vec<Value> {
    match arg {
        EvalArg::Value(Value::Array(items)) => items.clone(),
        EvalArg::Value(v) => vec![v.clone()],
        EvalArg::List(items) => items.clone(),
        EvalArg::ScriptBlock(_) => Vec::new(),
    }
}

fn parse_i64_arg(arg: &EvalArg, name: &str) -> Result<i64, String> {
    let Some(raw) = arg.as_str() else {
        return Err(format!("Get-Random/New-TimeSpan: invalid -{name} value"));
    };
    raw.trim()
        .parse::<i64>()
        .map_err(|_| format!("invalid -{name} value '{raw}'"))
}

fn sample_values(items: &[Value], count: Option<usize>) -> Vec<Value> {
    if items.is_empty() {
        return Vec::new();
    }
    let Some(count) = count else {
        let idx = with_rng(|rng| rng.gen_index(items.len()));
        return vec![items[idx].clone()];
    };
    if count == 0 {
        return Vec::new();
    }
    if count >= items.len() {
        return items.to_vec();
    }
    let mut idxs: Vec<usize> = (0..items.len()).collect();
    with_rng(|rng| {
        for i in 0..count {
            let j = i + rng.gen_index(items.len() - i);
            idxs.swap(i, j);
        }
    });
    idxs.into_iter()
        .take(count)
        .map(|i| items[i].clone())
        .collect()
}

fn err(msg: &str) -> BuiltinResult {
    let mut text = msg.to_string();
    if !text.ends_with('\n') {
        text.push_str(eol());
    }
    BuiltinResult::error(text)
}

struct Rng {
    state: u64,
}

impl Rng {
    fn new(seed: u64) -> Self {
        let state = if seed == 0 {
            0xA5A5_A5A5_A5A5_A5A5
        } else {
            seed
        };
        Self { state }
    }

    fn next_u64(&mut self) -> u64 {
        let mut x = self.state;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        if x == 0 {
            x = 0x9E37_79B9_7F4A_7C15;
        }
        self.state = x;
        x
    }

    fn gen_range(&mut self, min: i64, max: i64) -> i64 {
        let span = max.saturating_sub(min);
        if span <= 0 {
            return min;
        }
        let span = span as u64;
        min + (self.next_u64() % span) as i64
    }

    fn gen_index(&mut self, len: usize) -> usize {
        if len <= 1 {
            return 0;
        }
        (self.next_u64() as usize) % len
    }
}

fn rng_slot() -> &'static Mutex<Rng> {
    static RNG: Mutex<Rng> = Mutex::new(Rng { state: 0 });
    &RNG
}

fn reseed(seed: u64) {
    let mut rng = rng_slot().lock().unwrap_or_else(|e| e.into_inner());
    *rng = Rng::new(seed);
}

fn with_rng<T>(f: impl FnOnce(&mut Rng) -> T) -> T {
    let mut rng = rng_slot().lock().unwrap_or_else(|e| e.into_inner());
    if rng.state == 0 {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0x1234_5678_9ABC_DEF0);
        let mixed = nanos ^ (std::process::id() as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        *rng = Rng::new(mixed);
    }
    f(&mut rng)
}
