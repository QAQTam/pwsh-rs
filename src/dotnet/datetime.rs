use jiff::tz::TimeZone;
use jiff::{Span, Timestamp, ZonedDateTime};

use crate::value::Value;

use super::{
    DotNetCtx, DotNetError, DotNetObject, DotNetRegistry, DotNetType, InvokeResult, wrap_obj,
};

pub fn register(reg: &mut DotNetRegistry) {
    reg.register(DateTimeType);
    reg.register(DateTimeOffsetType);
    reg.register(TimeSpanType);
    reg.register(GuidType);
}

pub fn make_datetime_value(dt: ZonedDateTime, is_utc: bool) -> Value {
    wrap_obj(DateTimeObj::from_zdt(dt, is_utc))
}

pub fn make_datetime_from_system_time(time: std::time::SystemTime) -> Value {
    let ts = Timestamp::try_from(time).unwrap_or(Timestamp::UNIX_EPOCH);
    let dt = ZonedDateTime::new(ts, TimeZone::system());
    wrap_obj(DateTimeObj::from_zdt(dt, false))
}

pub fn make_timespan_ticks(ticks: i64) -> Value {
    wrap_obj(TimeSpanObj { ticks })
}

// 1 tick = 100 nanoseconds; .NET epoch is 0001-01-01T00:00:00Z
// Unix epoch (1970-01-01) in .NET ticks = 621_355_968_000_000_000
const UNIX_EPOCH_TICKS: i64 = 621_355_968_000_000_000;
const TICKS_PER_MS: i64 = 10_000;
const TICKS_PER_SEC: i64 = 10_000_000;
const TICKS_PER_MIN: i64 = 60 * TICKS_PER_SEC;
const TICKS_PER_HOUR: i64 = 3600 * TICKS_PER_SEC;
const TICKS_PER_DAY: i64 = 86400 * TICKS_PER_SEC;

// --- [datetime] / [System.DateTime] ---

#[derive(Debug, Clone)]
struct DateTimeObj {
    dt: ZonedDateTime,
    is_utc: bool,
}

impl DateTimeObj {
    fn from_zdt(dt: ZonedDateTime, is_utc: bool) -> Self {
        Self { dt, is_utc }
    }

    fn ticks(&self) -> i64 {
        let secs = self.dt.timestamp().as_second();
        let nanos = self.dt.timestamp().subsec_nanosecond() as i64;
        let offset_secs = self.dt.offset().seconds() as i64;
        let wall_secs = if self.is_utc {
            secs
        } else {
            secs + offset_secs
        };
        UNIX_EPOCH_TICKS
            .saturating_add(wall_secs.saturating_mul(TICKS_PER_SEC))
            .saturating_add(nanos / 100)
    }

    fn format_str(&self, fmt: &str) -> String {
        match fmt {
            "s" => format!(
                "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}",
                self.dt.year(),
                self.dt.month(),
                self.dt.day(),
                self.dt.hour(),
                self.dt.minute(),
                self.dt.second()
            ),
            "o" | "O" => self.dt.timestamp().to_string(),
            "d" => format!(
                "{:02}/{:02}/{:04}",
                self.dt.month(),
                self.dt.day(),
                self.dt.year()
            ),
            "D" => format!(
                "{}, {} {}, {:04}",
                weekday_name(self.dt.weekday()),
                month_name(self.dt.month()),
                self.dt.day(),
                self.dt.year()
            ),
            "t" => format!("{:02}:{:02}", self.dt.hour(), self.dt.minute()),
            "T" => format!(
                "{:02}:{:02}:{:02}",
                self.dt.hour(),
                self.dt.minute(),
                self.dt.second()
            ),
            _ => format_dotnet_pattern(&self.dt, fmt),
        }
    }
}

