//! Loop guard (spec 04-inference §4.4): detects a model repeating itself on
//! the stream, separately for thinking and for the answer.
//!
//! Two signals:
//! - the same span (≥ `span_chars`) repeated `repeats` times back to back,
//!   found as a period in the trailing text;
//! - a distinct-word ratio below `distinct_ratio` over the last
//!   `window_words` words.

use crate::inference::generation::LoopGuardCfg;
use std::collections::{HashSet, VecDeque};

/// Trailing text kept for period detection.
const WINDOW_CHARS: usize = 8192;
/// Longest repeated unit searched for. Longer cycles are left to the
/// distinct-word ratio.
const MAX_PERIOD: usize = 1024;
/// Shortest unit: shorter cycles ("aaaa…") are caught as longer multiples.
const MIN_PERIOD: usize = 4;
/// Check after this many new chars, to keep the cost per token tiny.
const CHECK_EVERY: usize = 48;

#[derive(Debug, Clone, PartialEq)]
pub struct LoopHit {
    /// Length of the repeated unit in chars (0 for the distinct-ratio signal).
    pub period_chars: usize,
    /// How many back-to-back copies of the unit end the stream.
    pub repeats: usize,
    /// One copy of the repeated unit (or the low-variety tail), for the UI.
    pub sample: String,
}

pub struct LoopDetector {
    cfg: LoopGuardCfg,
    tail: VecDeque<char>,
    since_check: usize,
    words: VecDeque<String>,
    word_buf: String,
}

impl LoopDetector {
    pub fn new(cfg: LoopGuardCfg) -> Self {
        Self { cfg, tail: VecDeque::new(), since_check: 0, words: VecDeque::new(), word_buf: String::new() }
    }

    /// Feed a streamed piece. Returns a hit as soon as the stream loops.
    pub fn feed(&mut self, piece: &str) -> Option<LoopHit> {
        for ch in piece.chars() {
            self.tail.push_back(ch);
            if self.tail.len() > WINDOW_CHARS {
                self.tail.pop_front();
            }
            if ch.is_whitespace() {
                self.push_word();
            } else {
                self.word_buf.push(ch);
            }
        }
        self.since_check += piece.chars().count();
        if self.since_check < CHECK_EVERY {
            return None;
        }
        self.since_check = 0;
        self.check_period().or_else(|| self.check_variety())
    }

    fn push_word(&mut self) {
        if self.word_buf.is_empty() {
            return;
        }
        let w = std::mem::take(&mut self.word_buf).to_lowercase();
        self.words.push_back(w);
        if self.words.len() > self.cfg.window_words.max(1) {
            self.words.pop_front();
        }
    }

    fn check_period(&self) -> Option<LoopHit> {
        let text: Vec<char> = self.tail.iter().copied().collect();
        let n = text.len();
        let repeats = self.cfg.repeats.max(2);
        let span = self.cfg.span_chars.max(MIN_PERIOD);
        let max_p = MAX_PERIOD.min(n / repeats);
        for p in MIN_PERIOD..=max_p {
            // The repeated unit must be at least `span` chars: use the
            // smallest multiple of `p` that is.
            let unit = p * span.div_ceil(p);
            let need = unit * repeats;
            if need > n {
                continue;
            }
            let start = n - need;
            if (start..n - p).all(|i| text[i] == text[i + p]) {
                // Count how far back the cycle reaches, for the UI.
                let mut first = start;
                while first >= p && text[first - 1] == text[first - 1 + p] {
                    first -= 1;
                }
                let copies = (n - first) / unit;
                let sample: String = text[n - unit..].iter().collect();
                if sample.trim().is_empty() {
                    continue; // runs of whitespace are formatting, not a loop
                }
                return Some(LoopHit { period_chars: unit, repeats: copies.max(repeats), sample });
            }
        }
        None
    }

    fn check_variety(&self) -> Option<LoopHit> {
        let window = self.cfg.window_words.max(1);
        if self.words.len() < window {
            return None;
        }
        let distinct: HashSet<&str> = self.words.iter().map(String::as_str).collect();
        let ratio = distinct.len() as f64 / self.words.len() as f64;
        if ratio >= self.cfg.distinct_ratio {
            return None;
        }
        let sample: String = self.words.iter().rev().take(24).rev().cloned().collect::<Vec<_>>().join(" ");
        Some(LoopHit { period_chars: 0, repeats: 0, sample })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> LoopGuardCfg {
        LoopGuardCfg { span_chars: 96, repeats: 3, distinct_ratio: 0.15, window_words: 512 }
    }

    fn run(text: &str) -> Option<LoopHit> {
        let mut d = LoopDetector::new(cfg());
        // Feed in token-sized pieces, like a stream.
        let chars: Vec<char> = text.chars().collect();
        for chunk in chars.chunks(4) {
            if let Some(hit) = d.feed(&chunk.iter().collect::<String>()) {
                return Some(hit);
            }
        }
        None
    }

    #[test]
    fn short_phrase_repeated_is_a_loop() {
        let text = "\"Hi\" is a greeting. ".repeat(30);
        let hit = run(&text).expect("loop");
        assert!(hit.period_chars >= 96);
        assert!(hit.sample.contains("greeting"));
    }

    #[test]
    fn long_paragraph_repeated_three_times_is_a_loop() {
        let para = "Purple blooms bloom in light (7). Wait, I need 5 for line 3. Let's try: soft petals open wide in the morning sun. ";
        assert!(run(&format!("Intro text first. {}", para.repeat(4))).is_some());
    }

    #[test]
    fn twice_is_not_enough() {
        let para = "Purple blooms bloom in light (7). Wait, I need 5 for line 3. Let's try: soft petals open wide in the morning sun. ";
        assert!(run(&format!("Intro text first. {}And then something else entirely.", para.repeat(2))).is_none());
    }

    #[test]
    fn normal_prose_and_code_are_not_loops() {
        let prose = "Orchids are a diverse family of flowering plants. They grow on every continent except Antarctica, \
            and many are epiphytes that cling to trees. Their flowers come in many shapes, from the slipper of \
            Paphiopedilum to the moth-like blooms of Phalaenopsis. Growers prize them for their long-lasting flowers.";
        assert!(run(prose).is_none());
        let code = "for i in range(10):\n    print(i)\nfor j in range(20):\n    print(j * 2)\n";
        assert!(run(code).is_none());
        // Markdown tables and separators repeat characters but carry content.
        let table = "| a | b |\n|---|---|\n| 1 | 2 |\n| 3 | 4 |\n| 5 | 6 |\n";
        assert!(run(table).is_none());
    }

    #[test]
    fn low_variety_words_are_a_loop() {
        let mut text = String::new();
        let words = ["yes", "no", "maybe", "so", "then"];
        for i in 0..700 {
            text.push_str(words[(i * 7 + i / 3) % words.len()]);
            text.push(' ');
        }
        let hit = run(&text).expect("low variety");
        assert!(hit.period_chars == 0 || hit.repeats >= 3);
    }
}
