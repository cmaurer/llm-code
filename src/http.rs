//! A very small HTTP/1.1 client. It connects only to the address it is given:
//! no proxies, no redirects. Waiting can be interrupted at any moment, and
//! dropping the response closes the connection, which makes Ollama stop.

use std::io::{self, ErrorKind, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

const POLL: Duration = Duration::from_millis(100);
const MAX_LINE: usize = 64 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq)]
pub struct Address {
    host: String,
    port: u16,
}

impl Address {
    pub fn parse(url: &str) -> Result<Self, String> {
        let bad = || format!("{url} is not a valid Ollama address. Example: http://localhost:11434");
        let rest = match url.trim().split_once("://") {
            Some(("http", rest)) => rest,
            Some(("https", _)) => return Err("https addresses are not supported. Use http://".into()),
            Some(_) => return Err(bad()),
            None => url.trim(),
        };
        let rest = rest.trim_end_matches('/');
        let (host, port) = match rest.rsplit_once(':') {
            Some((h, p)) if !p.ends_with(']') => (h, p.parse().map_err(|_| bad())?),
            _ => (rest, 11434),
        };
        let host = host.trim_start_matches('[').trim_end_matches(']');
        if host.is_empty() || host.contains(['/', '@', ' ', '\r', '\n']) {
            return Err(bad());
        }
        Ok(Self { host: host.into(), port })
    }
}

impl std::fmt::Display for Address {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        if self.host.contains(':') {
            write!(f, "http://[{}]:{}", self.host, self.port)
        } else {
            write!(f, "http://{}:{}", self.host, self.port)
        }
    }
}

pub struct Response {
    pub status: u16,
    wire: Wire,
    framing: Framing,
    decoded: Vec<u8>,
}

enum Framing {
    Chunked,
    Length(usize),
    UntilClose,
    Done,
}

/// Sends a request and reads the response headers. `idle` limits how long to
/// wait without receiving anything; `None` waits until interrupted.
pub fn send(
    address: &Address,
    method: &str,
    path: &str,
    body: &str,
    idle: Option<Duration>,
    interrupt: &'static AtomicBool,
) -> io::Result<Response> {
    let mut stream = connect(address)?;
    stream.set_nodelay(true)?;
    stream.set_read_timeout(Some(POLL))?;
    stream.set_write_timeout(Some(Duration::from_secs(30)))?;
    let host = address.to_string();
    let head = format!(
        "{method} {path} HTTP/1.1\r\nHost: {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        &host["http://".len()..],
        body.len()
    );
    stream.write_all(head.as_bytes())?;
    stream.write_all(body.as_bytes())?;

    let mut wire = Wire { stream, buffer: Vec::new(), idle, interrupt };
    let status_line = wire.line()?;
    let status = status_line.split(' ').nth(1).and_then(|s| s.parse().ok()).ok_or_else(|| invalid("bad status line"))?;
    let mut framing = Framing::UntilClose;
    loop {
        let line = wire.line()?.to_ascii_lowercase();
        if line.is_empty() {
            break;
        }
        match line.split_once(':').map(|(k, v)| (k, v.trim())) {
            Some(("transfer-encoding", v)) if v.contains("chunked") => framing = Framing::Chunked,
            Some(("content-length", v)) if !matches!(framing, Framing::Chunked) => {
                framing = Framing::Length(v.parse().map_err(|_| invalid("bad content length"))?);
            }
            _ => {}
        }
    }
    Ok(Response { status, wire, framing, decoded: Vec::new() })
}

fn connect(address: &Address) -> io::Result<TcpStream> {
    let mut last = io::Error::new(ErrorKind::NotFound, "address not found");
    let lookup = (address.host.as_str(), address.port)
        .to_socket_addrs()
        .map_err(|e| io::Error::new(ErrorKind::NotFound, e));
    for addr in lookup? {
        match TcpStream::connect_timeout(&addr, Duration::from_secs(5)) {
            Ok(stream) => return Ok(stream),
            Err(e) => last = e,
        }
    }
    Err(last)
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(ErrorKind::InvalidData, message)
}