impl DotNetObject for DateTimeObj {
    fn type_name(&self) -> &'static str {
        "System.DateTime"
    }

    fn to_ps_string(&self) -> String {
        format!(
            "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
            self.dt.year(),
            self.dt.month(),
            self.dt.day(),
            self.dt.hour(),
            self.dt.minute(),
            self.dt.second()
        )
    }

    fn get_prop(&self, prop: &str) -> Value {
        match prop.to_ascii_lowercase().as_str() {
            "year" => Value::Int(self.dt.year() as i64),
            "month" => Value::Int(self.dt.month() as i64),
            "day" => Value::Int(self.dt.day() as i64),
            "hour" => Value::Int(self.dt.hour() as i64),
            "minute" => Value::Int(self.dt.minute() as i64),
            "second" => Value::Int(self.dt.second() as i64),
            "millisecond" => Value::Int((self.dt.subsec_nanosecond() / 1_000_000) as i64),
            "dayofweek" => Value::String(weekday_name(self.dt.weekday()).into()),
            "dayofyear" => Value::Int(self.dt.day_of_year() as i64),
            "ticks" => Value::Int(self.ticks()),
            "datetime" => Value::String(self.to_ps_string()),
            "kind" => Value::String(if self.is_utc { "Utc" } else { "Local" }.into()),
            "date" => {
                let d = self
                    .dt
                    .date()
                    .at(0, 0, 0, 0)
                    .to_zoned_datetime(self.dt.time_zone().clone())
                    .unwrap_or_else(|_| self.dt.clone());
                wrap_obj(DateTimeObj::from_zdt(d, self.is_utc))
            }
            "timeofday" => {
                let ticks = (self.dt.hour() as i64) * TICKS_PER_HOUR
                    + (self.dt.minute() as i64) * TICKS_PER_MIN
                    + (self.dt.second() as i64) * TICKS_PER_SEC
                    + (self.dt.subsec_nanosecond() as i64) / 100;
                wrap_obj(TimeSpanObj { ticks })
            }
            _ => Value::Null,
        }
    }

    fn invoke(&mut self, method: &str, args: &[Value]) -> Result<InvokeResult, DotNetError> {
        let f_arg = || args.first().and_then(|v| v.to_f64()).unwrap_or(0.0);
        let i_arg = || args.first().and_then(|v| v.to_i64()).unwrap_or(0);
        match method.to_ascii_lowercase().as_str() {
            "tostring" => {
                let s = match args.first() {
                    Some(v) if !v.is_null() => self.format_str(&v.to_ps_string()),
                    _ => self.to_ps_string(),
                };
                Ok(InvokeResult::Value(Value::String(s)))
            }
            "toshortdatestring" => Ok(InvokeResult::Value(Value::String(self.format_str("d")))),
            "tolongdatestring" => Ok(InvokeResult::Value(Value::String(self.format_str("D")))),
            "toshorttimestring" => Ok(InvokeResult::Value(Value::String(self.format_str("t")))),
            "tolongtimestring" => Ok(InvokeResult::Value(Value::String(self.format_str("T")))),
            "touniversaltime" => {
                let u = self.dt.with_time_zone(TimeZone::UTC);
                Ok(InvokeResult::Value(wrap_obj(DateTimeObj::from_zdt(
                    u, true,
                ))))
            }
            "tolocaltime" => {
                let l = self.dt.with_time_zone(TimeZone::system());
                Ok(InvokeResult::Value(wrap_obj(DateTimeObj::from_zdt(
                    l, false,
                ))))
            }
            "adddays" => add_duration_ms(&self.dt, self.is_utc, f_arg() * 86_400_000.0),
            "addhours" => add_duration_ms(&self.dt, self.is_utc, f_arg() * 3_600_000.0),
            "addminutes" => add_duration_ms(&self.dt, self.is_utc, f_arg() * 60_000.0),
            "addseconds" => add_duration_ms(&self.dt, self.is_utc, f_arg() * 1_000.0),
            "addmilliseconds" => add_duration_ms(&self.dt, self.is_utc, f_arg()),
            "addticks" => {
                let ms = (i_arg() as f64) / (TICKS_PER_MS as f64);
                add_duration_ms(&self.dt, self.is_utc, ms)
            }
            "addmonths" => {
                let next = self
                    .dt
                    .checked_add(Span::new().months(i_arg()))
                    .map_err(|e| {
                        DotNetError::runtime("System.ArgumentOutOfRangeException", e.to_string())
                    })?;
                Ok(InvokeResult::Value(wrap_obj(DateTimeObj::from_zdt(
                    next,
                    self.is_utc,
                ))))
            }
            "addyears" => {
                let next = self
                    .dt
                    .checked_add(Span::new().years(i_arg()))
                    .map_err(|e| {
                        DotNetError::runtime("System.ArgumentOutOfRangeException", e.to_string())
                    })?;
                Ok(InvokeResult::Value(wrap_obj(DateTimeObj::from_zdt(
                    next,
                    self.is_utc,
                ))))
            }
            _ => Err(DotNetError::UnknownMember {
                type_name: self.type_name().into(),
                member: format!("{}()", method),
            }),
        }
    }

    fn ps_equals(&self, other: &Value, _case_sensitive: bool) -> bool {
        if let Value::DotNetObj(o) = other {
            if let Ok(guard) = o.try_lock() {
                if guard.type_name() == "System.DateTime" {
                    return guard.get_prop("Ticks").to_i64() == Some(self.ticks());
                }
            }
        }
        false
    }

    fn ps_compare(&self, other: &Value) -> Option<std::cmp::Ordering> {
        if let Value::DotNetObj(o) = other {
            if let Ok(guard) = o.try_lock() {
                if guard.type_name() == "System.DateTime" {
                    return guard
                        .get_prop("Ticks")
                        .to_i64()
                        .map(|t| self.ticks().cmp(&t));
                }
            }
        }
        None
    }
}

fn add_duration_ms(dt: &ZonedDateTime, is_utc: bool, ms: f64) -> Result<InvokeResult, DotNetError> {
    let whole_ms = ms.round() as i64;
    let next = dt
        .checked_add(Span::new().milliseconds(whole_ms))
        .map_err(|e| DotNetError::runtime("System.ArgumentOutOfRangeException", e.to_string()))?;
    Ok(InvokeResult::Value(wrap_obj(DateTimeObj::from_zdt(
        next, is_utc,
    ))))
}

struct DateTimeType;

