//! The phone remote: a small web page served over HTTP on the local
//! network, so any phone or tablet with a browser can change scenes, black
//! out, set levels and restart videos. Nothing to install.
//!
//! Every request must carry the project's access code (`k=` in the link),
//! so others on a shared network can't take over the show. Plain HTTP, no
//! encryption: it is for the show's own network.
//!
//! `GET /?k=` is the page; it polls `GET /api/state?k=` (JSON written by
//! the editor) and sends `POST /api/action?k=` with a form body:
//!
//! | `a=` | other fields | |
//! |---|---|---|
//! | `scene` | `n` (from 1) | change scene |
//! | `next`, `previous` | | step through the scenes |
//! | `blackout` | `on` (1/0), none to toggle | |
//! | `master` | `v` (0..1) | |
//! | `cycle` | `on` (1/0) | automatic scene changes |
//! | `restart` | | restart every video together |
//! | `opacity` | `n` (surface, from 1, top first), `v` | |
//! | `visible` | `n`, `on` | |

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::osc::{OscCommand, Ref};

const PAGE: &str = include_str!("remote.html");
/// Requests are tiny; anything bigger is not from the remote.
const MAX_REQUEST: usize = 16 * 1024;
/// Phones polling plus a few actions in flight.
const MAX_CONNECTIONS: usize = 32;

/// A running remote server. Dropping it stops it.
pub struct RemoteServer {
    pub port: u16,
    pub key: String,
    stop: Arc<AtomicBool>,
}

impl RemoteServer {
    /// Serves on `port` on every network interface. `state` is the JSON the
    /// page shows; commands go to `on_command` from the server's threads.
    pub fn start(
        port: u16,
        key: String,
        state: Arc<Mutex<String>>,
        on_command: impl Fn(OscCommand) + Send + Sync + 'static,
    ) -> Result<Self, String> {
        let listener = TcpListener::bind(("0.0.0.0", port))
            .map_err(|e| format!("can't listen on TCP port {port}: {e}"))?;
        // Accept without blocking, to notice being stopped.
        listener.set_nonblocking(true).map_err(|e| e.to_string())?;
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        let shared = Arc::new(Handler {
            key: key.clone(),
            state,
            on_command: Box::new(on_command),
            open: AtomicUsize::new(0),
        });
        std::thread::Builder::new()
            .name("blotter-remote".into())
            .spawn(move || {
                while !stopped.load(Ordering::Relaxed) {
                    match listener.accept() {
                        Ok((stream, _)) => {
                            if shared.open.load(Ordering::Relaxed) >= MAX_CONNECTIONS {
                                continue; // Dropped: the page tries again.
                            }
                            shared.open.fetch_add(1, Ordering::Relaxed);
                            let handler = shared.clone();
                            let spawned = std::thread::Builder::new()
                                .name("blotter-remote-client".into())
                                .spawn(move || {
                                    handler.serve(stream);
                                    handler.open.fetch_sub(1, Ordering::Relaxed);
                                });
                            if spawned.is_err() {
                                shared.open.fetch_sub(1, Ordering::Relaxed);
                            }
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            std::thread::sleep(Duration::from_millis(50));
                        }
                        Err(e) => {
                            log::debug!("remote: accept failed: {e}");
                            std::thread::sleep(Duration::from_millis(50));
                        }
                    }
                }
            })
            .map_err(|e| e.to_string())?;
        log::info!("phone remote on TCP port {port}");
        Ok(Self { port, key, stop })
    }
}

impl Drop for RemoteServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

type OnCommand = Box<dyn Fn(OscCommand) + Send + Sync>;

struct Handler {
    key: String,
    state: Arc<Mutex<String>>,
    on_command: OnCommand,
    open: AtomicUsize,
}

impl Handler {
    fn serve(&self, mut stream: TcpStream) {
        let _ = stream.set_nonblocking(false);
        let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
        let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
        let Some(request) = read_request(&mut stream) else {
            return;
        };
        let response = self.respond(&request);
        let _ = stream.write_all(&response);
    }

    fn state(&self) -> String {
        self.state.lock().map(|s| s.clone()).unwrap_or_default()
    }

    fn respond(&self, req: &Request) -> Vec<u8> {
        let query = parse_form(&req.query);
        let authorised = query
            .iter()
            .any(|(k, v)| *k == "k" && same(v.as_bytes(), self.key.as_bytes()));
        match (req.method.as_str(), req.path.as_str()) {
            ("GET", "/favicon.ico") => response(404, "text/plain", b"not found"),
            _ if !authorised => response(
                403,
                "text/plain; charset=utf-8",
                "Open the remote with the link or QR code from Blotter's editor \
                 (Remote control, Phone remote)."
                    .as_bytes(),
            ),
            ("GET", "/") => {
                // In a <script>, "</" could end it early.
                let state = self.state().replace("</", "<\\/");
                let state = if state.is_empty() {
                    "null".into()
                } else {
                    state
                };
                let page = PAGE.replace("/*STATE*/null", &state);
                response(200, "text/html; charset=utf-8", page.as_bytes())
            }
            ("GET", "/api/state") => response(200, "application/json", self.state().as_bytes()),
            ("POST", "/api/action") => {
                let body = String::from_utf8_lossy(&req.body);
                match parse_action(&parse_form(&body)) {
                    Some(cmd) => {
                        (self.on_command)(cmd);
                        response(204, "text/plain", b"")
                    }
                    None => response(400, "text/plain", b"unknown action"),
                }
            }
            _ => response(404, "text/plain", b"not found"),
        }
    }
}

/// Compares without stopping at the first difference.
fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

struct Request {
    method: String,
    path: String,
    query: String,
    body: Vec<u8>,
}

