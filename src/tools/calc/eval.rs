//! Bounded evaluator: exact rationals, floats, dates (spec 05-agent §9 safety floor).

use super::parser::{BinOp, CallArg, Expr};
use super::value::CalcVal;
use chrono::{Duration as ChronoDuration, NaiveDate};
use num_bigint::BigInt;
use num_rational::BigRational;
use num_traits::{Signed, ToPrimitive, Zero};
use std::collections::HashMap;

/// Safety floor (spec 05-agent §9): no exact value may exceed this many bits
/// (numerator + denominator). Every binary operation on two in-bound values is
/// therefore cheap, and `**` is rejected *before* computing when its result
/// would exceed the bound.
pub const MAX_RATIONAL_BITS: u64 = 65_536;

pub(crate) fn rat_bits(r: &BigRational) -> u64 {
    r.numer().bits() + r.denom().bits()
}

pub(crate) fn check_bits(r: BigRational) -> Result<BigRational, String> {
    if rat_bits(&r) > MAX_RATIONAL_BITS {
        return Err(format!(
            "Result exceeds the {MAX_RATIONAL_BITS}-bit safety bound; use run_python for very large numbers"
        ));
    }
    Ok(r)
}

pub(crate) fn check_val(v: CalcVal) -> Result<CalcVal, String> {
    match v {
        CalcVal::Rat(r) => Ok(CalcVal::Rat(check_bits(r)?)),
        CalcVal::List(items) => Ok(CalcVal::List(
            items.into_iter().map(check_val).collect::<Result<_, _>>()?,
        )),
        other => Ok(other),
    }
}

pub(crate) const DATE_RANGE_ERR: &str = "Date arithmetic out of range";

pub(crate) fn eval_expr(expr: &Expr) -> Result<CalcVal, String> {
    check_val(eval_expr_unchecked(expr)?)
}

pub(crate) fn eval_expr_unchecked(expr: &Expr) -> Result<CalcVal, String> {
    match expr {
        Expr::NumInt(n) => Ok(CalcVal::Rat(BigRational::from_integer(n.clone()))),
        Expr::NumFloat(f) => Ok(CalcVal::Float(*f)),
        Expr::Str(_) => {
            Err("Only numerical constants are accepted outside date/Symbol".to_string())
        }
        Expr::List(items) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                out.push(eval_expr(item)?);
            }
            Ok(CalcVal::List(out))
        }
        Expr::Ident(name) => match name.as_str() {
            "pi" => Ok(CalcVal::Float(std::f64::consts::PI)),
            "e" | "E" => Ok(CalcVal::Float(std::f64::consts::E)),
            _ => Err(format!("Unknown or disallowed symbol: {name}")),
        },
        Expr::Unary { op, expr } => {
            let val = eval_expr(expr)?;
            match (*op, val) {
                ('+', v) => Ok(v),
                ('-', CalcVal::Rat(r)) => Ok(CalcVal::Rat(-r)),
                ('-', CalcVal::Float(f)) => Ok(CalcVal::Float(-f)),
                ('-', CalcVal::Delta(d)) => Ok(CalcVal::Delta(-d)),
                _ => Err("Unsupported unary operand".to_string()),
            }
        }
        Expr::Bin { op, left, right } => {
            let lv = eval_expr(left)?;
            let rv = eval_expr(right)?;
            eval_bin(*op, lv, rv)
        }
        Expr::Call { name, args } => eval_call(name, args),
    }
}

