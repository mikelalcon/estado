//! Just enough HTTP/1.1 for the API: one request per connection, a JSON or event-stream
//! response, `Connection: close`. Request heads are parsed with `httparse`.

use serde_json::Value;
use std::io::{self, Read, Write};

/// The request line and headers together, at most.
pub const MAX_HEAD: usize = 16 * 1024;
/// A request body, at most (a 16 KiB message, escaped).
pub const MAX_BODY: usize = 128 * 1024;

#[derive(Debug)]
pub struct Request {
    pub method: String,
    /// The path without the query.
    pub path: String,
    pub query: Vec<(String, String)>,
    /// From `Authorization: Bearer TOKEN`.
    pub token: Option<String>,
    pub body: Vec<u8>,
}

impl Request {
    pub fn param(&self, name: &str) -> Option<&str> {
        self.query
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }
}

#[derive(Debug)]
pub enum HttpError {
    /// 400, with what is wrong.
    Bad(String),
    /// 413
    TooLarge,
    /// The connection failed or closed: nothing to answer.
    Io(io::Error),
}

impl From<io::Error> for HttpError {
    fn from(e: io::Error) -> Self {
        HttpError::Io(e)
    }
}

/// A reader that fails once `until` has passed: the whole request must arrive in time,
/// not just each piece of it (a client sending a byte every few seconds would otherwise
/// hold a connection for hours).
pub struct Deadline<R> {
    inner: R,
    until: std::time::Instant,
}

impl<R> Deadline<R> {
    pub fn new(inner: R, until: std::time::Instant) -> Self {
        Deadline { inner, until }
    }
}

impl<R: Read> Read for Deadline<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if std::time::Instant::now() >= self.until {
            return Err(io::ErrorKind::TimedOut.into());
        }
        self.inner.read(buf)
    }
}

fn unhex(b: u8) -> Option<u8> {
    (b as char).to_digit(16).map(|d| d as u8)
}

/// Percent-decoding, `+` as a space.
pub fn decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < b.len() => match (unhex(b[i + 1]), unhex(b[i + 2])) {
                (Some(h), Some(l)) => {
                    out.push(h * 16 + l);
                    i += 2;
                }
                _ => out.push(b'%'),
            },
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn split_target(target: &str) -> (String, Vec<(String, String)>) {
    let (path, q) = target.split_once('?').unwrap_or((target, ""));
    let query = q
        .split('&')
        .filter(|p| !p.is_empty())
        .map(|p| {
            let (k, v) = p.split_once('=').unwrap_or((p, ""));
            (decode(k), decode(v))
        })
        .collect();
    (path.to_string(), query)
}

/// Read one request: the head (up to `MAX_HEAD`) and a `Content-Length` body (up to
/// `MAX_BODY`). Chunked bodies are refused.
pub fn read_request(r: &mut impl Read) -> Result<Request, HttpError> {
    let mut buf: Vec<u8> = Vec::with_capacity(1024);
    let mut chunk = [0u8; 4096];
    let (n, method, target, token, len) = loop {
        let mut headers = [httparse::EMPTY_HEADER; 48];
        let mut req = httparse::Request::new(&mut headers);
        match req.parse(&buf) {
            Ok(httparse::Status::Complete(n)) => {
                let mut token = None;
                let mut len = 0usize;
                for h in req.headers.iter() {
                    let v = String::from_utf8_lossy(h.value).trim().to_string();
                    if h.name.eq_ignore_ascii_case("authorization") {
                        let (scheme, t) = v.split_once(' ').unwrap_or((&v, ""));
                        if scheme.eq_ignore_ascii_case("bearer") {
                            token = Some(t.trim().to_string());
                        }
                    } else if h.name.eq_ignore_ascii_case("content-length") {
                        len = v
                            .parse()
                            .map_err(|_| HttpError::Bad("bad Content-Length".into()))?;
                    } else if h.name.eq_ignore_ascii_case("transfer-encoding") {
                        return Err(HttpError::Bad("send a Content-Length body".into()));
                    }
                }
                let method = req.method.unwrap_or("").to_string();
                let target = req.path.unwrap_or("").to_string();
                break (n, method, target, token, len);
            }
            Ok(httparse::Status::Partial) => {}
            Err(e) => return Err(HttpError::Bad(format!("bad request: {e}"))),
        }
        if buf.len() >= MAX_HEAD {
            return Err(HttpError::TooLarge);
        }
        let k = r.read(&mut chunk)?;
        if k == 0 {
            return Err(HttpError::Io(io::ErrorKind::UnexpectedEof.into()));
        }
        buf.extend_from_slice(&chunk[..k]);
    };
    if len > MAX_BODY {
        return Err(HttpError::TooLarge);
    }
    let mut body = buf.split_off(n);
    body.truncate(len);
    if body.len() < len {
        let have = body.len();
        body.resize(len, 0);
        r.read_exact(&mut body[have..])?;
    }
    let (path, query) = split_target(&target);
    Ok(Request {
        method,
        path,
        query,
        token,
        body,
    })
}

fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        404 => "Not Found",
        405 => "Method Not Allowed",
        409 => "Conflict",
        413 => "Content Too Large",
        500 => "Internal Server Error",
        503 => "Service Unavailable",
        _ => "",
    }
}

/// A whole JSON response.
pub fn write_json(w: &mut impl Write, status: u16, body: &Value) -> io::Result<()> {
    let text = body.to_string();
    let auth = if status == 401 {
        "WWW-Authenticate: Bearer\r\n"
    } else {
        ""
    };
    write!(
        w,
        "HTTP/1.1 {status} {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\
         Cache-Control: no-store\r\n{auth}Connection: close\r\n\r\n{text}",
        reason(status),
        text.len()
    )?;
    w.flush()
}

/// `{"error": msg}` with `status`.
pub fn write_error(w: &mut impl Write, status: u16, msg: &str) -> io::Result<()> {
    write_json(w, status, &serde_json::json!({ "error": msg }))
}

/// The head of an event stream; events follow until the connection closes.
pub fn write_stream_head(w: &mut impl Write) -> io::Result<()> {
    w.write_all(
        b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-store\r\n\
          Connection: close\r\n\r\n",
    )?;
    w.flush()
}

/// One server-sent event.
pub fn write_event(w: &mut impl Write, name: &str, data: &Value) -> io::Result<()> {
    write!(w, "event: {name}\ndata: {data}\n\n")?;
    w.flush()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req(raw: &str) -> Result<Request, HttpError> {
        read_request(&mut raw.as_bytes())
    }

    #[test]
    fn parses_a_request_with_bearer_and_query() {
        let r = req(
            "POST /v1/projects/ab/log?from=3&x=a%20b+c HTTP/1.1\r\nHost: h\r\n\
                     authorization: Bearer tok123\r\nContent-Length: 4\r\n\r\n{\"a\"",
        )
        .unwrap();
        assert_eq!(r.method, "POST");
        assert_eq!(r.path, "/v1/projects/ab/log");
        assert_eq!(r.param("from"), Some("3"));
        assert_eq!(r.param("x"), Some("a b c"));
        assert_eq!(r.token.as_deref(), Some("tok123"));
        assert_eq!(r.body, b"{\"a\"");
        let r = req("GET / HTTP/1.1\r\n\r\n").unwrap();
        assert_eq!((r.token, r.body.len()), (None, 0));
    }

    #[test]
    fn rejects_oversized_head_and_body_and_chunks() {
        let big = format!("GET / HTTP/1.1\r\nX: {}\r\n\r\n", "a".repeat(MAX_HEAD));
        assert!(matches!(req(&big), Err(HttpError::TooLarge)));
        let body = format!(
            "POST / HTTP/1.1\r\nContent-Length: {}\r\n\r\n",
            MAX_BODY + 1
        );
        assert!(matches!(req(&body), Err(HttpError::TooLarge)));
        let ch = "POST / HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n";
        assert!(matches!(req(ch), Err(HttpError::Bad(_))));
        assert!(matches!(req("NOT HTTP\r\n\r\n"), Err(HttpError::Bad(_))));
        // A body shorter than its length: the connection ended.
        let short = "POST / HTTP/1.1\r\nContent-Length: 9\r\n\r\nab";
        assert!(matches!(req(short), Err(HttpError::Io(_))));
    }

    #[test]
    fn a_request_must_arrive_before_its_deadline() {
        let past = std::time::Instant::now() - std::time::Duration::from_secs(1);
        let mut r = Deadline::new("GET / HTTP/1.1\r\n\r\n".as_bytes(), past);
        assert!(matches!(read_request(&mut r), Err(HttpError::Io(_))));
        let soon = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let mut r = Deadline::new("GET / HTTP/1.1\r\n\r\n".as_bytes(), soon);
        assert!(read_request(&mut r).is_ok());
    }

    #[test]
    fn percent_decodes_query() {
        assert_eq!(decode("a%2Fb%zz%4"), "a/b%zz%4");
        assert_eq!(decode("%E2%9C%93"), "✓");
    }

    #[test]
    fn writes_json_with_length() {
        let mut out = Vec::new();
        write_error(&mut out, 404, "no such project").unwrap();
        let s = String::from_utf8(out).unwrap();
        assert!(s.starts_with("HTTP/1.1 404 Not Found\r\n"), "{s}");
        assert!(
            s.ends_with("\r\n\r\n{\"error\":\"no such project\"}"),
            "{s}"
        );
        assert!(s.contains("Content-Length: 27\r\n"), "{s}");
    }
}
