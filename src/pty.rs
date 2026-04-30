//! Runs a program in a terminal of its own (a pty), for [`crate::shell`].

use std::fs::File;
use std::io;
use std::process::{Child, Command};

pub(crate) struct Pty {
    /// Our end: what the program prints is read here, what is typed written.
    pub(crate) file: File,
    child: Child,
}

impl Pty {
    pub(crate) fn id(&self) -> u32 {
        self.child.id()
    }
}

#[cfg(unix)]
mod sys {
    use super::*;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
    use std::os::unix::process::CommandExt;
    use std::process::Stdio;
    use std::time::{Duration, Instant};

    /// How long a program gets to end by itself when its terminal closes.
    const GRACE: Duration = Duration::from_millis(500);

    fn check(result: libc::c_int) -> io::Result<libc::c_int> {
        if result < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(result)
    }

    fn size(rows: usize, cols: usize) -> libc::winsize {
        let n = |n: usize| n.min(u16::MAX as usize) as u16;
        libc::winsize {
            ws_row: n(rows),
            ws_col: n(cols),
            ws_xpixel: 0,
            ws_ypixel: 0,
        }
    }

    /// Keeps a file from being passed on to other programs mmte starts.
    fn private(fd: RawFd) -> io::Result<()> {
        // SAFETY: changes a flag of a file that is open.
        check(unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) }).map(drop)
    }

    /// Lets Backspace take back whole characters in programs that leave line
    /// editing to the terminal.
    fn set_utf8(fd: RawFd) {
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        // SAFETY: `t` is filled in by tcgetattr before it is read.
        unsafe {
            let mut t: libc::termios = std::mem::zeroed();
            if libc::tcgetattr(fd, &mut t) == 0 {
                t.c_iflag |= libc::IUTF8;
                libc::tcsetattr(fd, libc::TCSANOW, &t);
            }
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        let _ = fd;
    }

    impl Pty {
        pub(crate) fn spawn(mut cmd: Command, rows: usize, cols: usize) -> io::Result<Pty> {
            let (mut ours, mut theirs) = (-1, -1);
            let mut ws = size(rows, cols);
            // SAFETY: the pointers are to live values, or null for the defaults.
            let (ours, theirs) = unsafe {
                check(libc::openpty(
                    &mut ours,
                    &mut theirs,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    &mut ws,
                ))?;
                (OwnedFd::from_raw_fd(ours), OwnedFd::from_raw_fd(theirs))
            };
            private(ours.as_raw_fd())?;
            private(theirs.as_raw_fd())?;
            set_utf8(theirs.as_raw_fd());
            cmd.stdin(Stdio::from(theirs.try_clone()?))
                .stdout(Stdio::from(theirs.try_clone()?))
                .stderr(Stdio::from(theirs));
            // SAFETY: only system calls that are allowed between fork and exec.
            unsafe {
                cmd.pre_exec(|| {
                    check(libc::setsid())?;
                    // A mmte started in the background ignores these, and the
                    // program would too.
                    for signal in [libc::SIGINT, libc::SIGQUIT] {
                        libc::signal(signal, libc::SIG_DFL);
                    }
                    // The pty is this session's terminal: Ctrl-C and closing it
                    // reach the programs in it.
                    check(libc::ioctl(0, libc::TIOCSCTTY as _, 0)).map(drop)
                });
            }
            let child = cmd.spawn()?;
            // `cmd` goes here, and with it our copies of the program's end;
            // reading would never finish otherwise.
            Ok(Pty {
                file: ours.into(),
                child,
            })
        }

        pub(crate) fn resize(&self, rows: usize, cols: usize) {
            let ws = size(rows, cols);
            // SAFETY: reads `ws`, which lives through the call.
            unsafe { libc::ioctl(self.file.as_raw_fd(), libc::TIOCSWINSZ as _, &ws) };
        }

        /// The status it ended with, once it has.
        pub(crate) fn ended(&mut self) -> Option<i32> {
            let status = self.child.try_wait().ok()??;
            Some(status.code().unwrap_or(-1))
        }

        /// Another program than the shell itself has the terminal: a shell waiting
        /// for a command has it back.
        pub(crate) fn busy(&self) -> bool {
            // SAFETY: only asks about a file that is open.
            let front = unsafe { libc::tcgetpgrp(self.file.as_raw_fd()) };
            front > 0 && front != self.child.id() as libc::pid_t
        }

        /// Tells the program its terminal is gone, as closing a window does, and
        /// ends it if it doesn't go.
        pub(crate) fn hang_up(&mut self) {
            if self.ended().is_some() {
                return;
            }
            let shell = self.child.id() as libc::pid_t;
            // SAFETY: signals the child, which hasn't been waited for, and the
            // programs that have its terminal now.
            unsafe {
                let front = libc::tcgetpgrp(self.file.as_raw_fd());
                if front > 1 && front != shell {
                    libc::killpg(front, libc::SIGHUP);
                }
                libc::killpg(shell, libc::SIGHUP);
            }
            if !self.ends_within(GRACE) {
                let _ = self.child.kill();
                // Never for good: mmte may be quitting.
                self.ends_within(GRACE);
            }
        }

        fn ends_within(&mut self, limit: Duration) -> bool {
            let start = Instant::now();
            while start.elapsed() < limit {
                if self.ended().is_some() {
                    return true;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            false
        }
    }
}

#[cfg(not(unix))]
impl Pty {
    pub(crate) fn spawn(_: Command, _: usize, _: usize) -> io::Result<Pty> {
        Err(io::Error::other("needs macOS or Linux"))
    }

    pub(crate) fn resize(&self, _: usize, _: usize) {}

    pub(crate) fn ended(&mut self) -> Option<i32> {
        self.child.try_wait().ok()??.code()
    }

    pub(crate) fn busy(&self) -> bool {
        false
    }

    pub(crate) fn hang_up(&mut self) {
        let _ = self.child.kill();
    }
}