impl DotNetType for DateTimeType {
    fn full_name(&self) -> &'static str {
        "System.DateTime"
    }

    fn aliases(&self) -> &'static [&'static str] {
        &["datetime"]
    }

    fn get_static_prop(&self, prop: &str, _ctx: &DotNetCtx<'_>) -> Result<Value, DotNetError> {
        match prop.to_ascii_lowercase().as_str() {
            "now" => Ok(wrap_obj(DateTimeObj::from_zdt(ZonedDateTime::now(), false))),
            "utcnow" => Ok(wrap_obj(DateTimeObj::from_zdt(
                ZonedDateTime::new(Timestamp::now(), TimeZone::UTC),
                true,
            ))),
            "today" => {
                let now = ZonedDateTime::now();
                let today = now
                    .date()
                    .at(0, 0, 0, 0)
                    .to_zoned_datetime(now.time_zone().clone())
                    .unwrap_or(now);
                Ok(wrap_obj(DateTimeObj::from_zdt(today, false)))
            }
            "minvalue" => {
                let d = jiff::civil::date(1, 1, 1)
                    .at(0, 0, 0, 0)
                    .to_zoned_datetime(TimeZone::UTC)
                    .map_err(|e| DotNetError::runtime("System.Exception", e.to_string()))?;
                Ok(wrap_obj(DateTimeObj::from_zdt(d, true)))
            }
            "maxvalue" => {
                let d = jiff::civil::date(9999, 12, 31)
                    .at(23, 59, 59, 999_999_900)
                    .to_zoned_datetime(TimeZone::UTC)
                    .map_err(|e| DotNetError::runtime("System.Exception", e.to_string()))?;
                Ok(wrap_obj(DateTimeObj::from_zdt(d, true)))
            }
            _ => Err(DotNetError::UnknownMember {
                type_name: self.full_name().into(),
                member: prop.into(),
            }),
        }
    }

    fn invoke_static(
        &self,
        method: &str,
        args: &[Value],
        ctx: &DotNetCtx<'_>,
    ) -> Result<Value, DotNetError> {
        match method.to_ascii_lowercase().as_str() {
            "new" => self.construct(args, ctx),
            "parse" => {
                let raw = args.first().map(|v| v.to_ps_string()).unwrap_or_default();
                let (dt, is_utc) = parse_zdt(&raw)?;
                Ok(wrap_obj(DateTimeObj::from_zdt(dt, is_utc)))
            }
            "isleapyear" => {
                let y = args.first().and_then(|v| v.to_i64()).unwrap_or(0);
                let leap = (y % 4 == 0 && y % 100 != 0) || (y % 400 == 0);
                Ok(Value::Bool(leap))
            }
            "daysinmonth" => {
                let y = args.first().and_then(|v| v.to_i64()).unwrap_or(1) as i16;
                let m = args.get(1).and_then(|v| v.to_i64()).unwrap_or(1) as i8;
                let d = jiff::civil::date(y, m, 1);
                Ok(Value::Int(d.days_in_month() as i64))
            }
            _ => Err(DotNetError::UnknownMember {
                type_name: self.full_name().into(),
                member: format!("{}()", method),
            }),
        }
    }

    fn construct(&self, args: &[Value], _ctx: &DotNetCtx<'_>) -> Result<Value, DotNetError> {
        if args.len() >= 3 {
            let y = args[0].to_i64().unwrap_or(1) as i16;
            let m = args[1].to_i64().unwrap_or(1) as i8;
            let d = args[2].to_i64().unwrap_or(1) as i8;
            let h = args.get(3).and_then(|v| v.to_i64()).unwrap_or(0) as i8;
            let min = args.get(4).and_then(|v| v.to_i64()).unwrap_or(0) as i8;
            let sec = args.get(5).and_then(|v| v.to_i64()).unwrap_or(0) as i8;
            let ms = args.get(6).and_then(|v| v.to_i64()).unwrap_or(0) as i32;
            let zdt = jiff::civil::date(y, m, d)
                .at(h, min, sec, ms * 1_000_000)
                .to_zoned_datetime(TimeZone::system())
                .map_err(|e| {
                    DotNetError::runtime("System.ArgumentOutOfRangeException", e.to_string())
                })?;
            return Ok(wrap_obj(DateTimeObj::from_zdt(zdt, false)));
        }
        Err(DotNetError::arg(
            "DateTime::new expects (year, month, day[, hour, min, sec, ms])",
        ))
    }
}

// --- [datetimeoffset] / [System.DateTimeOffset] ---

#[derive(Debug, Clone)]
struct DateTimeOffsetObj {
    dt: ZonedDateTime,
}

