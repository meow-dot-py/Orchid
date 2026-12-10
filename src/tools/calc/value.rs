//! Calc values and their output formatting.

use chrono::{Duration as ChronoDuration, NaiveDate};
use num_rational::BigRational;
use num_traits::ToPrimitive;

#[derive(Debug, Clone)]
pub(crate) enum CalcVal {
    Rat(BigRational),
    Float(f64),
    Date(NaiveDate),
    Delta(ChronoDuration),
    List(Vec<CalcVal>),
}

impl CalcVal {
    pub(crate) fn to_f64(&self) -> Result<f64, String> {
        match self {
            CalcVal::Rat(r) => {
                let n = r.numer().to_f64().ok_or("Number too large for float")?;
                let d = r
                    .denom()
                    .to_f64()
                    .ok_or("Denominator too large for float")?;
                Ok(n / d)
            }
            CalcVal::Float(f) => Ok(*f),
            _ => Err("Expected numeric value".to_string()),
        }
    }

    pub(crate) fn to_i64(&self) -> Result<i64, String> {
        match self {
            CalcVal::Rat(r) if r.is_integer() => r
                .numer()
                .to_i64()
                .ok_or_else(|| "Integer out of range".to_string()),
            CalcVal::Float(f) if f.fract() == 0.0 => Ok(*f as i64),
            _ => Err("Expected integer value".to_string()),
        }
    }

    pub(crate) fn format_output(&self) -> String {
        match self {
            CalcVal::Rat(r) => {
                if r.is_integer() {
                    r.numer().to_string()
                } else {
                    let approx =
                        r.numer().to_f64().unwrap_or(0.0) / r.denom().to_f64().unwrap_or(1.0);
                    let approx_str = format_float(approx);
                    let exact = format!("{}/{}", r.numer(), r.denom());
                    if exact != approx_str {
                        format!("{exact} (≈ {approx_str})")
                    } else {
                        exact
                    }
                }
            }
            CalcVal::Float(f) => format_float(*f),
            CalcVal::Date(d) => d.format("%Y-%m-%d").to_string(),
            CalcVal::Delta(dt) => {
                let days = dt.num_days();
                format!("{days} day{}", if days.abs() == 1 { "" } else { "s" })
            }
            CalcVal::List(items) => {
                let inner: Vec<String> = items.iter().map(|v| v.format_output()).collect();
                format!("[{}]", inner.join(", "))
            }
        }
    }
}

pub(crate) fn format_float(v: f64) -> String {
    if v.is_nan() {
        return "NaN".to_string();
    }
    if v.is_infinite() {
        return if v.is_sign_positive() {
            "inf".to_string()
        } else {
            "-inf".to_string()
        };
    }
    let s = format!("{v:.15}");
    if s.contains('.') {
        let trimmed = s.trim_end_matches('0').trim_end_matches('.');
        if trimmed == "-0" {
            "0".to_string()
        } else {
            trimmed.to_string()
        }
    } else {
        s
    }
}
