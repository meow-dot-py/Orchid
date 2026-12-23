//! What a background process printed (spec 05 §20.3): plain text without
//! terminal codes, only the last part of it, in memory only.
//!
//! Positions count the bytes of that text from the start, dropped ones
//! included, so one keeps its meaning while the buffer moves on.

/// Where the reader is inside a terminal code.
#[derive(Clone, Copy, PartialEq)]
enum Code {
    Text,
    Escape,
    /// `ESC [ …`, ends with a letter or one of `@` to `~`.
    Csi,
    /// A title and the like: ends with BEL or `ESC \`.
    Text7,
    Text7Escape,
    /// `ESC ( B`: one more character.
    One,
}

pub struct Output {
    text: String,
    /// Position of `text`'s first byte.
    start: u64,
    /// Where the unfinished last line starts.
    line: u64,
    cap: usize,
    /// Bytes of a character that hasn't arrived whole.
    partial: Vec<u8>,
    code: Code,
    /// A `\r` came: what follows writes over the line, unless it is `\n`.
    back: bool,
    /// The lowest position rewritten since `take_rewritten`.
    rewritten: Option<u64>,
}

/// A piece of the output, for the model.
#[derive(Debug, PartialEq)]
pub struct Part {
    pub text: String,
    pub from: u64,
    pub to: u64,
    /// Asked for but no longer kept.
    pub gone: u64,
    /// Between what was asked for and `from`: kept, but left out here.
    pub skipped: u64,
}

impl Output {
    pub fn new(cap: usize) -> Self {
        Self { text: String::new(), start: 0, line: 0, cap: cap.max(1), partial: Vec::new(), code: Code::Text, back: false, rewritten: None }
    }

    pub fn end(&self) -> u64 {
        self.start + self.text.len() as u64
    }

    /// Where the kept text starts: this much is gone.
    pub fn start(&self) -> u64 {
        self.start
    }

    pub fn push(&mut self, bytes: &[u8]) {
        let mut data = std::mem::take(&mut self.partial);
        data.extend_from_slice(bytes);
        let mut rest = data.as_slice();
        while !rest.is_empty() {
            match std::str::from_utf8(rest) {
                Ok(s) => {
                    s.chars().for_each(|c| self.take(c));
                    break;
                }
                Err(e) => {
                    let (good, bad) = rest.split_at(e.valid_up_to());
                    // Valid up to there, so nothing is replaced.
                    String::from_utf8_lossy(good).chars().for_each(|c| self.take(c));
                    match e.error_len() {
                        Some(n) => {
                            self.take(char::REPLACEMENT_CHARACTER);
                            rest = &bad[n..];
                        }
                        None => {
                            self.partial = bad.to_vec();
                            break;
                        }
                    }
                }
            }
        }
        self.trim();
    }

    fn take(&mut self, c: char) {
        self.code = match (self.code, c) {
            // Whatever it was in, a new code starts.
            (Code::Text7, '\x1b') => Code::Text7Escape,
            (_, '\x1b') => Code::Escape,
            (Code::Text, '\u{9b}') => Code::Csi,
            (Code::Text, _) => {
                self.plain(c);
                Code::Text
            }
            (Code::Escape, '[') => Code::Csi,
            (Code::Escape, ']' | 'P' | 'X' | '^' | '_') => Code::Text7,
            (Code::Escape, ' '..='/') => Code::One,
            (Code::Csi, '@'..='~') => Code::Text,
            (Code::Csi, _) => Code::Csi,
            (Code::Text7, '\x07') => Code::Text,
            (Code::Text7, _) => Code::Text7,
            (Code::Escape | Code::One | Code::Text7Escape, _) => Code::Text,
        };
    }

    fn plain(&mut self, c: char) {
        match c {
            '\r' => self.back = true,
            '\n' => {
                self.back = false;
                self.text.push('\n');
                self.line = self.end();
            }
            '\x08' => {
                if self.end() > self.line.max(self.start) {
                    self.text.pop();
                    self.mark(self.end());
                }
            }
            // The mark some programs start their output with.
            '\u{feff}' if self.end() == 0 => {}
            c if c.is_control() && c != '\t' => {}
            c => {
                if std::mem::take(&mut self.back) {
                    let at = self.line.max(self.start);
                    if self.end() > at {
                        self.text.truncate((at - self.start) as usize);
                        self.mark(at);
                    }
                }
                self.text.push(c);
            }
        }
    }

    fn mark(&mut self, at: u64) {
        self.rewritten = Some(self.rewritten.map_or(at, |r| r.min(at)));
    }

    /// The lowest position whose text changed since the last call.
    pub fn take_rewritten(&mut self) -> Option<u64> {
        self.rewritten.take()
    }

