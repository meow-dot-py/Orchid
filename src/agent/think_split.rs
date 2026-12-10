//! Splits `<think>` blocks out of a content token stream.

pub struct ThinkStreamSplitter {
    pub in_think: bool,
    buf: String,
}

impl Default for ThinkStreamSplitter {
    fn default() -> Self {
        Self::new()
    }
}

impl ThinkStreamSplitter {
    const OPEN_TAG: &'static str = "<think>";
    const CLOSE_TAG: &'static str = "</think>";

    pub fn new() -> Self {
        Self {
            in_think: false,
            buf: String::new(),
        }
    }

    pub fn feed(&mut self, chunk: &str) -> Vec<(&'static str, String)> {
        let mut events = Vec::new();
        self.buf.push_str(chunk);

        while !self.buf.is_empty() {
            if !self.in_think {
                if let Some(idx) = self.buf.find(Self::OPEN_TAG) {
                    if idx > 0 {
                        events.push(("content", self.buf[..idx].to_string()));
                    }
                    self.buf = self.buf[idx + Self::OPEN_TAG.len()..].to_string();
                    self.in_think = true;
                    continue;
                }
                let keep = partial_suffix_len(&self.buf, Self::OPEN_TAG);
                let emit_len = self.buf.len() - keep;
                if emit_len > 0 {
                    events.push(("content", self.buf[..emit_len].to_string()));
                    self.buf = self.buf[emit_len..].to_string();
                }
                break;
            } else {
                if let Some(idx) = self.buf.find(Self::CLOSE_TAG) {
                    if idx > 0 {
                        events.push(("think", self.buf[..idx].to_string()));
                    }
                    self.buf = self.buf[idx + Self::CLOSE_TAG.len()..].to_string();
                    self.in_think = false;
                    continue;
                }
                let keep = partial_suffix_len(&self.buf, Self::CLOSE_TAG);
                let emit_len = self.buf.len() - keep;
                if emit_len > 0 {
                    events.push(("think", self.buf[..emit_len].to_string()));
                    self.buf = self.buf[emit_len..].to_string();
                }
                break;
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