impl DotNetObject for DateTimeOffsetObj {
    fn type_name(&self) -> &'static str {
        "System.DateTimeOffset"
    }

    fn to_ps_string(&self) -> String {
        self.dt.timestamp().to_string()
    }

    fn get_prop(&self, prop: &str) -> Value {
        match prop.to_ascii_lowercase().as_str() {
            "year" => Value::Int(self.dt.year() as i64),
            "month" => Value::Int(self.dt.month() as i64),
            "day" => Value::Int(self.dt.day() as i64),
            "hour" => Value::Int(self.dt.hour() as i64),
            "minute" => Value::Int(self.dt.minute() as i64),
            "second" => Value::Int(self.dt.second() as i64),
            "millisecond" => Value::Int((self.dt.subsec_nanosecond() / 1_000_000) as i64),
            "utcdatetime" => wrap_obj(DateTimeObj::from_zdt(
                self.dt.with_time_zone(TimeZone::UTC),
                true,
            )),
            "localdatetime" => wrap_obj(DateTimeObj::from_zdt(
                self.dt.with_time_zone(TimeZone::system()),
                false,
            )),
            "offset" => wrap_obj(TimeSpanObj {
                ticks: (self.dt.offset().seconds() as i64) * TICKS_PER_SEC,
            }),
            _ => Value::Null,
        }
    }

    fn invoke(&mut self, method: &str, args: &[Value]) -> Result<InvokeResult, DotNetError> {
        match method.to_ascii_lowercase().as_str() {
            "tounixtimeseconds" => Ok(InvokeResult::Value(Value::Int(
                self.dt.timestamp().as_second(),
            ))),
            "tounixtimemilliseconds" => Ok(InvokeResult::Value(Value::Int(
                self.dt.timestamp().as_millisecond(),
            ))),
            "touniversaltime" => Ok(InvokeResult::Value(wrap_obj(DateTimeOffsetObj {
                dt: self.dt.with_time_zone(TimeZone::UTC),
            }))),
            "tolocaltime" => Ok(InvokeResult::Value(wrap_obj(DateTimeOffsetObj {
                dt: self.dt.with_time_zone(TimeZone::system()),
            }))),
            "tostring" => {
                let s = match args.first() {
                    Some(v) if !v.is_null() => format_dotnet_pattern(&self.dt, &v.to_ps_string()),
                    _ => self.to_ps_string(),
                };
                Ok(InvokeResult::Value(Value::String(s)))
            }
            _ => Err(DotNetError::UnknownMember {
                type_name: self.type_name().into(),
                member: format!("{}()", method),
            }),
        }
    }
}

struct DateTimeOffsetType;

impl DotNetType for DateTimeOffsetType {
    fn full_name(&self) -> &'static str {
        "System.DateTimeOffset"
    }

    fn aliases(&self) -> &'static [&'static str] {
        &["datetimeoffset"]
    }

    fn get_static_prop(&self, prop: &str, _ctx: &DotNetCtx<'_>) -> Result<Value, DotNetError> {
        match prop.to_ascii_lowercase().as_str() {
            "now" => Ok(wrap_obj(DateTimeOffsetObj {
                dt: ZonedDateTime::now(),
            })),
            "utcnow" => Ok(wrap_obj(DateTimeOffsetObj {
                dt: ZonedDateTime::new(Timestamp::now(), TimeZone::UTC),
            })),
            _ => Err(DotNetError::UnknownMember {
                type_name: self.full_name().into(),
                member: prop.into(),
            }),
        }
    }

    fn invoke_static(
        &self,
        method: &str,
        args: &[Value],
        _ctx: &DotNetCtx<'_>,
    ) -> Result<Value, DotNetError> {
        match method.to_ascii_lowercase().as_str() {
            "fromunixtimeseconds" => {
                let secs = args
                    .first()
                    .and_then(|v| v.to_i64())
                    .ok_or_else(|| DotNetError::arg("Expected Unix seconds"))?;
                let ts = Timestamp::from_second(secs).map_err(|e| {
                    DotNetError::runtime("System.ArgumentOutOfRangeException", e.to_string())
                })?;
                Ok(wrap_obj(DateTimeOffsetObj {
                    dt: ZonedDateTime::new(ts, TimeZone::UTC),
                }))
            }
            "fromunixtimemilliseconds" => {
                let ms = args
                    .first()
                    .and_then(|v| v.to_i64())
                    .ok_or_else(|| DotNetError::arg("Expected Unix milliseconds"))?;
                let ts = Timestamp::from_millisecond(ms).map_err(|e| {
                    DotNetError::runtime("System.ArgumentOutOfRangeException", e.to_string())
                })?;
                Ok(wrap_obj(DateTimeOffsetObj {
                    dt: ZonedDateTime::new(ts, TimeZone::UTC),
                }))
            }
            "parse" => {
                let raw = args.first().map(|v| v.to_ps_string()).unwrap_or_default();
                let (dt, _) = parse_zdt(&raw)?;
                Ok(wrap_obj(DateTimeOffsetObj { dt }))
            }
            _ => Err(DotNetError::UnknownMember {
                type_name: self.full_name().into(),
                member: format!("{}()", method),
            }),
        }
    }
}

// --- [timespan] / [System.TimeSpan] ---

#[derive(Debug, Clone, Copy)]
struct TimeSpanObj {
    ticks: i64,
}

