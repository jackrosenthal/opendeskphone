//! HTTP/1.1 framing over a HAL `TcpStream`: persistent connections,
//! request bodies by `Content-Length` or chunked transfer coding, and
//! responses by `Content-Length` or chunked.

use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::fmt::Write as _;

use embassy_time::{Duration, with_timeout};
use opendeskphone_platform::{NetError, TcpStream};

const HEADER_LIMIT: usize = 4096;
const MAX_HEADERS: usize = 32;
const READ_TIMEOUT: Duration = Duration::from_secs(20);
/// How long a kept-alive connection waits for its next request.
const IDLE_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug)]
pub enum Error {
    Net,
    Timeout,
    /// The request is malformed; answered with 400.
    Bad,
    /// The headers or body exceed the limits; answered with 413.
    TooLarge,
}

impl From<NetError> for Error {
    fn from(_: NetError) -> Self {
        Error::Net
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Method {
    Get,
    Head,
    Post,
    Other,
}

#[derive(Default)]
pub struct Headers {
    pub host: String,
    pub origin: Option<String>,
    pub cookie: Option<String>,
    pub csrf: Option<String>,
    pub content_type: String,
    pub accept: Option<String>,
    pub accept_encoding: String,
    pub if_none_match: Option<String>,
}

pub struct Request {
    pub method: Method,
    pub path: String,
    /// The query string after `?`, without the `?`.
    pub query: Option<String>,
    pub headers: Headers,
    /// The client asked to close the connection after this request.
    pub close: bool,
    framing: Framing,
}

impl Request {
    /// Whether `Accept-Encoding` names `encoding` with a nonzero quality.
    pub fn accepts(&self, encoding: &str) -> bool {
        self.headers.accept_encoding.split(',').any(|part| {
            let mut it = part.trim().split(';');
            let name = it.next().unwrap_or("").trim();
            let refused = it.any(|p| matches!(p.trim(), "q=0" | "q=0.0" | "q=0.00" | "q=0.000"));
            name.eq_ignore_ascii_case(encoding) && !refused
        })
    }

    /// A browser sends `Origin` on every cross-origin POST; when present it
    /// must name the host the request was sent to.
    pub fn same_origin(&self) -> bool {
        let Some(origin) = &self.headers.origin else {
            return true;
        };
        let host = origin.split_once("://").map_or(origin.as_str(), |(_, h)| h);
        host.eq_ignore_ascii_case(&self.headers.host)
    }

    fn body_done(&self) -> bool {
        matches!(self.framing, Framing::Done | Framing::Length(0))
    }
}

#[derive(Clone, Copy, Debug)]
enum Framing {
    Length(u64),
    ChunkSize,
    ChunkData(u64),
    ChunkEnd,
    Trailers,
    Done,
}

/// A connection with its read buffer.  Bytes past a request head stay in
/// the buffer as the start of its body, or as the next request.
pub struct Conn<'a, S: TcpStream> {
    stream: &'a mut S,
    buf: alloc::boxed::Box<[u8; HEADER_LIMIT]>,
    start: usize,
    end: usize,
}

pub struct Response<'a> {
    pub status: u16,
    pub content_type: Option<&'static str>,
    pub headers: Vec<(&'static str, String)>,
    pub body: &'a [u8],
}

impl<'a> Response<'a> {
    pub fn new(status: u16, content_type: &'static str, body: &'a [u8]) -> Self {
        Response {
            status,
            content_type: Some(content_type),
            headers: Vec::new(),
            body,
        }
    }

    pub fn header(mut self, name: &'static str, value: impl Into<String>) -> Self {
        self.headers.push((name, value.into()));
        self
    }
}

impl<'a, S: TcpStream> Conn<'a, S> {
    pub fn new(stream: &'a mut S) -> Self {
        Self {
            stream,
            buf: alloc::boxed::Box::new([0; HEADER_LIMIT]),
            start: 0,
            end: 0,
        }
    }

    async fn fill(&mut self, timeout: Duration) -> Result<(), Error> {
        if self.start > 0 {
            self.buf.copy_within(self.start..self.end, 0);
            self.end -= self.start;
            self.start = 0;
        }
        if self.end == self.buf.len() {
            return Err(Error::TooLarge);
        }
        let n = with_timeout(timeout, self.stream.read(&mut self.buf[self.end..]))
            .await
            .map_err(|_| Error::Timeout)??;
        if n == 0 {
            return Err(Error::Net);
        }
        self.end += n;
        Ok(())
    }