    /// Keep the end, from a line's start when there is one near.
    fn trim(&mut self) {
        if self.text.len() <= self.cap + self.cap / 4 {
            return;
        }
        let mut cut = self.text.len() - self.cap;
        while !self.text.is_char_boundary(cut) {
            cut += 1;
        }
        if let Some(n) = self.text.as_bytes()[cut..].iter().take(2000).position(|b| *b == b'\n') {
            cut += n + 1;
        }
        self.text.drain(..cut);
        self.start += cut as u64;
    }

    /// `at` as an index into `text`, on a character's start.
    fn index(&self, at: u64) -> usize {
        let mut i = (at.saturating_sub(self.start) as usize).min(self.text.len());
        while !self.text.is_char_boundary(i) {
            i += 1;
        }
        i
    }

    pub fn from(&self, at: u64) -> &str {
        &self.text[self.index(at)..]
    }

    /// Everything from `at`, or as much of its end as `max` characters hold.
    pub fn last(&self, at: u64, max: usize) -> Part {
        let first = self.index(at);
        let text = &self.text[first..];
        let cut = text.char_indices().rev().nth(max.max(1) - 1).map_or(0, |(i, _)| i);
        self.part(at, first, first + cut, self.text.len())
    }

    /// From `at` on, up to `max` characters.
    pub fn next(&self, at: u64, max: usize) -> Part {
        let first = self.index(at);
        let text = &self.text[first..];
        let len = text.char_indices().nth(max.max(1)).map_or(text.len(), |(i, _)| i);
        self.part(at, first, first, first + len)
    }

    fn part(&self, asked: u64, first: usize, from: usize, to: usize) -> Part {
        Part {
            text: self.text[from..to].to_string(),
            from: self.start + from as u64,
            to: self.start + to as u64,
            gone: self.start.saturating_sub(asked),
            skipped: (from - first) as u64,
        }
    }

    /// For the page: the whole lines from `at`, the unfinished last one, and
    /// where that one starts. Only that one can still change, so reading on
    /// from there misses nothing.
    pub fn lines(&self, at: u64) -> (&str, &str, u64) {
        let next = self.line.max(self.start);
        let (whole, last) = self.text.split_at((next - self.start) as usize);
        (&whole[self.index(at).min(whole.len())..], last, next)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn out(chunks: &[&[u8]]) -> Output {
        let mut o = Output::new(1000);
        chunks.iter().for_each(|c| o.push(c));
        o
    }

    #[test]
    fn terminal_codes_go_and_characters_arrive_in_pieces() {
        let o = out(&[b"\xef\xbb\xbf\x1b[1;32mgreen\x1b[0m \x1b]0;a title\x07b\x1b]8;;http://x\x1b\\link\x1b(B\r", b"\ncaf\xc3", b"\xa9 \xff!\x1b", b"[2Kend"]);
        assert_eq!(o.from(0), "green blink\ncafé \u{fffd}!end");
    }

    #[test]
    fn a_line_written_over_counts_once() {
        let mut o = out(&[b"start\r\n 10%\r 50%", b"\r"]);
        assert_eq!(o.from(0), "start\n 50%");
        o.take_rewritten();
        o.push(b"done\n");
        assert_eq!(o.from(0), "start\ndone\n");
        // Whoever read " 50%" reads that line again.
        assert_eq!(o.take_rewritten(), Some(6));
        o.push(b"ab\x08c");
        assert_eq!(o.lines(6), ("done\n", "ac", 11));
        assert_eq!(o.take_rewritten(), Some(12));
    }

    #[test]
    fn the_end_is_kept_and_positions_hold() {
        let mut o = Output::new(1000);
        for i in 0..1000 {
            o.push(format!("line {i}\n").as_bytes());
        }
        assert_eq!(o.end(), 8890);
        assert!(o.text.len() <= 1250 && o.from(0).starts_with("line ") && o.from(0).ends_with("line 999\n"));
        let p = o.last(8000, 18);
        assert_eq!((p.text.as_str(), p.from, p.to, p.gone, p.skipped), ("line 998\nline 999\n", 8872, 8890, 0, 872));
        let p = o.next(8872, 8);
        assert_eq!((p.text.as_str(), p.to), ("line 998", 8880));
        assert_eq!(o.last(100, 5).gone, o.start() - 100);
        // One endless line, with characters of several bytes.
        let mut o = Output::new(1000);
        (0..2000).for_each(|_| o.push("é".as_bytes()));
        assert!(o.text.len() <= 1250 && o.end() == 4000);
        o.push(b"\rx");
        assert_eq!(o.from(0), "x");
        assert_eq!(o.next(99_999, 5).text, "");
    }
}
