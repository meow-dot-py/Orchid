//! `ask_user` (05-agent §16, decision 0045): the model asks 1–4 multiple-choice
//! questions on a card and the turn waits for the answers, like an approval.

use serde_json::{json, Value};

/// What the model gets when the user skips the card.
pub const SKIPPED: &str = "The user skipped the questions: decide yourself and say what you chose.";
const HEADER_MAX: usize = 12;

/// Check the model's arguments and return the questions as the card shows
/// them, or why they can't be shown, so the model can fix the call.
pub fn validate(args: &Value) -> Result<Value, String> {
    let qs = args["questions"].as_array().ok_or("ask_user needs questions: a list of 1 to 4.")?;
    if !(1..=4).contains(&qs.len()) {
        return Err(format!("ask_user takes 1 to 4 questions; got {}. Ask the most important ones.", qs.len()));
    }
    let mut out = Vec::new();
    for (i, q) in qs.iter().enumerate() {
        let n = i + 1;
        let text = q["question"].as_str().map(str::trim).filter(|t| !t.is_empty()).ok_or(format!("Question {n} has no question text."))?;
        let header: String = q["header"].as_str().map(str::trim).filter(|h| !h.is_empty()).unwrap_or(text).chars().take(HEADER_MAX).collect();
        let options = q["options"].as_array().ok_or(format!("Question {n} has no options."))?;
        if !(2..=6).contains(&options.len()) {
            return Err(format!("Question {n} needs 2 to 6 options; got {}.", options.len()));
        }
        let mut labels: Vec<&str> = Vec::new();
        let mut opts = Vec::new();
        for o in options {
            // A bare string is accepted as a label.
            let label = o["label"].as_str().or(o.as_str()).map(str::trim).filter(|l| !l.is_empty()).ok_or(format!("Question {n} has an option without a label."))?;
            if labels.contains(&label) {
                return Err(format!("Question {n} lists \"{label}\" twice."));
            }
            labels.push(label);
            opts.push(json!({ "label": label, "description": o["description"].as_str().map(str::trim).unwrap_or("") }));
        }
        out.push(json!({ "question": text, "header": header, "options": opts, "multi_select": q["multi_select"].as_bool().unwrap_or(false) }));
    }
    Ok(Value::Array(out))
}

/// The tool result for the user's answers (`{answers: [{selected, other?}]}`
/// or `{skipped: true}`), or why they don't fit the questions.
pub fn answer_text(questions: &Value, body: &Value) -> Result<String, String> {
    if body["skipped"].as_bool() == Some(true) {
        return Ok(SKIPPED.to_string());
    }
    let qs = questions.as_array().ok_or("No questions.")?;
    let answers = body["answers"].as_array().ok_or("answers must be a list, one per question.")?;
    if answers.len() != qs.len() {
        return Err(format!("{} questions, {} answers.", qs.len(), answers.len()));
    }
    let mut lines = Vec::new();
    for (q, a) in qs.iter().zip(answers) {
        let header = q["header"].as_str().unwrap_or("");
        let labels: Vec<&str> = q["options"].as_array().into_iter().flatten().filter_map(|o| o["label"].as_str()).collect();
        let picked: Vec<&str> = a["selected"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
        if let Some(bad) = picked.iter().find(|p| !labels.contains(p)) {
            return Err(format!("\"{bad}\" is not an option of \"{header}\"."));
        }
        if picked.len() > 1 && !q["multi_select"].as_bool().unwrap_or(false) {
            return Err(format!("\"{header}\" takes one answer."));
        }
        let other = a["other"].as_str().map(str::trim).filter(|o| !o.is_empty());
        let mut parts: Vec<String> = picked.iter().map(|p| p.to_string()).collect();
        if let Some(o) = other {
            parts.push(format!("(in their own words) {o}"));
        }
        if parts.is_empty() {
            return Err(format!("\"{header}\" has no answer: pick an option, write one, or skip."));
        }
        lines.push(format!("{header}: {}", parts.join("; ")));
    }
    Ok(format!("The user answered:\n{}", lines.join("\n")))
}
