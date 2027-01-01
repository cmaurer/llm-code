//! Text piped into the app, as in `git diff | llm-code -p "review this"`.

use std::io::{self, IsTerminal, Read};
use std::sync::atomic::{AtomicBool, Ordering};

use crate::text::HeadTail;

pub fn is_piped() -> bool {
    !io::stdin().is_terminal()
}

/// Reads all piped text, keeping the start and end if it is over `cap` bytes.
/// Returns whether it was shortened. None if the user stopped it. Calls `slow`
/// once if nothing has come for a while, as the other program may never finish.
pub fn read(cap: usize, interrupt: &AtomicBool, slow: impl FnOnce()) -> io::Result<Option<(String, bool)>> {
    let mut input = io::stdin().lock();
    let mut text = HeadTail::new(cap);
    let mut total = 0;
    let mut quiet = 0;
    let mut slow = Some(slow);
    let mut buffer = vec![0; 64 * 1024];
    loop {
        // Wait in short steps, because reading would not notice Ctrl-C.
        let mut fd = libc::pollfd { fd: 0, events: libc::POLLIN, revents: 0 };
        // SAFETY: `fd` is one valid pollfd for the length of the call.
        let ready = unsafe { libc::poll(&mut fd, 1, 100) };
        if interrupt.load(Ordering::Relaxed) {
            return Ok(None);
        }
        if ready <= 0 {
            quiet += 1;
            if quiet == 30
                && total == 0
                && let Some(slow) = slow.take()
            {
                slow();
            }
            continue;
        }
        match input.read(&mut buffer) {
            Ok(0) => return Ok(Some((text.finish().trim().to_string(), total > cap))),
            Ok(n) => {
                total += n;
                text.push(&buffer[..n]);
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
}