impl DotNetObject for TimeSpanObj {
    fn type_name(&self) -> &'static str {
        "System.TimeSpan"
    }

    fn to_ps_string(&self) -> String {
        let neg = self.ticks < 0;
        let abs = self.ticks.unsigned_abs();
        let days = abs / (TICKS_PER_DAY as u64);
        let rem = abs % (TICKS_PER_DAY as u64);
        let hours = rem / (TICKS_PER_HOUR as u64);
        let rem = rem % (TICKS_PER_HOUR as u64);
        let mins = rem / (TICKS_PER_MIN as u64);
        let rem = rem % (TICKS_PER_MIN as u64);
        let secs = rem / (TICKS_PER_SEC as u64);
        let frac = rem % (TICKS_PER_SEC as u64);

        let sign = if neg { "-" } else { "" };
        let day_prefix = if days > 0 {
            format!("{}.", days)
        } else {
            String::new()
        };
        if frac > 0 {
            format!(
                "{}{}{:02}:{:02}:{:02}.{:07}",
                sign, day_prefix, hours, mins, secs, frac
            )
        } else {
            format!("{}{}{:02}:{:02}:{:02}", sign, day_prefix, hours, mins, secs)
        }
    }

    fn get_prop(&self, prop: &str) -> Value {
        let days = self.ticks / TICKS_PER_DAY;
        let rem = self.ticks % TICKS_PER_DAY;
        let hours = rem / TICKS_PER_HOUR;
        let rem = rem % TICKS_PER_HOUR;
        let mins = rem / TICKS_PER_MIN;
        let rem = rem % TICKS_PER_MIN;
        let secs = rem / TICKS_PER_SEC;
        let ms = (rem % TICKS_PER_SEC) / TICKS_PER_MS;

        match prop.to_ascii_lowercase().as_str() {
            "days" => Value::Int(days),
            "hours" => Value::Int(hours),
            "minutes" => Value::Int(mins),
            "seconds" => Value::Int(secs),
            "milliseconds" => Value::Int(ms),
            "ticks" => Value::Int(self.ticks),
            "totaldays" => Value::Float(self.ticks as f64 / TICKS_PER_DAY as f64),
            "totalhours" => Value::Float(self.ticks as f64 / TICKS_PER_HOUR as f64),
            "totalminutes" => Value::Float(self.ticks as f64 / TICKS_PER_MIN as f64),
            "totalseconds" => Value::Float(self.ticks as f64 / TICKS_PER_SEC as f64),
            "totalmilliseconds" => Value::Float(self.ticks as f64 / TICKS_PER_MS as f64),
            _ => Value::Null,
        }
    }

    fn invoke(&mut self, method: &str, args: &[Value]) -> Result<InvokeResult, DotNetError> {
        match method.to_ascii_lowercase().as_str() {
            "negate" => Ok(InvokeResult::Value(wrap_obj(TimeSpanObj {
                ticks: -self.ticks,
            }))),
            "duration" => Ok(InvokeResult::Value(wrap_obj(TimeSpanObj {
                ticks: self.ticks.abs(),
            }))),
            "add" => {
                let other_ticks = args
                    .first()
                    .map(|v| v.get_property("Ticks"))
                    .and_then(|v| v.to_i64())
                    .ok_or_else(|| DotNetError::arg("TimeSpan.Add expects a TimeSpan"))?;
                Ok(InvokeResult::Value(wrap_obj(TimeSpanObj {
                    ticks: self.ticks.saturating_add(other_ticks),
                })))
            }
            "subtract" => {
                let other_ticks = args
                    .first()
                    .map(|v| v.get_property("Ticks"))
                    .and_then(|v| v.to_i64())
                    .ok_or_else(|| DotNetError::arg("TimeSpan.Subtract expects a TimeSpan"))?;
                Ok(InvokeResult::Value(wrap_obj(TimeSpanObj {
                    ticks: self.ticks.saturating_sub(other_ticks),
                })))
            }
            "tostring" => Ok(InvokeResult::Value(Value::String(self.to_ps_string()))),
            _ => Err(DotNetError::UnknownMember {
                type_name: self.type_name().into(),
                member: format!("{}()", method),
            }),
        }
    }

    fn ps_equals(&self, other: &Value, _case_sensitive: bool) -> bool {
        if let Value::DotNetObj(o) = other {
            if let Ok(guard) = o.try_lock() {
                if guard.type_name() == "System.TimeSpan" {
                    return guard.get_prop("Ticks").to_i64() == Some(self.ticks);
                }
            }
        }
        false
    }
}

struct TimeSpanType;

