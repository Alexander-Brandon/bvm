//! What the terminal can do, asked once at startup.
//!
//! All the questions go out in one write, with DA1 last: every terminal answers
//! that one, so its reply means any other reply is already in.

/// The kitty graphics query, synchronized output (mode 2026), the cell size in
/// pixels, the kitty keyboard protocol, and DA1.
#[cfg(unix)]
const QUERIES: &[u8] = b"\x1b_Gi=31,s=1,v=1,a=q,t=d,f=24;AAAA\x1b\\\x1b[?2026$p\x1b[16t\x1b[?u\x1b[c";

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Caps {
    /// The kitty graphics protocol.
    pub kgp: bool,
    /// Synchronized output: a frame can be held back until it is complete.
    pub sync: bool,
    /// The kitty keyboard protocol, which can report Cmd with a key.
    pub keyboard: bool,
    /// Width and height of a cell in pixels.
    pub cell_px: Option<(u16, u16)>,
    /// DA1 was answered. When it wasn't, replies may still arrive later.
    pub answered: bool,
}

/// Reads the replies in `bytes`, skipping anything else (keys typed meanwhile).
pub fn parse(bytes: &[u8]) -> Caps {
    let mut caps = Caps::default();
    let mut rest = bytes;
    while let Some(esc) = rest.iter().position(|&b| b == 0x1b) {
        rest = &rest[esc + 1..];
        if let Some(body) = rest.strip_prefix(b"_G") {
            let Some(end) = body.windows(2).position(|w| w == b"\x1b\\") else {
                continue;
            };
            caps.kgp |= &body[..end] == b"i=31;OK";
            rest = &body[end + 2..];
        } else if let Some(body) = rest.strip_prefix(b"[") {
            // Parameter and intermediate bytes, then one final byte.
            let Some(end) = body.iter().position(|b| !(0x20..=0x3f).contains(b)) else {
                break;
            };
            let params = std::str::from_utf8(&body[..end]).unwrap_or("");
            match body[end] {
                b'c' if params.starts_with('?') => caps.answered = true,
                // 1 is on and 2 is off; 0 is unknown, 3 and 4 can't be changed.
                b'y' => caps.sync |= matches!(params, "?2026;1$" | "?2026;2$"),
                b'u' => caps.keyboard |= params.starts_with('?'),
                b't' => caps.cell_px = cell_size(params).or(caps.cell_px),
                _ => {}
            }
            // The byte that ended it stays when it starts another sequence.
            rest = &body[end..];
        }
    }
    caps
}

/// `6;height;width`, as (width, height).
fn cell_size(params: &str) -> Option<(u16, u16)> {
    let (h, w) = params.strip_prefix("6;")?.split_once(';')?;
    let (w, h) = (w.parse().ok()?, h.parse().ok()?);
    (w > 0 && h > 0).then_some((w, h))
}

/// Asks the terminal, waiting at most 200 ms. Needs raw mode, and nothing else
/// may be reading stdin. A terminal that doesn't know a query may print it, so
/// clear the screen afterwards.
#[cfg(unix)]
pub fn probe() -> Caps {
    use std::io::{IsTerminal, Write, stdin, stdout};
    use std::time::{Duration, Instant};

    if !stdin().is_terminal() || !stdout().is_terminal() {
        return Caps::default();
    }
    let mut out = stdout();
    if out.write_all(QUERIES).and_then(|()| out.flush()).is_err() {
        return Caps::default();
    }
    let deadline = Instant::now() + Duration::from_millis(200);
    let mut got = Vec::new();
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        let mut fd = libc::pollfd {
            fd: libc::STDIN_FILENO,
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: `fd` is one valid pollfd for the length of the call.
        match unsafe { libc::poll(&mut fd, 1, left.as_millis() as libc::c_int + 1) } {
            0 => break,
            n if n < 0 => {
                if interrupted() {
                    continue;
                }
                break;
            }
            _ => {}
        }
        // One byte at a time, so keys typed after the last reply stay unread
        // for crossterm. Not `io::stdin()`, whose buffer would take them.
        let mut byte = 0u8;
        // SAFETY: reads at most one byte into `byte`.
        match unsafe { libc::read(libc::STDIN_FILENO, (&raw mut byte).cast(), 1) } {
            1 => got.push(byte),
            n if n < 0 && interrupted() => continue,
            _ => break,
        }
        if byte == b'c' && parse(&got).answered {
            break;
        }
    }
    parse(&got)
}

#[cfg(unix)]
fn interrupted() -> bool {
    std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted
}

#[cfg(not(unix))]
pub fn probe() -> Caps {
    Caps::default()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// From a terminal that ignores the graphics, 2026 and keyboard queries.
    const SOME: &[u8] = b"\x1b[6;30;15t\x1b[?1;2c";
    /// Written from the protocol documents, not recorded.
    const ALL: &[u8] = b"\x1b_Gi=31;OK\x1b\\\x1b[?2026;2$y\x1b[6;20;10t\x1b[?0u\x1b[?62;c";

    #[test]
    fn replies() {
        let all = Caps {
            kgp: true,
            sync: true,
            keyboard: true,
            cell_px: Some((10, 20)),
            answered: true,
        };
        assert_eq!(parse(ALL), all);
        assert_eq!(
            parse(SOME),
            Caps {
                cell_px: Some((15, 30)),
                answered: true,
                ..Caps::default()
            }
        );
        // Only DA1.
        assert_eq!(
            parse(b"\x1b[?1;2c"),
            Caps {
                answered: true,
                ..Caps::default()
            }
        );
        assert_eq!(parse(b""), Caps::default());
    }

    #[test]
    fn refusals() {
        assert!(!parse(b"\x1b_Gi=31;ENOTSUPPORTED:no\x1b\\").kgp);
        for mode in ["0", "3", "4"] {
            assert!(!parse(format!("\x1b[?2026;{mode}$y").as_bytes()).sync);
        }
        assert_eq!(parse(b"\x1b[6;0;0t").cell_px, None);
        assert_eq!(parse(b"\x1b[6;99999;1t").cell_px, None);
    }

    #[test]
    fn typed_keys_and_cut_off_replies() {
        // Keys before, between and after the replies: `c`, Esc, an arrow.
        let mixed = b"c\x1b\x1b_Gi=31;OK\x1b\\jj\x1b[A\x1b[?2026;2$y\x1b\x1b[6;20;10t\x1b[?0u\x1b[?62;cx";
        assert_eq!(parse(mixed), parse(ALL));
        // No prefix panics or counts as finished.
        for n in 0..ALL.len() {
            assert!(!parse(&ALL[..n]).answered, "{n}");
        }
    }
}