    /// Reads the next request head; `Err(Error::Net)` when the client
    /// closes or idles out between requests.
    pub async fn request(&mut self) -> Result<Request, Error> {
        let mut timeout = IDLE_TIMEOUT;
        loop {
            let mut headers = [httparse::EMPTY_HEADER; MAX_HEADERS];
            let mut req = httparse::Request::new(&mut headers);
            match req.parse(&self.buf[self.start..self.end]) {
                Ok(httparse::Status::Complete(used)) => {
                    let request = head(&req)?;
                    self.start += used;
                    return Ok(request);
                }
                Ok(httparse::Status::Partial) => {}
                Err(httparse::Error::TooManyHeaders) => return Err(Error::TooLarge),
                Err(_) => return Err(Error::Bad),
            }
            if self.end > self.start {
                timeout = READ_TIMEOUT;
            }
            match self.fill(timeout).await {
                Err(Error::Timeout) if self.end == self.start => return Err(Error::Net),
                r => r?,
            }
        }
    }

    /// Waits up to `timeout` for the client to close the connection, as a
    /// server-streaming response must notice; bytes the client sends in
    /// the meantime are kept.
    pub async fn closed_within(&mut self, timeout: Duration) -> bool {
        !matches!(self.fill(timeout).await, Ok(()) | Err(Error::Timeout))
    }

    /// Reads the next piece of the body into `out`; 0 at its end.
    pub async fn read_body(&mut self, req: &mut Request, out: &mut [u8]) -> Result<usize, Error> {
        loop {
            match req.framing {
                Framing::Done | Framing::Length(0) => return Ok(0),
                Framing::Length(left) | Framing::ChunkData(left) => {
                    let want = out.len().min(usize::try_from(left).unwrap_or(usize::MAX));
                    let n = if self.start < self.end {
                        let n = want.min(self.end - self.start);
                        out[..n].copy_from_slice(&self.buf[self.start..self.start + n]);
                        self.start += n;
                        n
                    } else {
                        let n = with_timeout(READ_TIMEOUT, self.stream.read(&mut out[..want]))
                            .await
                            .map_err(|_| Error::Timeout)??;
                        if n == 0 {
                            return Err(Error::Net);
                        }
                        n
                    };
                    let left = left - n as u64;
                    req.framing = match req.framing {
                        Framing::Length(_) => Framing::Length(left),
                        _ if left == 0 => Framing::ChunkEnd,
                        _ => Framing::ChunkData(left),
                    };
                    return Ok(n);
                }
                Framing::ChunkSize => {
                    match httparse::parse_chunk_size(&self.buf[self.start..self.end]) {
                        Ok(httparse::Status::Complete((used, 0))) => {
                            self.start += used;
                            req.framing = Framing::Trailers;
                        }
                        Ok(httparse::Status::Complete((used, size))) => {
                            self.start += used;
                            req.framing = Framing::ChunkData(size);
                        }
                        Ok(httparse::Status::Partial) => self.fill(READ_TIMEOUT).await?,
                        Err(_) => return Err(Error::Bad),
                    }
                }
                Framing::ChunkEnd => {
                    if self.end - self.start < 2 {
                        self.fill(READ_TIMEOUT).await?;
                    } else if &self.buf[self.start..self.start + 2] == b"\r\n" {
                        self.start += 2;
                        req.framing = Framing::ChunkSize;
                    } else {
                        return Err(Error::Bad);
                    }
                }
                Framing::Trailers => {
                    let pending = &self.buf[self.start..self.end];
                    match pending.windows(2).position(|w| w == b"\r\n") {
                        Some(0) => {
                            self.start += 2;
                            req.framing = Framing::Done;
                        }
                        Some(line) => self.start += line + 2,
                        None => self.fill(READ_TIMEOUT).await?,
                    }
                }
            }
        }
    }

    /// Reads a whole body of at most `limit` bytes.
    pub async fn body(&mut self, req: &mut Request, limit: usize) -> Result<Vec<u8>, Error> {
        let mut body = Vec::new();
        let mut chunk = [0; 512];
        loop {
            let n = self.read_body(req, &mut chunk).await?;
            if n == 0 {
                return Ok(body);
            }
            if body.len() + n > limit {
                return Err(Error::TooLarge);
            }
            body.extend_from_slice(&chunk[..n]);
        }
    }

    /// Reads and drops what is left of the body, so the next request can
    /// follow; false when that is more than a little.
    pub async fn finish_body(&mut self, req: &mut Request) -> bool {
        let mut chunk = [0; 512];
        let mut dropped = 0;
        while !req.body_done() && dropped < 64 * 1024 {
            match self.read_body(req, &mut chunk).await {
                Ok(0) => break,
                Ok(n) => dropped += n,
                Err(_) => return false,
            }
        }
        req.body_done()
    }

    fn head_text(status: u16, content_type: Option<&str>, headers: &[(&str, String)]) -> String {
        let mut head = String::new();
        let _ = write!(
            head,
            "HTTP/1.1 {status} {}\r\nServer: opendeskphone\r\nX-Content-Type-Options: nosniff\r\n\
             X-Frame-Options: DENY\r\nReferrer-Policy: no-referrer\r\n",
            reason(status),
        );
        if let Some(t) = content_type {
            let _ = write!(head, "Content-Type: {t}\r\n");
        }
        for (k, v) in headers {
            let _ = write!(head, "{k}: {v}\r\n");
        }
        head
    }

