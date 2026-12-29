use crate::value::Value;

use super::{DotNetCtx, DotNetError, DotNetRegistry, DotNetType};

pub fn register(reg: &mut DotNetRegistry) {
    reg.register(MathType);
}

struct MathType;

impl DotNetType for MathType {
    fn full_name(&self) -> &'static str {
        "System.Math"
    }

    fn aliases(&self) -> &'static [&'static str] {
        &["math"]
    }

    fn get_static_prop(&self, prop: &str, _ctx: &DotNetCtx<'_>) -> Result<Value, DotNetError> {
        match prop.to_ascii_lowercase().as_str() {
            "pi" => Ok(Value::Float(std::f64::consts::PI)),
            "e" => Ok(Value::Float(std::f64::consts::E)),
            "tau" => Ok(Value::Float(std::f64::consts::TAU)),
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
        let f1 = |name: &str| -> Result<f64, DotNetError> {
            args.first().and_then(|v| v.to_f64()).ok_or_else(|| {
                DotNetError::arg(format!("Math.{} expects a numeric argument", name))
            })
        };
        let f2 = |name: &str| -> Result<(f64, f64), DotNetError> {
            let a = args.first().and_then(|v| v.to_f64()).ok_or_else(|| {
                DotNetError::arg(format!("Math.{} expects 2 numeric arguments", name))
            })?;
            let b = args.get(1).and_then(|v| v.to_f64()).ok_or_else(|| {
                DotNetError::arg(format!("Math.{} expects 2 numeric arguments", name))
            })?;
            Ok((a, b))
        };

        match method.to_ascii_lowercase().as_str() {
            "abs" => match args.first() {
                Some(Value::Int(n)) => Ok(Value::Int(n.abs())),
                _ => Ok(Value::Float(f1("Abs")?.abs())),
            },
            "sqrt" => Ok(Value::Float(f1("Sqrt")?.sqrt())),
            "cbrt" => Ok(Value::Float(f1("Cbrt")?.cbrt())),
            "pow" => {
                let (a, b) = f2("Pow")?;
                Ok(Value::Float(a.powf(b)))
            }
            "floor" => Ok(Value::Float(f1("Floor")?.floor())),
            "ceiling" => Ok(Value::Float(f1("Ceiling")?.ceil())),
            "truncate" => Ok(Value::Float(f1("Truncate")?.trunc())),
            "round" => {
                let x = f1("Round")?;
                let digits = args
                    .get(1)
                    .and_then(|v| v.to_i64())
                    .unwrap_or(0)
                    .clamp(0, 15) as i32;
                let factor = 10_f64.powi(digits);
                Ok(Value::Float((x * factor).round_ties_even() / factor))
            }
            "sign" => {
                let x = f1("Sign")?;
                Ok(Value::Int(if x > 0.0 {
                    1
                } else if x < 0.0 {
                    -1
                } else {
                    0
                }))
            }
            "min" => {
                if let (Some(Value::Int(a)), Some(Value::Int(b))) = (args.first(), args.get(1)) {
                    return Ok(Value::Int((*a).min(*b)));
                }
                let (a, b) = f2("Min")?;
                Ok(Value::Float(a.min(b)))
            }
            "max" => {
                if let (Some(Value::Int(a)), Some(Value::Int(b))) = (args.first(), args.get(1)) {
                    return Ok(Value::Int((*a).max(*b)));
                }
                let (a, b) = f2("Max")?;
                Ok(Value::Float(a.max(b)))
            }
            "clamp" => {
                if let (Some(Value::Int(v)), Some(Value::Int(lo)), Some(Value::Int(hi))) =
                    (args.first(), args.get(1), args.get(2))
                {
                    if lo > hi {
                        return Err(DotNetError::arg("Math.Clamp: min cannot exceed max"));
                    }
                    return Ok(Value::Int((*v).clamp(*lo, *hi)));
                }
                let v = f1("Clamp")?;
                let lo = args
                    .get(1)
                    .and_then(|x| x.to_f64())
                    .ok_or_else(|| DotNetError::arg("Math.Clamp expects 3 arguments"))?;
                let hi = args
                    .get(2)
                    .and_then(|x| x.to_f64())
                    .ok_or_else(|| DotNetError::arg("Math.Clamp expects 3 arguments"))?;
                if lo > hi {
                    return Err(DotNetError::arg("Math.Clamp: min cannot exceed max"));
                }
                Ok(Value::Float(v.clamp(lo, hi)))
            }
            "log" => {
                let x = f1("Log")?;
                if let Some(base) = args.get(1).and_then(|v| v.to_f64()) {
                    Ok(Value::Float(x.log(base)))
                } else {
                    Ok(Value::Float(x.ln()))
                }
            }
            "log10" => Ok(Value::Float(f1("Log10")?.log10())),
            "log2" => Ok(Value::Float(f1("Log2")?.log2())),
            "exp" => Ok(Value::Float(f1("Exp")?.exp())),
            "sin" => Ok(Value::Float(f1("Sin")?.sin())),
            "cos" => Ok(Value::Float(f1("Cos")?.cos())),
            "tan" => Ok(Value::Float(f1("Tan")?.tan())),
            "asin" => Ok(Value::Float(f1("Asin")?.asin())),
            "acos" => Ok(Value::Float(f1("Acos")?.acos())),
            "atan" => Ok(Value::Float(f1("Atan")?.atan())),
            "atan2" => {
                let (y, x) = f2("Atan2")?;
                Ok(Value::Float(y.atan2(x)))
            }
            "sinh" => Ok(Value::Float(f1("Sinh")?.sinh())),
            "cosh" => Ok(Value::Float(f1("Cosh")?.cosh())),
            "tanh" => Ok(Value::Float(f1("Tanh")?.tanh())),
            _ => Err(DotNetError::UnknownMember {
                type_name: self.full_name().into(),
                member: format!("{}()", method),
            }),
        }
    }
}