impl DotNetType for TimeSpanType {
    fn full_name(&self) -> &'static str {
        "System.TimeSpan"
    }

    fn aliases(&self) -> &'static [&'static str] {
        &["timespan"]
    }

    fn get_static_prop(&self, prop: &str, _ctx: &DotNetCtx<'_>) -> Result<Value, DotNetError> {
        match prop.to_ascii_lowercase().as_str() {
            "zero" => Ok(wrap_obj(TimeSpanObj { ticks: 0 })),
            "minvalue" => Ok(wrap_obj(TimeSpanObj { ticks: i64::MIN })),
            "maxvalue" => Ok(wrap_obj(TimeSpanObj { ticks: i64::MAX })),
            "tickspermillisecond" => Ok(Value::Int(TICKS_PER_MS)),
            "tickspersecond" => Ok(Value::Int(TICKS_PER_SEC)),
            "ticksperminute" => Ok(Value::Int(TICKS_PER_MIN)),
            "ticksperhour" => Ok(Value::Int(TICKS_PER_HOUR)),
            "ticksperday" => Ok(Value::Int(TICKS_PER_DAY)),
            _ => Err(DotNetError::UnknownMember {
                type_name: self.full_name().into(),
                member: prop.into(),
            }),
        }
    }

    fn invoke_static(
        &self,
        method: &str,
        args: &[Value],
        ctx: &DotNetCtx<'_>,
    ) -> Result<Value, DotNetError> {
        let f_arg = || args.first().and_then(|v| v.to_f64()).unwrap_or(0.0);
        match method.to_ascii_lowercase().as_str() {
            "new" => self.construct(args, ctx),
            "fromdays" => Ok(wrap_obj(TimeSpanObj {
                ticks: (f_arg() * TICKS_PER_DAY as f64).round() as i64,
            })),
            "fromhours" => Ok(wrap_obj(TimeSpanObj {
                ticks: (f_arg() * TICKS_PER_HOUR as f64).round() as i64,
            })),
            "fromminutes" => Ok(wrap_obj(TimeSpanObj {
                ticks: (f_arg() * TICKS_PER_MIN as f64).round() as i64,
            })),
            "fromseconds" => Ok(wrap_obj(TimeSpanObj {
                ticks: (f_arg() * TICKS_PER_SEC as f64).round() as i64,
            })),
            "frommilliseconds" => Ok(wrap_obj(TimeSpanObj {
                ticks: (f_arg() * TICKS_PER_MS as f64).round() as i64,
            })),
            "fromticks" => Ok(wrap_obj(TimeSpanObj {
                ticks: args.first().and_then(|v| v.to_i64()).unwrap_or(0),
            })),
            "parse" => {
                let s = args.first().map(|v| v.to_ps_string()).unwrap_or_default();
                let ticks = parse_timespan_str(&s)?;
                Ok(wrap_obj(TimeSpanObj { ticks }))
            }
            _ => Err(DotNetError::UnknownMember {
                type_name: self.full_name().into(),
                member: format!("{}()", method),
            }),
        }
    }

    fn construct(&self, args: &[Value], _ctx: &DotNetCtx<'_>) -> Result<Value, DotNetError> {
        let g = |i: usize| args.get(i).and_then(|v| v.to_i64()).unwrap_or(0);
        let ticks = match args.len() {
            0 => 0,
            1 => g(0),
            3 => g(0) * TICKS_PER_HOUR + g(1) * TICKS_PER_MIN + g(2) * TICKS_PER_SEC,
            4 => {
                g(0) * TICKS_PER_DAY
                    + g(1) * TICKS_PER_HOUR
                    + g(2) * TICKS_PER_MIN
                    + g(3) * TICKS_PER_SEC
            }
            5 => {
                g(0) * TICKS_PER_DAY
                    + g(1) * TICKS_PER_HOUR
                    + g(2) * TICKS_PER_MIN
                    + g(3) * TICKS_PER_SEC
                    + g(4) * TICKS_PER_MS
            }
            _ => return Err(DotNetError::arg("Invalid TimeSpan::new overload")),
        };
        Ok(wrap_obj(TimeSpanObj { ticks }))
    }
}

fn parse_timespan_str(raw: &str) -> Result<i64, DotNetError> {
    let t = raw.trim();
    let (neg, body) = match t.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, t),
    };
    let parts: Vec<&str> = body.split(':').collect();
    if parts.len() < 2 || parts.len() > 3 {
        return Err(DotNetError::format(format!("Invalid TimeSpan '{}'", raw)));
    }
    let (days, hours) = if let Some((d_s, h_s)) = parts[0].split_once('.') {
        (
            d_s.parse::<i64>()
                .map_err(|_| DotNetError::format("Invalid TimeSpan days"))?,
            h_s.parse::<i64>()
                .map_err(|_| DotNetError::format("Invalid TimeSpan hours"))?,
        )
    } else {
        (
            0,
            parts[0]
                .parse::<i64>()
                .map_err(|_| DotNetError::format("Invalid TimeSpan hours"))?,
        )
    };
    let mins = parts[1]
        .parse::<i64>()
        .map_err(|_| DotNetError::format("Invalid TimeSpan minutes"))?;
    let (secs, frac_ticks) = if let Some(sec_part) = parts.get(2) {
        if let Some((s_s, f_s)) = sec_part.split_once('.') {
            let s = s_s
                .parse::<i64>()
                .map_err(|_| DotNetError::format("Invalid TimeSpan seconds"))?;
            if !f_s.bytes().all(|b| b.is_ascii_digit()) {
                return Err(DotNetError::format("Invalid TimeSpan fractional seconds"));
            }
            let padded = format!("{:0<7}", f_s.get(..f_s.len().min(7)).unwrap_or(f_s));
            let f = padded.parse::<i64>().unwrap_or(0);
            (s, f)
        } else {
            (
                sec_part
                    .parse::<i64>()
                    .map_err(|_| DotNetError::format("Invalid TimeSpan seconds"))?,
                0,
            )
        }
    } else {
        (0, 0)
    };
    let total = days * TICKS_PER_DAY
        + hours * TICKS_PER_HOUR
        + mins * TICKS_PER_MIN
        + secs * TICKS_PER_SEC
        + frac_ticks;
    Ok(if neg { -total } else { total })
}

