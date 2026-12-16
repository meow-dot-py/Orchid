//! Splits `<think>` blocks out of a content token stream, and the rules that
//! tell a real think tag from one an answer merely mentions (04-inference
//! §4.3, decision 0043): an opening tag counts only at the start of a line
//! outside a code fence; a lone closing tag only outside code and next to a
//! line break or glued to the text it ends. Anything else is ordinary text.

/// A line that opens or closes a Markdown code fence (not a one-line
/// ```` ```code``` ````).
fn toggles_fence(line: &str) -> bool {
    let t = line.trim();
    ["```", "~~~"].iter().any(|f| t.starts_with(f) && !t[f.len()..].contains(f))
}

/// Byte position of the first real opening `tag` (lowercase) in `text`, which
/// must start outside a code fence.
pub(crate) fn find_open_tag(text: &str, tag: &str) -> Option<usize> {
    let (mut fence, mut off) = (false, 0);
    for line in text.split_inclusive('\n') {
        let t = line.trim_start();
        if !fence && t.get(..tag.len()).is_some_and(|p| p.eq_ignore_ascii_case(tag)) {
            return Some(off + line.len() - t.len());
        }
        if toggles_fence(line) {
            fence = !fence;
        }
        off += line.len();
    }
    None
}

/// Byte position of the first real lone closing `tag` (lowercase) in `text`.
pub(crate) fn find_lone_close_tag(text: &str, tag: &str) -> Option<usize> {
    let (mut fence, mut off) = (false, 0);
    for line in text.split_inclusive('\n') {
        if toggles_fence(line) {
            fence = !fence;
        } else if !fence {
            let low = line.to_ascii_lowercase();
            let mut from = 0;
            while let Some(rel) = low[from..].find(tag) {
                let pos = from + rel;
                let (before, after) = (&line[..pos], &line[pos + tag.len()..]);
                let in_code = before.matches('`').count() % 2 == 1;
                // "…so it is 4.</think>The answer": glued to the text it ends.
                let glued = before.chars().last().is_some_and(|c| !c.is_whitespace() && !"'\"“‘«([<>".contains(c));
                if !in_code && (glued || before.trim().is_empty() || after.trim().is_empty()) {
                    return Some(off + pos);
                }
                from = pos + tag.len();
            }
        }
        off += line.len();
    }
    None
}

pub struct ThinkStreamSplitter {
    pub in_think: bool,
    buf: String,
    /// The current line of content, as sent so far.
    line: String,
    in_fence: bool,
}

impl Default for ThinkStreamSplitter {
    fn default() -> Self {
        Self::new()
    }
}

