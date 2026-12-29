//! Running a shell command with a time limit and bounded output.

use std::io::Read;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant};

use crate::text::HeadTail;

#[derive(Debug, PartialEq)]
pub enum End {
    Exit(i32),
    Signal(i32),
    TimedOut,
    Interrupted,
}

pub struct Outcome {
    pub end: End,
    pub output: String,
}

/// Runs `command` in `dir`. Everything it started is stopped when it ends.
pub fn run(
    command: &str,
    dir: &Path,
    timeout: Duration,
    cap: usize,
    interrupt: &AtomicBool,
) -> std::io::Result<Outcome> {
    let (mut reader, writer) = std::io::pipe()?;
    let mut child = Command::new("/bin/sh")
        .arg("-c")
        .arg(command)
        .current_dir(dir)
        .env("NO_COLOR", "1")
        .env("TERM", "dumb")
        .env("PAGER", "cat")
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .stdout(writer.try_clone()?)
        .stderr(writer)
        .process_group(0)
        .spawn()?;

    // Bounded, so a flood of output slows the command instead of filling memory.
    let (tx, rx) = mpsc::sync_channel::<Vec<u8>>(16);
    std::thread::spawn(move || {
        let mut chunk = [0; 8192];
        while let Ok(n @ 1..) = reader.read(&mut chunk) {
            if tx.send(chunk[..n].to_vec()).is_err() {
                break;
            }
        }
    });

    let group = -(child.id() as i32);
    let kill = || {
        // SAFETY: a plain system call; the group was created for this child.
        unsafe { libc::kill(group, libc::SIGKILL) };
    };
    let start = Instant::now();
    let mut output = HeadTail::new(cap);
    let mut open = true;
    let end = loop {
        if open {
            match rx.recv_timeout(Duration::from_millis(20)) {
                Ok(bytes) => output.push(&bytes),
                Err(RecvTimeoutError::Disconnected) => open = false,
                Err(RecvTimeoutError::Timeout) => {}
            }
        } else {
            std::thread::sleep(Duration::from_millis(10));
        }
        if let Some(status) = child.try_wait()? {
            break match status.code() {
                Some(code) => End::Exit(code),
                None => End::Signal(status.signal().unwrap_or(0)),
            };
        }
        let stop = if interrupt.load(Ordering::Relaxed) {
            End::Interrupted
        } else if start.elapsed() >= timeout {
            End::TimedOut
        } else {
            continue;
        };
        kill();
        child.wait()?;
        break stop;
    };
    kill(); // anything left in the background
    let drain = Instant::now();
    while drain.elapsed() < Duration::from_secs(1) {
        match rx.recv_timeout(Duration::from_millis(200)) {
            Ok(bytes) => output.push(&bytes),
            Err(_) => break,
        }
    }
    Ok(Outcome { end, output: output.finish() })
}

#[cfg(test)]
mod tests {
    use super::*;

    static NEVER: AtomicBool = AtomicBool::new(false);

    fn sh(command: &str, ms: u64) -> (Outcome, Duration) {
        let start = Instant::now();
        let out = run(command, Path::new("/"), Duration::from_millis(ms), 1000, &NEVER).unwrap();
        (out, start.elapsed())
    }

    #[test]
    fn reports_output_and_exit_code() {
        let (o, _) = sh("echo out; echo err >&2; exit 3", 5000);
        assert_eq!((o.end, o.output.as_str()), (End::Exit(3), "out\nerr\n"));
        assert_eq!(sh("cat", 5000).0.end, End::Exit(0)); // no input to wait for
        assert_eq!(sh("kill -9 $$", 5000).0.end, End::Signal(9));
    }

    #[test]
    fn timeout_stops_children_too() {
        let dir = tempfile::tempdir().unwrap();
        let flag = dir.path().join("flag");
        let (o, t) = sh(&format!("echo hi; (sleep 1; touch '{}') & wait", flag.display()), 200);
        assert_eq!((o.end, o.output.as_str()), (End::TimedOut, "hi\n"));
        assert!(t < Duration::from_millis(900), "{t:?}");
        std::thread::sleep(Duration::from_millis(1100));
        assert!(!flag.exists());
    }

    #[test]
    fn background_process_does_not_hang() {
        let (o, t) = sh("sleep 30 & echo started", 20_000);
        assert_eq!((o.end, o.output.as_str()), (End::Exit(0), "started\n"));
        assert!(t < Duration::from_secs(3), "{t:?}");
    }

    #[test]
    fn floods_are_shortened() {
        let (o, _) = sh("echo first; yes | head -n 2000000; echo last", 30_000);
        assert!(o.output.len() < 1200 && o.output.starts_with("first") && o.output.ends_with("last\n"));
    }

    #[test]
    fn can_be_interrupted() {
        static STOP: AtomicBool = AtomicBool::new(false);
        std::thread::spawn(|| {
            std::thread::sleep(Duration::from_millis(200));
            STOP.store(true, Ordering::Relaxed);
        });
        let start = Instant::now();
        let o = run("sleep 30", Path::new("/"), Duration::from_secs(30), 1000, &STOP).unwrap();
        assert_eq!(o.end, End::Interrupted);
        assert!(start.elapsed() < Duration::from_secs(3));
    }
}