pub(crate) fn eval_bin(op: BinOp, left: CalcVal, right: CalcVal) -> Result<CalcVal, String> {
    match (op, &left, &right) {
        (BinOp::Add, CalcVal::Date(d), CalcVal::Delta(dt))
        | (BinOp::Add, CalcVal::Delta(dt), CalcVal::Date(d)) => d
            .checked_add_signed(*dt)
            .map(CalcVal::Date)
            .ok_or_else(|| DATE_RANGE_ERR.to_string()),
        (BinOp::Sub, CalcVal::Date(d), CalcVal::Delta(dt)) => d
            .checked_sub_signed(*dt)
            .map(CalcVal::Date)
            .ok_or_else(|| DATE_RANGE_ERR.to_string()),
        (BinOp::Sub, CalcVal::Date(d1), CalcVal::Date(d2)) => {
            Ok(CalcVal::Delta(d1.signed_duration_since(*d2)))
        }
        (BinOp::Add, CalcVal::Delta(a), CalcVal::Delta(b)) => a
            .checked_add(b)
            .map(CalcVal::Delta)
            .ok_or_else(|| DATE_RANGE_ERR.to_string()),
        (BinOp::Sub, CalcVal::Delta(a), CalcVal::Delta(b)) => a
            .checked_sub(b)
            .map(CalcVal::Delta)
            .ok_or_else(|| DATE_RANGE_ERR.to_string()),
        (BinOp::Mul, CalcVal::Delta(d), CalcVal::Rat(r))
        | (BinOp::Mul, CalcVal::Rat(r), CalcVal::Delta(d))
            if r.is_integer() =>
        {
            let k = r.numer().to_i32().ok_or("Multiplier too large")?;
            d.checked_mul(k)
                .map(CalcVal::Delta)
                .ok_or_else(|| DATE_RANGE_ERR.to_string())
        }
        (_, CalcVal::Rat(a), CalcVal::Rat(b)) => match op {
            BinOp::Add => Ok(CalcVal::Rat(a + b)),
            BinOp::Sub => Ok(CalcVal::Rat(a - b)),
            BinOp::Mul => Ok(CalcVal::Rat(a * b)),
            BinOp::Div => {
                if b.is_zero() {
                    return Err("Division by zero".to_string());
                }
                Ok(CalcVal::Rat(a / b))
            }
            BinOp::FloorDiv => {
                if b.is_zero() {
                    return Err("Division by zero".to_string());
                }
                Ok(CalcVal::Rat(BigRational::from_integer(
                    (a / b).floor().to_integer(),
                )))
            }
            BinOp::Mod => {
                if b.is_zero() {
                    return Err("Modulo by zero".to_string());
                }
                let q = (a / b).floor();
                Ok(CalcVal::Rat(a - q * b))
            }
            BinOp::Pow => {
                let exp_f = CalcVal::Rat(b.clone()).to_f64()?;
                if exp_f.abs() > 10_000.0 {
                    return Err("Exponent exceeds safe bound (|exp| <= 10000)".to_string());
                }
                if b.is_integer() {
                    if let Some(exp_i) = b.numer().to_i32() {
                        let predicted = rat_bits(a).saturating_mul(u64::from(exp_i.unsigned_abs()));
                        if predicted > MAX_RATIONAL_BITS && rat_bits(a) > 2 {
                            return Err(format!(
                                "Result exceeds the {MAX_RATIONAL_BITS}-bit safety bound; use run_python for very large numbers"
                            ));
                        }
                        if exp_i >= 0 {
                            return Ok(CalcVal::Rat(pow_rat(a, exp_i as u32)));
                        } else if !a.is_zero() {
                            return Ok(CalcVal::Rat(pow_rat(&a.recip(), (-exp_i) as u32)));
                        } else {
                            return Err("Zero cannot be raised to a negative power".to_string());
                        }
                    }
                }
                let base_f = CalcVal::Rat(a.clone()).to_f64()?;
                Ok(CalcVal::Float(base_f.powf(exp_f)))
            }
        },
        _ => {
            let a = left.to_f64()?;
            let b = right.to_f64()?;
            match op {
                BinOp::Add => Ok(CalcVal::Float(a + b)),
                BinOp::Sub => Ok(CalcVal::Float(a - b)),
                BinOp::Mul => Ok(CalcVal::Float(a * b)),
                BinOp::Div => {
                    if b == 0.0 {
                        return Err("Division by zero".to_string());
                    }
                    Ok(CalcVal::Float(a / b))
                }
                BinOp::FloorDiv => {
                    if b == 0.0 {
                        return Err("Division by zero".to_string());
                    }
                    Ok(CalcVal::Float((a / b).floor()))
                }
                BinOp::Mod => {
                    if b == 0.0 {
                        return Err("Modulo by zero".to_string());
                    }
                    Ok(CalcVal::Float(a.rem_euclid(b)))
                }
                BinOp::Pow => {
                    if b.abs() > 10_000.0 {
                        return Err("Exponent exceeds safe bound (|exp| <= 10000)".to_string());
                    }
                    Ok(CalcVal::Float(a.powf(b)))
                }
            }
        }
    }
}

