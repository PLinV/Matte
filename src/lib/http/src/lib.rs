//! HTTP(S) for Matte: the one client everything uses (decision 0024).
//!
//! [`Client`] is for small requests (an API, a picture), with a size limit
//! on every answer. [`stream::Stream`] reads media: by range, buffered
//! ahead, reconnecting by itself. [`hls::Stream`] reads an HLS playlist's
//! segments as one stream, [`vod::Vod`] an HLS recording as one file.
//!
//! Credentials go in headers, never in URLs: URLs end up in logs and on the
//! player's information panel.

pub mod hls;
pub mod mp4;
pub mod stream;
pub mod timeshift;
pub mod ts;
pub mod vod;

use std::io::Read;
use std::time::Duration;

/// Header names and values sent with a request.
pub type Headers = Vec<(String, String)>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// The server answered with this status (not 2xx).
    Status(u16),
    /// The server answered over HTTPS, and its certificate isn't accepted:
    /// expired or not valid yet by this box's clock, or not trusted.
    Certificate,
    /// No answer: unreachable, refused, timed out.
    Network(String),
    /// More than the limit asked for.
    TooLarge,
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            Error::Status(s) => write!(f, "the server answered {s}"),
            Error::Certificate => write!(f, "the server's certificate isn't accepted"),
            Error::Network(e) => write!(f, "{e}"),
            Error::TooLarge => write!(f, "the answer is too large"),
        }
    }
}

impl From<ureq::Error> for Error {
    fn from(e: ureq::Error) -> Self {
        match e {
            ureq::Error::Status(s, _) => Error::Status(s),
            ureq::Error::Transport(t) if refused_certificate(&t) => Error::Certificate,
            // The message alone: the full text has the URL in it.
            ureq::Error::Transport(t) => Error::Network(
                t.message()
                    .map(String::from)
                    .unwrap_or_else(|| t.kind().to_string()),
            ),
        }
    }
}

