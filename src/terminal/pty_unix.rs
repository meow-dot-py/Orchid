//! A shell in a pseudoterminal, leading a session of its own (spec 05 §21).

use super::Launch;
use std::fs::File;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::Duration;

/// What a closed terminal may take to end on its own.
const HANG_UP: Duration = Duration::from_millis(500);

pub fn windows_build() -> Option<u32> {
    None
}

pub struct Pty {
    master: OwnedFd,
    pid: i32,
    child: Mutex<Option<std::process::Child>>,
}

fn check(r: i32) -> io::Result<i32> {
    if r < 0 { Err(io::Error::last_os_error()) } else { Ok(r) }
}

fn size(cols: u16, rows: u16) -> libc::winsize {
    libc::winsize { ws_col: cols.max(1), ws_row: rows.max(1), ws_xpixel: 0, ws_ypixel: 0 }
}

impl Pty {
    /// The shell, what it prints, and what is typed into it.
    pub fn open(l: &Launch) -> io::Result<(Self, File, File)> {
        let (mut master, mut slave) = (-1, -1);
        let size = size(l.cols, l.rows);
        // SAFETY: both ends are ours from here on.
        let (master, slave) = unsafe {
            // macOS wants it as `*mut`, and changes nothing either.
            check(libc::openpty(&mut master, &mut slave, std::ptr::null_mut(), std::ptr::null_mut(), (&raw const size).cast_mut()))?;
            (OwnedFd::from_raw_fd(master), OwnedFd::from_raw_fd(slave))
        };
        // No program started meanwhile, by another thread, keeps them open.
        for fd in [&master, &slave] {
            // SAFETY: they are open.
            unsafe { check(libc::fcntl(fd.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC))? };
        }
        let mut cmd = Command::new(&l.program);
        cmd.args(&l.args).current_dir(&l.folder).envs(l.env.iter().map(|(k, v)| (k, v)));
        cmd.stdin(Stdio::from(slave.try_clone()?)).stdout(Stdio::from(slave.try_clone()?)).stderr(Stdio::from(slave));
        // SAFETY: only calls that are allowed between fork and exec.
        unsafe {
            cmd.pre_exec(|| {
                check(libc::setsid())?;
                check(libc::ioctl(0, libc::TIOCSCTTY as _, 0))?;
                Ok(())
            });
        }
        let child = cmd.spawn()?;
        let (output, input) = (File::from(master.try_clone()?), File::from(master.try_clone()?));
        Ok((Self { master, pid: child.id() as i32, child: Mutex::new(Some(child)) }, output, input))
    }

    pub fn resize(&self, cols: u16, rows: u16) {
        // SAFETY: the terminal is open as long as `self` is there.
        unsafe { libc::ioctl(self.master.as_raw_fd(), libc::TIOCSWINSZ as _, &size(cols, rows)) };
    }

    /// Until the shell has ended: its exit code.
    pub fn wait(&self) -> Option<i32> {
        let mut child = self.child.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take()?;
        child.wait().ok()?.code()
    }

    fn in_front(&self) -> i32 {
        // SAFETY: as above.
        unsafe { libc::tcgetpgrp(self.master.as_raw_fd()) }
    }

    /// End everything in it. What was printed can still be read to its end.
    pub fn close(&self) {
        let groups = [self.in_front(), self.pid];
        // Whether there was one to send it to.
        let all = |signal| {
            // SAFETY: groups of this terminal's session.
            groups.iter().filter(|g| **g > 1).filter(|g| unsafe { libc::killpg(**g, signal) } == 0).count() > 0
        };
        // A shell passes this on to its jobs.
        if !all(libc::SIGHUP) {
            return;
        }
        all(libc::SIGCONT);
        std::thread::sleep(HANG_UP);
        all(libc::SIGKILL);
    }

    /// Whether something besides the shell runs in front.
    pub fn busy(&self) -> bool {
        let front = self.in_front();
        front > 0 && front != self.pid
    }
}