impl Response {
    /// The next line of the body, or `None` at its end.
    pub fn line(&mut self) -> io::Result<Option<String>> {
        let mut searched = 0;
        loop {
            if let Some(i) = self.decoded[searched..].iter().position(|b| *b == b'\n') {
                let line: Vec<u8> = self.decoded.drain(..=searched + i).collect();
                return Ok(Some(String::from_utf8_lossy(&line[..line.len() - 1]).into_owned()));
            }
            searched = self.decoded.len();
            if searched > MAX_LINE {
                return Err(invalid("response too large"));
            }
            if !self.more()? {
                let rest = std::mem::take(&mut self.decoded);
                return Ok((!rest.is_empty()).then(|| String::from_utf8_lossy(&rest).into_owned()));
            }
        }
    }

    pub fn text(&mut self) -> io::Result<String> {
        while self.decoded.len() <= MAX_LINE && self.more()? {}
        Ok(String::from_utf8_lossy(&std::mem::take(&mut self.decoded)).into_owned())
    }

    /// Decodes some more of the body. False at its end.
    fn more(&mut self) -> io::Result<bool> {
        match self.framing {
            Framing::Done | Framing::Length(0) => return Ok(false),
            Framing::UntilClose => {
                if self.wire.buffer.is_empty() && !self.wire.fill()? {
                    self.framing = Framing::Done;
                    return Ok(false);
                }
                self.decoded.append(&mut self.wire.buffer);
            }
            Framing::Length(left) => {
                if self.wire.buffer.is_empty() && !self.wire.fill()? {
                    return Err(ErrorKind::UnexpectedEof.into());
                }
                let n = left.min(self.wire.buffer.len());
                self.decoded.extend(self.wire.buffer.drain(..n));
                self.framing = Framing::Length(left - n);
            }
            Framing::Chunked => {
                let line = self.wire.line()?;
                let size = line.split(';').next().unwrap_or("").trim();
                let size = usize::from_str_radix(size, 16).map_err(|_| invalid("bad chunk size"))?;
                if size > MAX_LINE {
                    return Err(invalid("response too large"));
                }
                if size == 0 {
                    self.framing = Framing::Done;
                    return Ok(false);
                }
                while self.wire.buffer.len() < size + 2 {
                    if !self.wire.fill()? {
                        return Err(ErrorKind::UnexpectedEof.into());
                    }
                }
                self.decoded.extend(self.wire.buffer.drain(..size));
                self.wire.buffer.drain(..2);
            }
        }
        Ok(true)
    }
}

struct Wire {
    stream: TcpStream,
    buffer: Vec<u8>,
    idle: Option<Duration>,
    interrupt: &'static AtomicBool,
}

impl Wire {
    /// Reads whatever arrives next. False when the connection has closed.
    fn fill(&mut self) -> io::Result<bool> {
        let start = Instant::now();
        let mut chunk = [0; 16 * 1024];
        loop {
            if self.interrupt.load(Ordering::Relaxed) {
                return Err(io::Error::other("interrupted by user"));
            }
            match self.stream.read(&mut chunk) {
                Ok(n) => {
                    self.buffer.extend_from_slice(&chunk[..n]);
                    return Ok(n > 0);
                }
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted) => {
                    if self.idle.is_some_and(|idle| start.elapsed() > idle) {
                        return Err(io::Error::new(ErrorKind::TimedOut, "no reply"));
                    }
                }
                Err(e) => return Err(e),
            }
        }
    }

    fn line(&mut self) -> io::Result<String> {
        loop {
            if let Some(i) = self.buffer.iter().position(|b| *b == b'\n') {
                let line: Vec<u8> = self.buffer.drain(..=i).collect();
                return Ok(String::from_utf8_lossy(&line).trim_end().to_string());
            }
            if self.buffer.len() > 64 * 1024 {
                return Err(invalid("header too long"));
            }
            if !self.fill()? {
                return Err(ErrorKind::UnexpectedEof.into());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses() {
        let show = |s: &str| Address::parse(s).map(|a| a.to_string());
        assert_eq!(show("http://localhost:11434/").unwrap(), "http://localhost:11434");
        assert_eq!(show("127.0.0.1").unwrap(), "http://127.0.0.1:11434");
        assert_eq!(show("http://[::1]:99").unwrap(), "http://[::1]:99");
        assert_eq!(show("http://[::1]").unwrap(), "http://[::1]:11434");
        for bad in ["https://x", "ftp://x", "", "http://", "http://x:y", "http://x/y", "http://a@b"] {
            assert!(show(bad).is_err(), "{bad}");
        }
    }
}
