mod eval;
mod lexer;
mod parser;
mod value;

use eval::eval_expr;
pub use eval::MAX_RATIONAL_BITS;
use lexer::tokenize;
use parser::Parser;

use serde_json::{json, Value};

pub fn run_calc_sync(expression: &str) -> Result<Value, String> {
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