/// Whether the cause of `e`, however deep, is the server's certificate. An
/// `io::Error` doesn't count what it carries as its source.
fn refused_certificate(e: &(dyn std::error::Error + 'static)) -> bool {
    if matches!(e.downcast_ref(), Some(rustls::Error::InvalidCertificate(_))) {
        return true;
    }
    let inner = e
        .downcast_ref::<std::io::Error>()
        .and_then(|e| e.get_ref())
        .map(|e| e as &(dyn std::error::Error + 'static));
    inner
        .or_else(|| e.source())
        .is_some_and(refused_certificate)
}

/// What [`Client::get_cached`] got.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fetched {
    /// The copy kept is current.
    NotModified,
    /// A new copy, its ETag if it has one, and the URL that answered.
    Body {
        bytes: Vec<u8>,
        etag: Option<String>,
        url: String,
    },
}

/// Connections are kept open between requests; cheap to clone.
#[derive(Clone)]
pub struct Client {
    agent: ureq::Agent,
}

impl Default for Client {
    fn default() -> Self {
        Self::new(Duration::from_secs(5), Duration::from_secs(15))
    }
}

impl Client {
    /// `timeout` covers one whole request.
    pub fn new(connect: Duration, timeout: Duration) -> Self {
        Self {
            agent: builder(connect).timeout(timeout).build(),
        }
    }

    /// GET; at most `limit` bytes.
    pub fn get(&self, url: &str, headers: &Headers, limit: u64) -> Result<Vec<u8>, Error> {
        read(with(self.agent.get(url), headers).call()?, limit)
    }

    /// GET; at most `limit` bytes, telling `progress` how many have come
    /// so far as they come (a download's progress bar).
    pub fn get_progress(
        &self,
        url: &str,
        headers: &Headers,
        limit: u64,
        mut progress: impl FnMut(u64),
    ) -> Result<Vec<u8>, Error> {
        let r = with(self.agent.get(url), headers).call()?;
        let mut reader = r.into_reader().take(limit + 1);
        let mut out = Vec::new();
        let mut buf = [0u8; 64 * 1024];
        loop {
            let n = reader
                .read(&mut buf)
                .map_err(|e| Error::Network(e.to_string()))?;
            if n == 0 {
                break;
            }
            out.extend_from_slice(&buf[..n]);
            if out.len() as u64 > limit {
                return Err(Error::TooLarge);
            }
            progress(out.len() as u64);
        }
        Ok(out)
    }

    /// GET, unless what is kept is still current: `etag` is the one it was
    /// sent with (`If-None-Match`).
    pub fn get_cached(
        &self,
        url: &str,
        headers: &Headers,
        limit: u64,
        etag: Option<&str>,
    ) -> Result<Fetched, Error> {
        let mut r = with(self.agent.get(url), headers);
        if let Some(e) = etag {
            r = r.set("If-None-Match", e);
        }
        let r = r.call()?;
        if r.status() == 304 {
            return Ok(Fetched::NotModified);
        }
        let etag = r.header("ETag").map(String::from);
        let located = r.get_url().to_string();
        Ok(Fetched::Body {
            bytes: read(r, limit)?,
            etag,
            url: located,
        })
    }

    /// GET, with the URL that answered: another one after a redirect.
    pub fn get_located(
        &self,
        url: &str,
        headers: &Headers,
        limit: u64,
    ) -> Result<(Vec<u8>, String), Error> {
        let r = with(self.agent.get(url), headers).call()?;
        let located = r.get_url().to_string();
        Ok((read(r, limit)?, located))
    }

    /// POST of a JSON document.
    pub fn post(
        &self,
        url: &str,
        headers: &Headers,
        json: &str,
        limit: u64,
    ) -> Result<Vec<u8>, Error> {
        read(
            with(self.agent.post(url), headers)
                .set("Content-Type", "application/json")
                .send_string(json)?,
            limit,
        )
    }

    /// POST of `body` as `content_type` (a picture, a file); at most
    /// `limit` bytes of answer.
    pub fn post_bytes(
        &self,
        url: &str,
        headers: &Headers,
        content_type: &str,
        body: &[u8],
        limit: u64,
    ) -> Result<Vec<u8>, Error> {
        read(
            with(self.agent.post(url), headers)
                .set("Content-Type", content_type)
                .send_bytes(body)?,
            limit,
        )
    }

    /// DELETE; at most `limit` bytes of answer.
    pub fn delete(&self, url: &str, headers: &Headers, limit: u64) -> Result<Vec<u8>, Error> {
        read(with(self.agent.delete(url), headers).call()?, limit)
    }
}

/// Redirects keep the credentials on the same host only.
fn builder(connect: Duration) -> ureq::AgentBuilder {
    ureq::AgentBuilder::new()
        .timeout_connect(connect)
        .redirect_auth_headers(ureq::RedirectAuthHeaders::SameHost)
        .user_agent(concat!("matte/", env!("CARGO_PKG_VERSION")))
}

fn with(mut r: ureq::Request, headers: &Headers) -> ureq::Request {
    for (k, v) in headers {
        r = r.set(k, v);
    }
    r
}

fn read(r: ureq::Response, limit: u64) -> Result<Vec<u8>, Error> {
    let mut out = Vec::new();
    r.into_reader()
        .take(limit + 1)
        .read_to_end(&mut out)
        .map_err(|e| Error::Network(e.to_string()))?;
    if out.len() as u64 > limit {
        return Err(Error::TooLarge);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Error as Io, ErrorKind, Write};
    use std::net::TcpListener;

    /// A server that answers one request with `status`: the request line
    /// and headers it got.
    fn serve_once(status: &str) -> (String, std::thread::JoinHandle<Vec<String>>) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/Items/1", l.local_addr().unwrap());
        let status = status.to_string();
        let t = std::thread::spawn(move || {
            let (s, _) = l.accept().unwrap();
            let mut r = BufReader::new(s.try_clone().unwrap());
            let mut lines = Vec::new();
            loop {
                let mut line = String::new();
                r.read_line(&mut line).unwrap();
                if line.trim().is_empty() {
                    break;
                }
                lines.push(line.trim().to_string());
            }
            write!(
                &s,
                "HTTP/1.1 {status}\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok"
            )
            .unwrap();
            lines
        });
        (url, t)
    }

    #[test]
    fn delete_sends_the_method_and_the_headers() {
        let c = Client::default();
        let h: Headers = vec![("Authorization".into(), "Token t".into())];
        let (url, t) = serve_once("200 OK");
        assert_eq!(c.delete(&url, &h, 10).unwrap(), b"ok");
        let got = t.join().unwrap();
        assert_eq!(got[0], "DELETE /Items/1 HTTP/1.1");
        assert!(got.iter().any(|l| l == "Authorization: Token t"), "{got:?}");
        let (url, _) = serve_once("404 Not Found");
        assert_eq!(c.delete(&url, &h, 10), Err(Error::Status(404)));
        let (url, _) = serve_once("200 OK");
        assert_eq!(c.delete(&url, &h, 1), Err(Error::TooLarge));
    }

    #[test]
    fn post_bytes_sends_the_body_as_its_type() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/UserImage", l.local_addr().unwrap());
        let t = std::thread::spawn(move || {
            let (s, _) = l.accept().unwrap();
            let mut r = BufReader::new(s.try_clone().unwrap());
            let mut lines = Vec::new();
            loop {
                let mut line = String::new();
                r.read_line(&mut line).unwrap();
                if line.trim().is_empty() {
                    break;
                }
                lines.push(line.trim().to_string());
            }
            let n: usize = lines
                .iter()
                .find_map(|l| l.strip_prefix("Content-Length: "))
                .unwrap()
                .parse()
                .unwrap();
            let mut body = vec![0; n];
            std::io::Read::read_exact(&mut r, &mut body).unwrap();
            write!(
                &s,
                "HTTP/1.1 204 No Content\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            )
            .unwrap();
            (lines, body)
        });
        let c = Client::default();
        let h: Headers = vec![("Authorization".into(), "Token t".into())];
        assert_eq!(
            c.post_bytes(&url, &h, "image/png", b"abc", 10).unwrap(),
            b""
        );
        let (lines, body) = t.join().unwrap();
        assert_eq!(lines[0], "POST /UserImage HTTP/1.1");
        assert!(
            lines.iter().any(|l| l == "Content-Type: image/png"),
            "{lines:?}"
        );
        assert!(
            lines.iter().any(|l| l == "Authorization: Token t"),
            "{lines:?}"
        );
        assert_eq!(body, b"abc");
    }

    #[test]
    fn a_refused_certificate_is_told_from_no_answer() {
        let refused = rustls::Error::InvalidCertificate(rustls::CertificateError::UnknownIssuer);
        assert!(refused_certificate(&Io::new(
            ErrorKind::InvalidData,
            refused
        )));
        // What answers isn't HTTPS, or nothing does.
        let not_tls = rustls::Error::InvalidMessage(rustls::InvalidMessage::InvalidContentType);
        assert!(!refused_certificate(&Io::new(
            ErrorKind::InvalidData,
            not_tls
        )));
        assert!(!refused_certificate(&Io::from(
            ErrorKind::ConnectionRefused
        )));
    }
}