fn push(events: &mut Vec<(&'static str, String)>, kind: &'static str, text: &str) {
    if text.is_empty() {
        return;
    }
    match events.last_mut() {
        Some((k, t)) if *k == kind => t.push_str(text),
        _ => events.push((kind, text.to_string())),
    }
}

impl ThinkStreamSplitter {
    const OPEN_TAG: &'static str = "<think>";
    const CLOSE_TAG: &'static str = "</think>";

    pub fn new() -> Self {
        Self {
            in_think: false,
            buf: String::new(),
            line: String::new(),
            in_fence: false,
        }
    }

    pub fn feed(&mut self, chunk: &str) -> Vec<(&'static str, String)> {
        let mut events = Vec::new();
        self.buf.push_str(chunk);

        while !self.buf.is_empty() {
            if self.in_think {
                if let Some(idx) = self.buf.find(Self::CLOSE_TAG) {
                    push(&mut events, "think", &self.buf[..idx]);
                    self.buf.drain(..idx + Self::CLOSE_TAG.len());
                    self.in_think = false;
                    self.line.clear();
                    continue;
                }
                let emit_len = self.buf.len() - partial_suffix_len(&self.buf, Self::CLOSE_TAG);
                push(&mut events, "think", &self.buf[..emit_len]);
                self.buf.drain(..emit_len);
                break;
            }
            // Only whitespace on this line so far: a tag here is a real one.
            if !self.in_fence && self.line.trim().is_empty() {
                let lead = self.buf.len() - self.buf.trim_start().len();
                if self.buf[lead..].starts_with(Self::OPEN_TAG) {
                    push(&mut events, "content", &self.buf[..lead]);
                    self.buf.drain(..lead + Self::OPEN_TAG.len());
                    self.in_think = true;
                    continue;
                }
                if Self::OPEN_TAG.starts_with(&self.buf[lead..]) {
                    // Whitespace, or the start of a tag: wait for the rest.
                    push(&mut events, "content", &self.buf[..lead]);
                    if self.buf[..lead].contains('\n') {
                        self.line.clear();
                    }
                    self.buf.drain(..lead);
                    break;
                }
            }
            let end = self.buf.find('\n').map_or(self.buf.len(), |i| i + 1);
            push(&mut events, "content", &self.buf[..end]);
            self.line.push_str(&self.buf[..end]);
            self.buf.drain(..end);
            if self.line.ends_with('\n') {
                if toggles_fence(&self.line) {
                    self.in_fence = !self.in_fence;
                }
                self.line.clear();
            }
        }

        events
    }

    pub fn flush(&mut self) -> Vec<(&'static str, String)> {
        if self.buf.is_empty() {
            return Vec::new();
        }
        let kind = if self.in_think { "think" } else { "content" };
        let out = std::mem::take(&mut self.buf);
        vec![(kind, out)]
    }
}

pub(crate) fn partial_suffix_len(text: &str, tag: &str) -> usize {
    let max_bytes = text.len().min(tag.len().saturating_sub(1));
    for n in (1..=max_bytes).rev() {
        let start = text.len() - n;
        if text.is_char_boundary(start) && tag.starts_with(&text[start..]) {
            return n;
        }
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    /// (thinking, content) after feeding `text` in pieces of `n` characters.
    fn split(text: &str, n: usize) -> (String, String) {
        let mut s = ThinkStreamSplitter::new();
        let chars: Vec<char> = text.chars().collect();
        let mut ev: Vec<(&str, String)> = chars.chunks(n).flat_map(|c| s.feed(&c.iter().collect::<String>())).collect();
        ev.extend(s.flush());
        let pick = |k: &str| ev.iter().filter(|(e, _)| *e == k).map(|(_, t)| t.as_str()).collect::<String>();
        (pick("think"), pick("content"))
    }

    #[test]
    fn real_blocks_split_and_mentioned_tags_stay() {
        for n in [1, 2, 3, 7, 500] {
            let s = |t: &str| split(t, n);
            let pair = |a: &str, b: &str| (a.to_string(), b.to_string());
            assert_eq!(s("<think>plan</think>Answer"), pair("plan", "Answer"), "n={n}");
            assert_eq!(s(" \n<think>plan</think>\nAnswer"), pair("plan", " \n\nAnswer"), "n={n}");
            // A short preamble, then a real block on its own line.
            assert_eq!(s("Let me see.\n<think>plan</think>Done"), pair("plan", "Let me see.\nDone"), "n={n}");
            // Mentions: inline code, plain prose, a fence.
            for t in [
                "Use the `<think>` tag to open. KEEP",
                "The <think> tag opens a block. KEEP",
                "Example:\n```\n<think>\nplan\n</think>\n```\nKEEP",
                "a < b\n<thin ice>\nKEEP",
            ] {
                assert_eq!(s(t), pair("", t), "n={n}");
            }
            // After a closed fence, tags count again.
            assert_eq!(s("```\nx\n```\n<think>p</think>ok"), pair("p", "```\nx\n```\nok"), "n={n}");
        }
    }

    #[test]
    fn lone_close_tag_counts_only_as_a_marker() {
        let f = |t: &str| find_lone_close_tag(t, "</think>");
        assert_eq!(f("I reason first.\n</think>\n\nAnswer"), Some(16));
        assert_eq!(f("I reason first.</think>\n\nAnswer"), Some(15));
        assert_eq!(f("I reason first.</think>Answer"), Some(15));
        assert_eq!(f("Models write \"</think>\" at the end."), None);
        assert_eq!(f("Look for `</think>` to know the reasoning ended."), None);
        assert_eq!(f("Look for the </think> tag."), None);
        assert_eq!(f("It ends with `</think>`\nand then the answer."), None);
        assert_eq!(f("```\n</think>\n```\n"), None);
    }
}
