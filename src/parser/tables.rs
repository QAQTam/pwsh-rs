use crate::ast::{AssignOp, AssignTarget, BinaryOp, CastType, Expr, VarScope};
use crate::lexer::Token;

pub(super) fn parse_comparison_op(s: &str) -> Option<BinaryOp> {
    match s {
        "-eq" | "-ieq" => Some(BinaryOp::Eq(false)),
        "-ceq" => Some(BinaryOp::Eq(true)),
        "-ne" | "-ine" => Some(BinaryOp::Ne(false)),
        "-cne" => Some(BinaryOp::Ne(true)),
        "-gt" | "-igt" => Some(BinaryOp::Gt(false)),
        "-cgt" => Some(BinaryOp::Gt(true)),
        "-ge" | "-ige" => Some(BinaryOp::Ge(false)),
        "-cge" => Some(BinaryOp::Ge(true)),
        "-lt" | "-ilt" => Some(BinaryOp::Lt(false)),
        "-clt" => Some(BinaryOp::Lt(true)),
        "-le" | "-ile" => Some(BinaryOp::Le(false)),
        "-cle" => Some(BinaryOp::Le(true)),
        "-like" | "-ilike" => Some(BinaryOp::Like(false)),
        "-clike" => Some(BinaryOp::Like(true)),
        "-notlike" | "-inotlike" => Some(BinaryOp::NotLike(false)),
        "-cnotlike" => Some(BinaryOp::NotLike(true)),
        "-match" | "-imatch" => Some(BinaryOp::Match(false)),
        "-cmatch" => Some(BinaryOp::Match(true)),
        "-notmatch" | "-inotmatch" => Some(BinaryOp::NotMatch(false)),
        "-cnotmatch" => Some(BinaryOp::NotMatch(true)),
        "-contains" | "-icontains" => Some(BinaryOp::Contains(false)),
        "-ccontains" => Some(BinaryOp::Contains(true)),
        "-notcontains" | "-inotcontains" => Some(BinaryOp::NotContains(false)),
        "-cnotcontains" => Some(BinaryOp::NotContains(true)),
        "-in" | "-iin" => Some(BinaryOp::In(false)),
        "-cin" => Some(BinaryOp::In(true)),
        "-notin" | "-inotin" => Some(BinaryOp::NotIn(false)),
        "-cnotin" => Some(BinaryOp::NotIn(true)),
        "-replace" | "-ireplace" => Some(BinaryOp::Replace(false)),
        "-creplace" => Some(BinaryOp::Replace(true)),
        "-split" | "-isplit" => Some(BinaryOp::Split(false)),
        "-csplit" => Some(BinaryOp::Split(true)),
        "-join" => Some(BinaryOp::Join),
        "-shl" => Some(BinaryOp::Shl),
        "-shr" => Some(BinaryOp::Shr),
        "-is" => Some(BinaryOp::Is),
        "-isnot" => Some(BinaryOp::IsNot),
        "-as" => Some(BinaryOp::As),
        _ => None,
    }
}

pub(super) fn resolve_cast_type(name: &str) -> Option<CastType> {
    match name.to_ascii_lowercase().as_str() {
        "int" | "int32" | "int64" | "long" | "int16" | "short" | "uint16" | "uint32" | "uint64"
        | "sbyte" | "system.int32" | "system.int64" => Some(CastType::Int),
        "byte" | "system.byte" => Some(CastType::Byte),
        "double" | "float" | "single" | "decimal" | "system.double" => Some(CastType::Double),
        "string" | "system.string" => Some(CastType::String),
        "bool" | "boolean" | "system.boolean" => Some(CastType::Bool),
        "char" | "system.char" => Some(CastType::Char),
        "void" | "system.void" => Some(CastType::Void),
        "pscustomobject"
        | "psobject"
        | "system.management.automation.pscustomobject"
        | "system.management.automation.psobject" => Some(CastType::PSCustomObject),
        "ordered" => Some(CastType::Ordered),
        "hashtable" | "system.collections.hashtable" => Some(CastType::Hashtable),
        "array" | "system.array" => Some(CastType::Array),
        "object[]" | "system.object[]" => Some(CastType::ObjectArray),
        "int[]" | "int32[]" | "int64[]" | "system.int32[]" => Some(CastType::IntArray),
        "string[]" | "system.string[]" => Some(CastType::StringArray),
        "bool[]" | "boolean[]" | "system.boolean[]" => Some(CastType::BoolArray),
        "object" | "system.object" => Some(CastType::Object),
        "version"
        | "system.version"
        | "semver"
        | "system.management.automation.semanticversion" => Some(CastType::Version),
        "xml" | "system.xml.xmldocument" => Some(CastType::Xml),
        _ => None,
    }
}