    /// Sends a response; `head_only` leaves the body out (for HEAD).
    pub async fn respond(&mut self, resp: &Response<'_>, head_only: bool) -> Result<(), Error> {
        let mut head = Self::head_text(resp.status, resp.content_type, &resp.headers);
        let _ = write!(head, "Content-Length: {}\r\n\r\n", resp.body.len());
        if head_only || resp.body.is_empty() {
            self.stream.write_all(head.as_bytes()).await?;
        } else if resp.body.len() <= 1024 {
            // One write, so a small response is one TLS record.
            let mut all = head.into_bytes();
            all.extend_from_slice(resp.body);
            self.stream.write_all(&all).await?;
        } else {
            self.stream.write_all(head.as_bytes()).await?;
            self.stream.write_all(resp.body).await?;
        }
        Ok(())
    }

    /// Starts a chunked response; send its body with [`Conn::chunk`] and
    /// end it with [`Conn::end_chunks`].
    pub async fn start_chunked(
        &mut self,
        status: u16,
        content_type: &'static str,
        headers: &[(&'static str, String)],
    ) -> Result<(), Error> {
        let mut head = Self::head_text(status, Some(content_type), headers);
        head.push_str("Transfer-Encoding: chunked\r\n\r\n");
        self.stream.write_all(head.as_bytes()).await?;
        Ok(())
    }

    pub async fn chunk(&mut self, data: &[u8]) -> Result<(), Error> {
        if data.is_empty() {
            return Ok(());
        }
        let mut out = Vec::with_capacity(data.len() + 12);
        let _ = write!(Text(&mut out), "{:x}\r\n", data.len());
        out.extend_from_slice(data);
        out.extend_from_slice(b"\r\n");
        self.stream.write_all(&out).await?;
        Ok(())
    }

    pub async fn end_chunks(&mut self) -> Result<(), Error> {
        self.stream.write_all(b"0\r\n\r\n").await?;
        Ok(())
    }
}

struct Text<'a>(&'a mut Vec<u8>);

impl core::fmt::Write for Text<'_> {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        self.0.extend_from_slice(s.as_bytes());
        Ok(())
    }
}

fn head(req: &httparse::Request) -> Result<Request, Error> {
    let method = match req.method {
        Some("GET") => Method::Get,
        Some("HEAD") => Method::Head,
        Some("POST") => Method::Post,
        _ => Method::Other,
    };
    let target = req.path.ok_or(Error::Bad)?;
    let (path, query) = match target.split_once('?') {
        Some((p, q)) => (p, Some(q.to_string())),
        None => (target, None),
    };
    let mut request = Request {
        method,
        path: path.to_string(),
        query,
        headers: Headers::default(),
        close: req.version != Some(1),
        framing: Framing::Length(0),
    };
    let h = &mut request.headers;
    for header in req.headers.iter() {
        let value = core::str::from_utf8(header.value)
            .map_err(|_| Error::Bad)?
            .trim();
        let name = header.name;
        let is = |n: &str| name.eq_ignore_ascii_case(n);
        if is("content-length") {
            let len = value.parse().map_err(|_| Error::Bad)?;
            request.framing = Framing::Length(len);
        } else if is("transfer-encoding") {
            if !value.eq_ignore_ascii_case("chunked") {
                return Err(Error::Bad);
            }
            request.framing = Framing::ChunkSize;
        } else if is("connection") {
            if value.eq_ignore_ascii_case("close") {
                request.close = true;
            } else if value.eq_ignore_ascii_case("keep-alive") {
                request.close = false;
            }
        } else if is("host") {
            h.host = value.to_string();
        } else if is("origin") {
            h.origin = Some(value.to_string());
        } else if is("cookie") {
            h.cookie = Some(value.to_string());
        } else if is(opendeskphone_web_auth::CSRF_HEADER) {
            h.csrf = Some(value.to_string());
        } else if is("content-type") {
            h.content_type = value.to_string();
        } else if is("accept") {
            h.accept = Some(value.to_string());
        } else if is("accept-encoding") {
            h.accept_encoding = value.to_string();
        } else if is("if-none-match") {
            h.if_none_match = Some(value.to_string());
        }
    }
    Ok(request)
}

pub fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        301 => "Moved Permanently",
        304 => "Not Modified",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        408 => "Request Timeout",
        409 => "Conflict",
        412 => "Precondition Failed",
        413 => "Content Too Large",
        415 => "Unsupported Media Type",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        501 => "Not Implemented",
        503 => "Service Unavailable",
        504 => "Gateway Timeout",
        _ => "Error",
    }
}
