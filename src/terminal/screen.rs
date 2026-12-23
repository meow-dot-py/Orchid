//! What a terminal printed and nobody has thrown away yet (spec 05 §21), and
//! how far the page that shows it is.

use std::collections::VecDeque;

/// The shell waits when the page is this far behind.
const BEHIND: u64 = 512 * 1024;
/// What it may print past that after a key: `Ctrl+C` has to reach the program
/// also while nobody reads.
const AFTER_A_KEY: u64 = 256 * 1024;
/// One frame.
const FRAME: usize = 64 * 1024;
/// Into and out of the screen that full-screen programs draw on.
const FULL_SCREEN: [(&[u8], bool); 2] = [(b"\x1b[?1049h", true), (b"\x1b[?1049l", false)];

pub struct Screen {
    kept: VecDeque<u8>,
    /// Position of the first byte kept, counted from the beginning.
    start: u64,
    cap: usize,
    /// The page connected now. 0: none.
    page: u64,
    pages: u64,
    /// Up to where that page was sent, and what of it it hasn't taken in.
    sent: u64,
    unseen: u64,
    /// The page has got nothing yet.
    begins: bool,
    /// Up to where the replay goes, until the page was told.
    replay: Option<u64>,
    /// Read on to here, however far the page is.
    free: u64,
    /// Where the full-screen program now shown began.
    full: Option<u64>,
    tail: Vec<u8>,
}

#[derive(Debug, PartialEq)]
pub enum Next {
    Output(Vec<u8>),
    Replayed,
    Nothing,
    /// Another page shows it now.
    TakenOver,
}

impl Screen {
    pub fn new(cap: usize) -> Self {
        Self { kept: VecDeque::new(), start: 0, cap: cap.max(1), page: 0, pages: 0, sent: 0, unseen: 0, begins: false, replay: None, free: 0, full: None, tail: Vec::new() }
    }

    fn end(&self) -> u64 {
        self.start + self.kept.len() as u64
    }

    pub fn push(&mut self, bytes: &[u8]) {
        self.watch(bytes);
        self.kept.extend(bytes);
        let over = self.kept.len().saturating_sub(self.cap);
        self.kept.drain(..over);
        self.start += over as u64;
    }

    /// Notice a full-screen program, also when its code comes in two pieces.
    fn watch(&mut self, bytes: &[u8]) {
        let from = self.end() - self.tail.len() as u64;
        self.tail.extend_from_slice(bytes);
        let mut last = None;
        for (code, on) in FULL_SCREEN {
            if let Some(i) = self.tail.windows(code.len()).rposition(|w| w == code) {
                if last.is_none_or(|(at, _)| i > at) {
                    last = Some((i, on));
                }
            }
        }
        if let Some((i, on)) = last {
            self.full = on.then_some(from + i as u64);
        }
        let keep = self.tail.len().saturating_sub(FULL_SCREEN[0].0.len() - 1);
        self.tail.drain(..keep);
    }

    /// The reader should wait: the page is too far behind.
    pub fn wait(&self) -> bool {
        self.page != 0 && self.end() > self.free && self.end() - self.sent.max(self.start) + self.unseen > BEHIND.min(self.cap as u64)
    }

    pub fn typed(&mut self) {
        self.free = self.end() + AFTER_A_KEY;
    }

    pub fn seen(&mut self, page: u64, bytes: u64) {
        if page == self.page {
            self.unseen = self.unseen.saturating_sub(bytes);
        }
    }

    pub fn attach(&mut self) -> u64 {
        self.pages += 1;
        self.page = self.pages;
        // Nobody saw the first page's part before: what it asks (Windows'
        // console does, at the start) is for that page to answer.
        let seen_before = if self.pages == 1 { self.start } else { self.end() };
        (self.sent, self.unseen, self.begins, self.replay) = (self.start, 0, true, Some(seen_before));
        self.page
    }

    pub fn detach(&mut self, page: u64) {
        if page == self.page {
            self.page = 0;
        }
    }

    pub fn full_screen(&self) -> bool {
        self.full.is_some()
    }