// --- [guid] / [System.Guid] ---

#[derive(Debug, Clone)]
struct GuidObj {
    canonical: String,
}

impl GuidObj {
    fn parse(raw: &str) -> Result<Self, DotNetError> {
        let stripped = raw
            .trim()
            .trim_start_matches(['{', '('])
            .trim_end_matches(['}', ')'])
            .replace('-', "");
        if stripped.len() != 32 || !stripped.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(DotNetError::format(format!(
                "Unrecognized Guid format: '{}'",
                raw
            )));
        }
        let lower = stripped.to_ascii_lowercase();
        let canonical = match (
            lower.get(0..8),
            lower.get(8..12),
            lower.get(12..16),
            lower.get(16..20),
            lower.get(20..32),
        ) {
            (Some(a), Some(b), Some(c), Some(d), Some(e)) => {
                format!("{a}-{b}-{c}-{d}-{e}")
            }
            _ => {
                return Err(DotNetError::format(format!(
                    "Unrecognized Guid format: '{}'",
                    raw
                )));
            }
        };
        Ok(Self { canonical })
    }
}

impl DotNetObject for GuidObj {
    fn type_name(&self) -> &'static str {
        "System.Guid"
    }

    fn to_ps_string(&self) -> String {
        self.canonical.clone()
    }

    fn get_prop(&self, prop: &str) -> Value {
        if prop.eq_ignore_ascii_case("guid") {
            Value::String(self.canonical.clone())
        } else {
            Value::Null
        }
    }

    fn invoke(&mut self, method: &str, args: &[Value]) -> Result<InvokeResult, DotNetError> {
        if method.eq_ignore_ascii_case("tostring") {
            let fmt = args
                .first()
                .map(|v| v.to_ps_string())
                .unwrap_or_else(|| "D".into());
            let s = match fmt.to_ascii_uppercase().as_str() {
                "N" => self.canonical.replace('-', ""),
                "B" => format!("{{{}}}", self.canonical),
                "P" => format!("({})", self.canonical),
                _ => self.canonical.clone(),
            };
            return Ok(InvokeResult::Value(Value::String(s)));
        }
        Err(DotNetError::UnknownMember {
            type_name: self.type_name().into(),
            member: format!("{}()", method),
        })
    }
}

struct GuidType;

impl DotNetType for GuidType {
    fn full_name(&self) -> &'static str {
        "System.Guid"
    }

    fn aliases(&self) -> &'static [&'static str] {
        &["guid"]
    }

    fn get_static_prop(&self, prop: &str, _ctx: &DotNetCtx<'_>) -> Result<Value, DotNetError> {
        if prop.eq_ignore_ascii_case("empty") {
            Ok(wrap_obj(GuidObj {
                canonical: "00000000-0000-0000-0000-000000000000".into(),
            }))
        } else {
            Err(DotNetError::UnknownMember {
                type_name: self.full_name().into(),
                member: prop.into(),
            })
        }
    }

    fn invoke_static(
        &self,
        method: &str,
        args: &[Value],
        ctx: &DotNetCtx<'_>,
    ) -> Result<Value, DotNetError> {
        match method.to_ascii_lowercase().as_str() {
            "newguid" => {
                let s = generate_uuid_v4();
                Ok(wrap_obj(GuidObj { canonical: s }))
            }
            "parse" | "new" => self.construct(args, ctx),
            _ => Err(DotNetError::UnknownMember {
                type_name: self.full_name().into(),
                member: format!("{}()", method),
            }),
        }
    }

    fn construct(&self, args: &[Value], _ctx: &DotNetCtx<'_>) -> Result<Value, DotNetError> {
        match args.first() {
            None => Ok(wrap_obj(GuidObj {
                canonical: "00000000-0000-0000-0000-000000000000".into(),
            })),
            Some(v) => Ok(wrap_obj(GuidObj::parse(&v.to_ps_string())?)),
        }
    }
}

fn generate_uuid_v4() -> String {
    use std::collections::hash_map::RandomState;
    use std::hash::{BuildHasher, Hasher};
    use std::time::{SystemTime, UNIX_EPOCH};

    let mut bytes = [0u8; 16];
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    for (chunk_idx, chunk) in bytes.chunks_exact_mut(8).enumerate() {
        let mut h = RandomState::new().build_hasher();
        h.write_u128(now);
        h.write_usize(chunk_idx);
        h.write_u32(std::process::id());
        chunk.copy_from_slice(&h.finish().to_le_bytes());
    }
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        bytes[0],
        bytes[1],
        bytes[2],
        bytes[3],
        bytes[4],
        bytes[5],
        bytes[6],
        bytes[7],
        bytes[8],
        bytes[9],
        bytes[10],
        bytes[11],
        bytes[12],
        bytes[13],
        bytes[14],
        bytes[15]
    )
}