pub(crate) fn pow_rat(base: &BigRational, mut exp: u32) -> BigRational {
    let mut result = BigRational::from_integer(BigInt::from(1));
    let mut b = base.clone();
    while exp > 0 {
        if exp & 1 == 1 {
            result *= &b;
        }
        exp >>= 1;
        if exp > 0 {
            b = &b * &b;
        }
    }
    result
}

pub(crate) fn eval_pos_args(args: &[CallArg]) -> Result<Vec<CalcVal>, String> {
    let mut out = Vec::with_capacity(args.len());
    for a in args {
        match a {
            CallArg::Pos(e) => out.push(eval_expr(e)?),
            CallArg::Kw(k, _) => {
                return Err(format!("Keyword arguments are not allowed in calc ({k})"));
            }
        }
    }
    Ok(out)
}

pub(crate) fn eval_call(name: &str, args: &[CallArg]) -> Result<CalcVal, String> {
    if matches!(
        name,
        "Symbol" | "simplify" | "expand" | "factor" | "solve" | "diff" | "integrate"
    ) {
        return Err(format!(
            "Symbolic algebra ('{name}') is delegated to `run_python` (SymPy) when Python is available; native `calc` evaluates exact arithmetic, scientific functions, and dates."
        ));
    }

    match name {
        "Rational" => {
            let vals = eval_pos_args(args)?;
            if vals.len() != 2 {
                return Err("Rational requires 2 integer arguments".to_string());
            }
            let n = match &vals[0] {
                CalcVal::Rat(r) if r.is_integer() => r.numer().clone(),
                _ => return Err("Rational arguments must be integers".to_string()),
            };
            let d = match &vals[1] {
                CalcVal::Rat(r) if r.is_integer() => r.numer().clone(),
                _ => return Err("Rational arguments must be integers".to_string()),
            };
            if d.is_zero() {
                return Err("Division by zero in Rational".to_string());
            }
            Ok(CalcVal::Rat(BigRational::new(n, d)))
        }
        "abs" | "Abs" => {
            let vals = eval_pos_args(args)?;
            if vals.len() != 1 {
                return Err("abs requires 1 argument".to_string());
            }
            match &vals[0] {
                CalcVal::Rat(r) => Ok(CalcVal::Rat(r.abs())),
                CalcVal::Float(f) => Ok(CalcVal::Float(f.abs())),
                _ => Err("abs requires numeric argument".to_string()),
            }
        }
        "factorial" => {
            let vals = eval_pos_args(args)?;
            if vals.len() != 1 {
                return Err("factorial requires 1 argument".to_string());
            }
            let n = vals[0].to_i64()?;
            if !(0..=2000).contains(&n) {
                return Err("factorial argument must be in 0..=2000".to_string());
            }
            let mut acc = BigInt::from(1);
            for k in 2..=(n as u64) {
                acc *= k;
            }
            Ok(CalcVal::Rat(BigRational::from_integer(acc)))
        }
        "pow" => {
            let vals = eval_pos_args(args)?;
            if vals.len() != 2 {
                return Err("pow requires 2 arguments".to_string());
            }
            eval_bin(BinOp::Pow, vals[0].clone(), vals[1].clone())
        }
        "sqrt" => {
            let vals = eval_pos_args(args)?;
            if vals.len() != 1 {
                return Err("sqrt requires 1 argument".to_string());
            }
            let x = vals[0].to_f64()?;
            if x < 0.0 {
                return Err("sqrt domain error".to_string());
            }
            Ok(CalcVal::Float(x.sqrt()))
        }
        "sin" | "cos" | "tan" | "asin" | "acos" | "atan" | "log" | "ln" | "exp" | "floor"
        | "ceil" => {
            let vals = eval_pos_args(args)?;
            if vals.len() != 1 {
                if name == "log" && vals.len() == 2 {
                    let x = vals[0].to_f64()?;
                    let base = vals[1].to_f64()?;
                    return Ok(CalcVal::Float(x.log(base)));
                }
                return Err(format!("{name} requires 1 argument"));
            }
            let x = vals[0].to_f64()?;
            let res = match name {
                "sin" => x.sin(),
                "cos" => x.cos(),
                "tan" => x.tan(),
                "asin" => x.asin(),
                "acos" => x.acos(),
                "atan" => x.atan(),
                "log" | "ln" => x.ln(),
                "exp" => x.exp(),
                "floor" => x.floor(),
                "ceil" => x.ceil(),
                _ => unreachable!(),
            };
            Ok(CalcVal::Float(res))
        }
        "round" => {
            let vals = eval_pos_args(args)?;
            if vals.is_empty() || vals.len() > 2 {
                return Err("round requires 1 or 2 arguments".to_string());
            }
            let x = vals[0].to_f64()?;
            if vals.len() == 1 {
                Ok(CalcVal::Rat(BigRational::from_integer(BigInt::from(
                    x.round() as i64,
                ))))
            } else {
                let digits = vals[1].to_i64()?.clamp(-12, 12) as i32;
                let factor = 10f64.powi(digits);
                Ok(CalcVal::Float((x * factor).round() / factor))
            }
        }
        "min" | "max" | "sum" => {
            let vals = eval_pos_args(args)?;
            let flat: Vec<CalcVal> = if vals.len() == 1 {
                if let CalcVal::List(items) = &vals[0] {
                    items.clone()
                } else {
                    vals
                }
            } else {
                vals
            };
            if flat.is_empty() {
                if name == "sum" {
                    return Ok(CalcVal::Rat(BigRational::zero()));
                }
                return Err(format!("{name} requires at least 1 value"));
            }
            if name == "sum" {
                let mut acc = CalcVal::Rat(BigRational::zero());
                for item in flat {
                    acc = eval_bin(BinOp::Add, acc, item)?;
                }
                Ok(acc)
            } else {
                let is_min = name == "min";
                let mut best = flat[0].clone();
                for item in &flat[1..] {
                    let cmp = item
                        .to_f64()?
                        .partial_cmp(&best.to_f64()?)
                        .unwrap_or(std::cmp::Ordering::Equal);
                    if (is_min && cmp == std::cmp::Ordering::Less)
                        || (!is_min && cmp == std::cmp::Ordering::Greater)
                    {
                        best = item.clone();
                    }
                }
                Ok(best)
            }
        }
        "date" => {
            let vals = eval_pos_args(args)?;
            if vals.len() != 3 {
                return Err("date requires (year, month, day)".to_string());
            }
            let y = i32::try_from(vals[0].to_i64()?).map_err(|_| "Year out of range")?;
            let m = u32::try_from(vals[1].to_i64()?).map_err(|_| "Month out of range")?;
            let d = u32::try_from(vals[2].to_i64()?).map_err(|_| "Day out of range")?;
            let dt = NaiveDate::from_ymd_opt(y, m, d)
                .ok_or_else(|| format!("Invalid date: {y}-{m}-{d}"))?;
            Ok(CalcVal::Date(dt))
        }
        "timedelta" => {
            let mut kw_map: HashMap<String, i64> = HashMap::new();
            let mut pos_vals: Vec<i64> = Vec::new();
            for a in args {
                match a {
                    CallArg::Pos(e) => pos_vals.push(eval_expr(e)?.to_i64()?),
                    CallArg::Kw(k, e) => {
                        kw_map.insert(k.clone(), eval_expr(e)?.to_i64()?);
                    }
                }
            }
            if let Some(bad) = kw_map.keys().find(|k| {
                !matches!(
                    k.as_str(),
                    "days" | "weeks" | "hours" | "minutes" | "seconds"
                )
            }) {
                return Err(format!("Unknown timedelta argument: {bad}"));
            }
            let kw = |k: &str| kw_map.get(k).copied().unwrap_or(0);
            let parts = [
                ChronoDuration::try_days(pos_vals.first().copied().unwrap_or(0)),
                ChronoDuration::try_days(kw("days")),
                kw("weeks")
                    .checked_mul(7)
                    .and_then(ChronoDuration::try_days),
                ChronoDuration::try_hours(kw("hours")),
                ChronoDuration::try_minutes(kw("minutes")),
                ChronoDuration::try_seconds(pos_vals.get(1).copied().unwrap_or(0)),
                ChronoDuration::try_seconds(kw("seconds")),
            ];
            let mut total = ChronoDuration::zero();
            for part in parts {
                let part = part.ok_or_else(|| DATE_RANGE_ERR.to_string())?;
                total = total
                    .checked_add(&part)
                    .ok_or_else(|| DATE_RANGE_ERR.to_string())?;
            }
            Ok(CalcVal::Delta(total))
        }
        _ => Err(format!(
            "Only direct calls to whitelisted math functions are allowed (got '{name}')"
        )),
    }
}