pub(super) fn parse_ps_int(s: &str) -> Option<i64> {
    if let Ok(n) = s.parse::<i64>() {
        return Some(n);
    }
    let lower = s.to_ascii_lowercase();
    let (mult, base_str): (i64, &str) = if let Some(b) = lower.strip_suffix("kb") {
        (1024, b)
    } else if let Some(b) = lower.strip_suffix("mb") {
        (1024 * 1024, b)
    } else if let Some(b) = lower.strip_suffix("gb") {
        (1024 * 1024 * 1024, b)
    } else {
        (1, lower.as_str())
    };
    if mult != 1 {
        if let Ok(n) = base_str.parse::<i64>() {
            return n.checked_mul(mult);
        }
    }
    let (neg, body) = match s.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, s),
    };
    let unsigned = if let Some(hex) = body.strip_prefix("0x").or_else(|| body.strip_prefix("0X")) {
        u64::from_str_radix(&hex.replace('_', ""), 16).ok()?
    } else if let Some(bin) = body.strip_prefix("0b").or_else(|| body.strip_prefix("0B")) {
        u64::from_str_radix(&bin.replace('_', ""), 2).ok()?
    } else {
        return None;
    };
    let signed = unsigned as i64;
    Some(if neg { signed.wrapping_neg() } else { signed })
}

pub(super) fn parse_ps_decimal(s: &str) -> Option<f64> {
    let base = s.strip_suffix(['d', 'D'])?;
    if base.is_empty()
        || !base
            .bytes()
            .all(|b| b.is_ascii_digit() || b == b'.' || b == b'-')
    {
        return None;
    }
    base.parse::<f64>().ok().filter(|f| f.is_finite())
}

pub(super) fn token_to_assign_op(t: &Token) -> Option<AssignOp> {
    match t {
        Token::Assign => Some(AssignOp::Set),
        Token::AddAssign => Some(AssignOp::AddSet),
        Token::SubAssign => Some(AssignOp::SubSet),
        Token::QuestionQuestionAssign => Some(AssignOp::NullCoalesceSet),
        _ => None,
    }
}

pub(super) fn is_assignable_expr(expr: &Expr) -> bool {
    match expr {
        Expr::Var(_)
        | Expr::ScopedVar(_, _)
        | Expr::EnvVar(_)
        | Expr::StaticMember { .. }
        | Expr::Null => true,
        Expr::Cast { expr, .. } | Expr::DynamicCast { expr, .. } => {
            matches!(expr.as_ref(), Expr::Var(_) | Expr::ScopedVar(_, _))
        }
        Expr::Member { target, .. } | Expr::Index { target, .. } => {
            matches!(target.as_ref(), Expr::Var(_) | Expr::ScopedVar(_, _))
        }
        Expr::ArrayLiteral(items) => !items.is_empty() && items.iter().all(is_assignable_expr),
        _ => false,
    }
}

pub(super) fn expr_to_assign_target(expr: Expr) -> Option<AssignTarget> {
    match expr {
        Expr::Var(name) => Some(AssignTarget::Var(name)),
        Expr::ScopedVar(scope, name) => Some(AssignTarget::ScopedVar { scope, name }),
        Expr::EnvVar(name) => Some(AssignTarget::Env(name)),
        Expr::Null => Some(AssignTarget::Discard),
        Expr::DynamicCast { type_name, expr } => match *expr {
            Expr::Var(name) => Some(AssignTarget::DynamicTypedVar {
                type_name,
                scope: VarScope::Unqualified,
                name,
            }),
            Expr::ScopedVar(scope, name) => Some(AssignTarget::DynamicTypedVar {
                type_name,
                scope,
                name,
            }),
            _ => None,
        },
        Expr::Cast { type_name, expr } => match *expr {
            Expr::Var(name) => Some(AssignTarget::TypedVar {
                cast: type_name,
                scope: VarScope::Unqualified,
                name,
            }),
            Expr::ScopedVar(scope, name) => Some(AssignTarget::TypedVar {
                cast: type_name,
                scope,
                name,
            }),
            _ => None,
        },
        Expr::Member { target, property } => match *target {
            Expr::Var(var_name) => Some(AssignTarget::Member {
                scope: VarScope::Unqualified,
                var_name,
                property,
            }),
            Expr::ScopedVar(scope, var_name) => Some(AssignTarget::Member {
                scope,
                var_name,
                property,
            }),
            _ => None,
        },
        Expr::Index { target, index } => match *target {
            Expr::Var(var_name) => Some(AssignTarget::Index {
                scope: VarScope::Unqualified,
                var_name,
                index: *index,
            }),
            Expr::ScopedVar(scope, var_name) => Some(AssignTarget::Index {
                scope,
                var_name,
                index: *index,
            }),
            _ => None,
        },
        Expr::StaticMember { target, property } => Some(AssignTarget::StaticMember {
            target: *target,
            property,
        }),
        Expr::ArrayLiteral(items) => {
            let mut targets = Vec::with_capacity(items.len());
            for item in items {
                targets.push(expr_to_assign_target(item)?);
            }
            Some(AssignTarget::Multi(targets))
        }
        _ => None,
    }
}
