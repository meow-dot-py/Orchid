mod eval;
mod lexer;
mod parser;
mod value;

use eval::eval_expr;
pub use eval::MAX_RATIONAL_BITS;
use lexer::tokenize;
use parser::Parser;

use serde_json::{json, Value};

/// Shown with every calc error, so a model can fix its call (live test,
/// 2026-12-10: Qwen3.5 guessed add(...) and .add_days(...)).
const CALC_SYNTAX: &str = "Syntax: one expression per part, e.g. 2**10 + sqrt(2), round(19.99 * 3, 2), date(2026, 12, 10) + timedelta(days=90); separate parts with ';'.";

pub fn run_calc_sync(expression: &str) -> Result<Value, String> {
    // Several expressions separated by ';': each is evaluated on its own.
    let parts: Vec<&str> = expression.split(';').map(str::trim).filter(|p| !p.is_empty()).collect();
    if parts.len() > 1 {
        if parts.len() > 10 {
            return Err(format!("At most 10 expressions per call. {CALC_SYNTAX}"));
        }
        let mut out = Vec::new();
        for part in parts {
            let v = run_calc_one(part).map_err(|e| format!("{part}: {e}"))?;
            out.push(format!("{part} = {}", v["output"].as_str().unwrap_or_default()));
        }
        return Ok(json!({ "output": out.join("\n") }));
    }
    run_calc_one(expression).map_err(|e| if e.contains("Syntax:") { e } else { format!("{e}. {CALC_SYNTAX}") })
}

fn run_calc_one(expression: &str) -> Result<Value, String> {
    let expr_str = expression.trim();
    if expr_str.is_empty() || expr_str.len() > 1000 {
        return Err("Expression must be 1..1000 characters".to_string());
    }
    let tokens = tokenize(expr_str)?;
    let mut parser = Parser { tokens, pos: 0 };
    let ast = parser.parse_expr()?;
    if parser.pos != parser.tokens.len() {
        return Err("Unexpected trailing tokens in calc expression".to_string());
    }
    let result = eval_expr(&ast)?;
    Ok(json!({ "output": result.format_output() }))
}

pub async fn run_calc(expression: &str, timeout_s: u64) -> Result<Value, String> {
    let owned = expression.to_string();
    let res = tokio::time::timeout(
        std::time::Duration::from_secs(timeout_s),
        tokio::task::spawn_blocking(move || run_calc_sync(&owned)),
    )
    .await
    .map_err(|_| format!("calc timed out after {timeout_s}s"))?
    .map_err(|e| format!("calc task panic: {e}"))?;
    res
}