    /// Where reading can start after a cut: at a line, or at least at a code.
    fn clean_start(&self) -> u64 {
        if self.start == 0 {
            return 0;
        }
        let at = self.kept.iter().position(|b| *b == b'\n').map(|i| i + 1).or_else(|| self.kept.iter().position(|b| *b == 0x1b));
        self.start + at.unwrap_or(0) as u64
    }

    pub fn next(&mut self, page: u64) -> Next {
        if page != self.page {
            return Next::TakenOver;
        }
        let mut out = Vec::new();
        // The beginning, or what came after a page that fell too far behind.
        if std::mem::take(&mut self.begins) || self.sent < self.start {
            self.sent = self.clean_start();
            if self.full.is_some_and(|at| at < self.sent) {
                out.extend_from_slice(FULL_SCREEN[0].0);
            }
        }
        let until = self.replay.map_or(self.end(), |r| r.max(self.sent));
        let from = (self.sent - self.start) as usize;
        let n = ((until - self.sent) as usize).min(FRAME);
        out.extend(self.kept.range(from..from + n));
        self.sent += n as u64;
        self.unseen += out.len() as u64;
        if !out.is_empty() {
            return Next::Output(out);
        }
        match self.replay.take() {
            Some(_) => Next::Replayed,
            None => Next::Nothing,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all(s: &mut Screen, page: u64) -> String {
        let mut out = Vec::new();
        loop {
            match s.next(page) {
                Next::Output(o) => out.extend(o),
                Next::Replayed => out.extend(b"<R>"),
                _ => return String::from_utf8(out).unwrap(),
            }
        }
    }

    #[test]
    fn a_page_gets_what_was_kept_then_what_comes() {
        let mut s = Screen::new(20);
        s.push(b"one\r\n");
        let a = s.attach();
        assert_eq!(all(&mut s, a), "<R>one\r\n");
        let a = s.attach();
        s.push(b"two");
        assert_eq!(all(&mut s, a), "one\r\n<R>two");
        s.push(b" three\r\nfour five six");
        let b = s.attach();
        assert_eq!((s.next(a), all(&mut s, b)), (Next::TakenOver, "four five six<R>".into()));
        s.detach(a);
        s.push(b"!");
        assert_eq!(all(&mut s, b), "!");
    }

    #[test]
    fn a_page_that_does_not_read_stops_the_shell_until_it_does_or_a_key_comes() {
        let mut s = Screen::new(1 << 20);
        let chunk = vec![b'y'; 64 * 1024];
        let flood = |s: &mut Screen| {
            let mut n = 0;
            while n < 1000 && !s.wait() {
                s.push(&chunk);
                n += 1;
            }
            n
        };
        assert_eq!(flood(&mut s), 1000);
        let p = s.attach();
        while s.next(p) != Next::Nothing {}
        // It was sent more than it says it took in.
        assert_eq!(flood(&mut s), 0);
        s.seen(p, 1 << 20);
        assert_eq!(flood(&mut s), 9);
        s.typed();
        assert_eq!(flood(&mut s), 5);
        s.detach(p);
        assert!(!s.wait());
    }

    #[test]
    fn a_full_screen_program_comes_back_on_its_own_screen() {
        let mut s = Screen::new(16);
        s.push(b"$ vim\r\n\x1b[?10");
        s.push(b"49h");
        assert!(s.full_screen());
        s.push(b"0123456789\n012345678901");
        s.attach();
        let p = s.attach();
        assert_eq!(all(&mut s, p), "\x1b[?1049h012345678901<R>");
        // Also for the first page, with no line's beginning to start at.
        let mut f = Screen::new(4);
        f.push(b"\x1b[?1049h0123456789");
        let p = f.attach();
        assert_eq!(all(&mut f, p), "\x1b[?1049h<R>6789");
        s.push(b"\x1b[?1049l$ ");
        let p = s.attach();
        assert!(!s.full_screen() && !all(&mut s, p).starts_with("\x1b[?1049h"));
    }
}