/// Reads one request, or `None` if it is malformed, too big or too slow.
fn read_request(stream: &mut TcpStream) -> Option<Request> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    let header_end = loop {
        let n = stream.read(&mut chunk).ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(i) = find(&buf, b"\r\n\r\n") {
            break i + 4;
        }
        if buf.len() > MAX_REQUEST {
            return None;
        }
    };
    let head = std::str::from_utf8(&buf[..header_end]).ok()?.to_owned();
    let length: usize = head
        .lines()
        .filter_map(|l| l.split_once(':'))
        .find(|(name, _)| name.trim().eq_ignore_ascii_case("content-length"))
        .and_then(|(_, v)| v.trim().parse().ok())
        .unwrap_or(0);
    if header_end + length > MAX_REQUEST {
        return None;
    }
    while buf.len() < header_end + length {
        let n = stream.read(&mut chunk).ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&chunk[..n]);
    }
    let mut first = head.lines().next()?.split(' ');
    let method = first.next()?.to_owned();
    let target = first.next()?;
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    Some(Request {
        method,
        path: path.to_owned(),
        query: query.to_owned(),
        body: buf[header_end..header_end + length].to_vec(),
    })
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn response(status: u16, content_type: &str, body: &[u8]) -> Vec<u8> {
    let reason = match status {
        200 => "OK",
        204 => "No Content",
        400 => "Bad Request",
        403 => "Forbidden",
        _ => "Not Found",
    };
    let mut out = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: {content_type}\r\n\
         Content-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        body.len()
    )
    .into_bytes();
    out.extend_from_slice(body);
    out
}

/// `a=1&b=x%20y` → pairs, percent- and plus-decoded.
fn parse_form(text: &str) -> Vec<(&str, String)> {
    text.split('&')
        .filter(|p| !p.is_empty())
        .map(|p| {
            let (k, v) = p.split_once('=').unwrap_or((p, ""));
            (k, decode(v))
        })
        .collect()
}

fn decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < bytes.len() => {
                let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or("");
                match u8::from_str_radix(hex, 16) {
                    Ok(b) => {
                        out.push(b);
                        i += 2;
                    }
                    Err(_) => out.push(b'%'),
                }
            }
            b => out.push(b),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn parse_action(form: &[(&str, String)]) -> Option<OscCommand> {
    let get = |name: &str| {
        form.iter()
            .find(|(k, _)| *k == name)
            .map(|(_, v)| v.as_str())
    };
    let number = |name: &str| get(name)?.parse::<f32>().ok().filter(|v| v.is_finite());
    let index = |name: &str| get(name)?.parse::<usize>().ok().map(Ref::Number);
    let flag = |name: &str| get(name).map(|v| v == "1" || v == "true");
    Some(match get("a")? {
        "scene" => OscCommand::Scene(index("n")?, None),
        "next" => OscCommand::Step(1),
        "previous" => OscCommand::Step(-1),
        "blackout" => OscCommand::Blackout(flag("on")),
        "master" => OscCommand::Master(number("v")?.clamp(0.0, 1.0)),
        "cycle" => OscCommand::Cycle(flag("on")),
        "restart" => OscCommand::RestartVideos,
        "opacity" => OscCommand::Opacity(index("n")?, number("v")?.clamp(0.0, 1.0)),
        "visible" => OscCommand::Visible(index("n")?, flag("on")?),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_actions() {
        let act = |s: &str| parse_action(&parse_form(s));
        assert_eq!(
            act("a=scene&n=2"),
            Some(OscCommand::Scene(Ref::Number(2), None))
        );
        assert_eq!(act("a=master&v=0.25"), Some(OscCommand::Master(0.25)));
        assert_eq!(act("a=master&v=7"), Some(OscCommand::Master(1.0)));
        assert_eq!(act("a=blackout"), Some(OscCommand::Blackout(None)));
        assert_eq!(
            act("a=blackout&on=1"),
            Some(OscCommand::Blackout(Some(true)))
        );
        assert_eq!(
            act("a=visible&n=1&on=0"),
            Some(OscCommand::Visible(Ref::Number(1), false))
        );
        assert_eq!(act("a=master&v=nan"), None);
        assert_eq!(act("a=nonsense"), None);
        assert_eq!(decode("a%20b+c%zz%4"), "a b c%zz%4");
    }

    #[test]
    fn needs_the_key_and_serves_state() {
        let got = Arc::new(Mutex::new(Vec::new()));
        let port = 47_651;
        let state = Arc::new(Mutex::new("{\"ok\":1}".to_owned()));
        let sink = got.clone();
        let _server = RemoteServer::start(port, "secret".into(), state, move |c| {
            sink.lock().unwrap().push(c);
        })
        .unwrap();
        let ask = |req: &str| {
            let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
            s.write_all(req.as_bytes()).unwrap();
            let mut out = String::new();
            s.read_to_string(&mut out).unwrap();
            out
        };
        assert!(ask("GET /api/state HTTP/1.1\r\n\r\n").starts_with("HTTP/1.1 403"));
        assert!(ask("GET /api/state?k=wrong HTTP/1.1\r\n\r\n").starts_with("HTTP/1.1 403"));
        let state = ask("GET /api/state?k=secret HTTP/1.1\r\n\r\n");
        assert!(state.starts_with("HTTP/1.1 200") && state.ends_with("{\"ok\":1}"));
        let body = "a=next";
        let posted = ask(&format!(
            "POST /api/action?k=secret HTTP/1.1\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        ));
        assert!(posted.starts_with("HTTP/1.1 204"), "{posted}");
        assert_eq!(*got.lock().unwrap(), [OscCommand::Step(1)]);
    }
}