fn parse_zdt(raw: &str) -> Result<(ZonedDateTime, bool), DotNetError> {
    let trimmed = raw.trim();
    if let Ok(z) = trimmed.parse::<ZonedDateTime>() {
        return Ok((z, false));
    }
    if let Ok(ts) = trimmed.parse::<Timestamp>() {
        return Ok((ZonedDateTime::new(ts, TimeZone::UTC), true));
    }
    if let Ok(cdt) = trimmed.parse::<jiff::civil::DateTime>() {
        let z = cdt
            .to_zoned_datetime(TimeZone::system())
            .map_err(|e| DotNetError::format(e.to_string()))?;
        return Ok((z, false));
    }
    if let Ok(cd) = trimmed.parse::<jiff::civil::Date>() {
        let z = cd
            .at(0, 0, 0, 0)
            .to_zoned_datetime(TimeZone::system())
            .map_err(|e| DotNetError::format(e.to_string()))?;
        return Ok((z, false));
    }
    // Support US slash dates like `11/1/2019` or `2019/11/1`
    let date_part = trimmed.split_whitespace().next().unwrap_or("");
    let slash_parts: Vec<&str> = date_part.split('/').collect();
    if slash_parts.len() == 3 {
        if let (Ok(a), Ok(b), Ok(c)) = (
            slash_parts[0].parse::<i32>(),
            slash_parts[1].parse::<i32>(),
            slash_parts[2].parse::<i32>(),
        ) {
            let ymd = if a >= 1000 {
                Some((a, b, c))
            } else if c >= 1000 {
                Some((c, a, b))
            } else {
                None
            };
            if let Some((y, m, d)) = ymd {
                if let Ok(cd) = jiff::civil::Date::new(y as i16, m as i8, d as i8) {
                    let z = cd
                        .at(0, 0, 0, 0)
                        .to_zoned_datetime(TimeZone::system())
                        .map_err(|e| DotNetError::format(e.to_string()))?;
                    return Ok((z, false));
                }
            }
        }
    }
    Err(DotNetError::format(format!(
        "String '{}' was not recognized as a valid DateTime.",
        raw
    )))
}

fn month_name(m: i8) -> &'static str {
    match m {
        1 => "January",
        2 => "February",
        3 => "March",
        4 => "April",
        5 => "May",
        6 => "June",
        7 => "July",
        8 => "August",
        9 => "September",
        10 => "October",
        11 => "November",
        12 => "December",
        _ => "",
    }
}

fn weekday_name(w: jiff::civil::Weekday) -> &'static str {
    match w {
        jiff::civil::Weekday::Sunday => "Sunday",
        jiff::civil::Weekday::Monday => "Monday",
        jiff::civil::Weekday::Tuesday => "Tuesday",
        jiff::civil::Weekday::Wednesday => "Wednesday",
        jiff::civil::Weekday::Thursday => "Thursday",
        jiff::civil::Weekday::Friday => "Friday",
        jiff::civil::Weekday::Saturday => "Saturday",
    }
}

fn format_dotnet_pattern(dt: &ZonedDateTime, fmt: &str) -> String {
    let chars: Vec<char> = fmt.chars().collect();
    let mut out = String::with_capacity(fmt.len() + 16);
    let mut i = 0;
    let ms = dt.subsec_nanosecond() / 1_000_000;
    while i < chars.len() {
        let ch = chars[i];
        let mut count = 1;
        while i + count < chars.len() && chars[i + count] == ch {
            count += 1;
        }
        match ch {
            'y' => match count {
                4.. => out.push_str(&format!("{:04}", dt.year())),
                2 => out.push_str(&format!("{:02}", dt.year() % 100)),
                _ => out.push_str(&format!("{}", dt.year())),
            },
            'M' => match count {
                4.. => out.push_str(month_name(dt.month())),
                3 => {
                    let mn = month_name(dt.month());
                    out.push_str(mn.get(..3).unwrap_or(mn));
                }
                2 => out.push_str(&format!("{:02}", dt.month())),
                _ => out.push_str(&format!("{}", dt.month())),
            },
            'd' => match count {
                2 => out.push_str(&format!("{:02}", dt.day())),
                1 => out.push_str(&format!("{}", dt.day())),
                _ => out.push_str(weekday_name(dt.weekday())),
            },
            'H' => {
                if count >= 2 {
                    out.push_str(&format!("{:02}", dt.hour()));
                } else {
                    out.push_str(&format!("{}", dt.hour()));
                }
            }
            'm' => {
                if count >= 2 {
                    out.push_str(&format!("{:02}", dt.minute()));
                } else {
                    out.push_str(&format!("{}", dt.minute()));
                }
            }
            's' => {
                if count >= 2 {
                    out.push_str(&format!("{:02}", dt.second()));
                } else {
                    out.push_str(&format!("{}", dt.second()));
                }
            }
            'f' => {
                let s = format!("{:03}", ms);
                out.push_str(s.get(..count.min(3)).unwrap_or(&s));
            }
            _ => {
                for _ in 0..count {
                    out.push(ch);
                }
            }
        }
        i += count;
    }
    out
}
