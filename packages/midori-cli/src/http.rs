//! The HTTP face: the same wire over one POST per call.
//!
//! The stdio transport serves the verbs a line at a time, on the one
//! connection a client holds open. Connectors of another shape — the ones
//! that send one JSON-RPC object in a single POST and read one JSON object
//! out of the answer — dial this face instead: `midori run --serve-mcp-http
//! 127.0.0.1:3023`. The parsing here is HTTP/1.1's least common denominator
//! on purpose: a request line, a `Content-Length`, a body, one answer, and
//! the connection closed. What the verbs mean, what a request must carry and
//! which era a caller is on are all [`wire`]'s already; this face owns none
//! of it, and the one rule it adds sits at the process level — one
//! [`wire::Server`] for as long as the listener lives. The era a handshaken
//! caller puts its connection on is sticky, so a server made per request
//! would serve every POST but the first on the stateless semantics and drop
//! the older confirmation flow between two calls.
//!
//! It listens on loopback addresses only, and this first slice takes no
//! credentials: it is for the connectors on this machine.

use std::fmt::Display;
use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use midori_mcp::wire::{self, Outcome};

use crate::{LiveScene, lock_of};

/// The largest request line and header section together, in bytes.
const MAX_HEAD: usize = 64 * 1024;

/// The largest body this face reads, in bytes.
const MAX_BODY: usize = 8 * 1024 * 1024;

/// The bytes that end a request's head.
const HEAD_END: &[u8] = b"\r\n\r\n";

/// How long one read or write on a connection may take before the
/// connection is dropped: a caller that stalls holds its own answer and
/// nothing else.
const IO_TIMEOUT: Duration = Duration::from_secs(30);

/// How often an idle accept loop looks at the stop flag.
const ACCEPT_PERIOD: Duration = Duration::from_millis(50);

/// A face that is listening: the address it took, and the thread that
/// accepts on it.
#[derive(Debug)]
pub struct HttpFace {
    /// The address bound — loopback only, with the real port when port 0
    /// was asked for.
    pub addr: SocketAddr,
    /// The accept loop. Setting the stop flag ends it; dropping this
    /// handle lets it run on detached, and the process's exit takes it.
    pub handle: JoinHandle<()>,
}

/// Binds `addr`, which must hold loopback addresses only, and serves the
/// wire on it — one `POST /mcp` per call — until `stop` is set.
///
/// The bind happens before the thread is spawned, so a refusal — an address
/// that is not loopback, a port already taken — is the caller's error to
/// turn into an exit status, not a line on some thread's standard error.
/// The address that was bound comes back: a caller that asked for port 0
/// reads the one it took.
pub fn spawn_http(
    live: &Arc<LiveScene>,
    stop: &Arc<AtomicBool>,
    addr: &str,
) -> io::Result<HttpFace> {
    let candidates: Vec<SocketAddr> = addr.to_socket_addrs()?.collect();
    let Some(bind) = candidates.first().copied() else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("`{addr}` names no address"),
        ));
    };
    // The bind is refused before any window opens when a resolved address is
    // not loopback: removing this gate reds the refusal test (MUT: M2, caught).
    if let Some(outside) = candidates
        .iter()
        .find(|candidate| !candidate.ip().is_loopback())
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "`{outside}` is not a loopback address, and the HTTP face's first slice listens on this machine only"
            ),
        ));
    }
    let listener = TcpListener::bind(bind)?;
    let addr = listener.local_addr()?;
    let live = Arc::clone(live);
    let stop = Arc::clone(stop);
    let handle = std::thread::Builder::new()
        .name("mcp-http".into())
        .spawn(move || {
            // The face's one server, made once for the listener's whole life
            // and shared by every connection behind a lock. The server holds
            // which era its caller is on and which question waits for whom;
            // both are sticky, and both are the server's to remember, not
            // this face's.
            let server = match wire::Server::new() {
                Ok(server) => Arc::new(Mutex::new(server)),
                Err(why) => {
                    eprintln!("midori: cannot serve the tools over HTTP: {why}");
                    stop.store(true, Ordering::Relaxed);
                    return;
                }
            };
            serve(listener, live, stop, server);
        })?;
    Ok(HttpFace { addr, handle })
}

/// Accepts connections until `stop` is set, and hands each to its own
/// thread, so a caller that connects and holds still does not hold the door
/// shut for the next one.
fn serve(
    listener: TcpListener,
    live: Arc<LiveScene>,
    stop: Arc<AtomicBool>,
    server: Arc<Mutex<wire::Server>>,
) {
    let _ = listener.set_nonblocking(true);
    while !stop.load(Ordering::Relaxed) {
        match listener.accept() {
            Ok((stream, _peer)) => {
                let live = Arc::clone(&live);
                let server = Arc::clone(&server);
                // A thread that could not be spawned is one connection
                // dropped; the listener and the connections after it go on.
                let _ = std::thread::Builder::new()
                    .name("mcp-http-conn".into())
                    .spawn(move || handle_connection(stream, &live, &server));
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                std::thread::sleep(ACCEPT_PERIOD)
            }
            // The listener is gone; there is nothing left to accept on.
            Err(_) => return,
        }
    }
}

/// Answers one connection: one request, one answer, and the connection
/// closed — every reply carries `Connection: close`, because this face's
/// callers speak one POST and one object each.
///
/// An error on the way out is a connection dropped: the caller reads a
/// socket that closed without an answer, which is what a caller whose
/// answer could not be written gets.
fn handle_connection(mut stream: TcpStream, live: &LiveScene, server: &Mutex<wire::Server>) {
    let _ = stream.set_read_timeout(Some(IO_TIMEOUT));
    let _ = stream.set_write_timeout(Some(IO_TIMEOUT));
    let reply = match read_request(&mut stream) {
        // Nobody left to answer: the connection closed (or stalled) before a
        // whole request could be read.
        Arrival::Gone => return,
        Arrival::Refuse(reply) => reply,
        Arrival::Here(request) => answer(request, live, server),
    };
    let _ = respond(&mut stream, reply);
}

/// What one connection brought in.
enum Arrival {
    /// The connection closed before a whole request could be read.
    Gone,
    /// The request cannot be served; this is what it is told, and then the
    /// connection is closed.
    Refuse(Reply),
    /// A whole request.
    Here(Request),
}

/// One request, read whole: the method and path it names, and its body as
/// text. A body that is not text is read as its nearest text — the wire
/// answers what remains with its own parse error.
struct Request {
    method: String,
    path: String,
    body: String,
}

/// Reads one request from `stream`, by `Content-Length` and by nothing else.
fn read_request(stream: &mut TcpStream) -> Arrival {
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 4096];
    let head_end = loop {
        if let Some(end) = find(&buffer, HEAD_END) {
            break end;
        }
        if buffer.len() > MAX_HEAD {
            return Arrival::Refuse(refused(
                400,
                "Bad Request",
                "the request line and headers together are too large",
            ));
        }
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => return Arrival::Gone,
            Ok(read) => buffer.extend_from_slice(&chunk[..read]),
        }
    };
    let head = String::from_utf8_lossy(&buffer[..head_end]).into_owned();
    let mut lines = head.split('\n').map(|line| line.trim_end_matches('\r'));
    let mut words = lines.next().unwrap_or("").split_whitespace();
    let method = words.next();
    let path = words.next();
    let version = words.next();
    // A fourth word, or a word missing, is not a request line.
    if words.next().is_some() || method.is_none() || path.is_none() || version.is_none() {
        return Arrival::Refuse(refused(
            400,
            "Bad Request",
            "the request line is not `METHOD PATH HTTP/1.x`",
        ));
    }
    let version = version.unwrap_or_default();
    if !version.starts_with("HTTP/1.") {
        return Arrival::Refuse(refused(
            400,
            "Bad Request",
            "this face speaks HTTP/1.x only",
        ));
    }
    let mut content_length: Option<usize> = None;
    for line in lines {
        if line.is_empty() {
            continue;
        }
        let Some((name, value)) = line.split_once(':') else {
            return Arrival::Refuse(refused(400, "Bad Request", "a header line carries no `:`"));
        };
        let name = name.trim().to_ascii_lowercase();
        let value = value.trim();
        match name.as_str() {
            "content-length" => {
                let Ok(length) = value.parse::<usize>() else {
                    return Arrival::Refuse(refused(
                        400,
                        "Bad Request",
                        "`Content-Length` is not a number",
                    ));
                };
                if content_length.is_some_and(|previous| previous != length) {
                    return Arrival::Refuse(refused(
                        400,
                        "Bad Request",
                        "`Content-Length` says two different lengths",
                    ));
                }
                content_length = Some(length);
            }
            // Only one framing is read. Saying so beats silently reading a
            // chunked body as if it were its own text.
            "transfer-encoding" if !value.eq_ignore_ascii_case("identity") => {
                return Arrival::Refuse(refused(
                    400,
                    "Bad Request",
                    "this face reads `Content-Length` only, and no other framing",
                ));
            }
            _ => {}
        }
    }
    let length = content_length.unwrap_or(0);
    if length > MAX_BODY {
        return Arrival::Refuse(refused(
            413,
            "Content Too Large",
            format!(
                "the body is larger than the {} MiB this face reads",
                MAX_BODY / (1024 * 1024)
            ),
        ));
    }
    // The body starts where the head's terminator ends, and runs exactly as
    // long as `Content-Length` named: bytes beyond it were not asked for, and
    // a body the caller shorted is answered below.
    let body_start = head_end + HEAD_END.len();
    let wanted = body_start + length;
    while buffer.len() < wanted {
        match stream.read(&mut chunk) {
            Ok(0) => {
                return Arrival::Refuse(refused(
                    400,
                    "Bad Request",
                    "the body ended before `Content-Length` was reached",
                ));
            }
            Ok(read) => buffer.extend_from_slice(&chunk[..read]),
            // A body that stalls is dropped: the caller sees a connection
            // that closed without an answer.
            Err(_) => return Arrival::Gone,
        }
    }
    Arrival::Here(Request {
        method: method.unwrap_or_default().to_owned(),
        path: path
            .unwrap_or_default()
            .split('?')
            .next()
            .unwrap_or_default()
            .to_owned(),
        body: String::from_utf8_lossy(&buffer[body_start..wanted]).into_owned(),
    })
}

/// What a whole request is answered with.
///
/// The transport's own mistakes — a path that is not here, a method the path
/// does not take — are this face's to answer. Everything inside the request,
/// including a body that is not a message, is the wire's: it comes back as
/// one JSON object with status 200, because the transport worked.
fn answer(request: Request, live: &LiveScene, server: &Mutex<wire::Server>) -> Reply {
    match (request.method.as_str(), request.path.as_str()) {
        ("GET", "/health") => Reply {
            code: 200,
            reason: "OK",
            content_type: Some("text/plain; charset=utf-8"),
            allow: None,
            body: b"ok\n".to_vec(),
        },
        ("POST", "/mcp") => {
            let mut guard = lock_of(server);
            match live.handle(&mut guard, &request.body) {
                Outcome::Lines(lines) => match lines.first() {
                    Some(first) => Reply {
                        code: 200,
                        reason: "OK",
                        content_type: Some("application/json"),
                        allow: None,
                        body: first.clone().into_bytes(),
                    },
                    // Every answer today is one message. If one ever carried
                    // more, only the first line fits through a face of single
                    // POSTs — the second has no connection to travel on. That
                    // is the older confirmation flow's fate here, and the docs
                    // say so.
                    None => Reply::no_content(),
                },
                Outcome::Quiet => Reply::no_content(),
            }
        }
        (_, "/mcp") => Reply {
            code: 405,
            reason: "Method Not Allowed",
            content_type: Some("text/plain; charset=utf-8"),
            allow: Some("POST"),
            body: b"the wire is a POST away\n".to_vec(),
        },
        _ => Reply {
            code: 404,
            reason: "Not Found",
            content_type: Some("text/plain; charset=utf-8"),
            allow: None,
            body: b"nothing is served here\n".to_vec(),
        },
    }
}

/// One HTTP answer as this face writes it: the status, the few headers it
/// carries, and the body. There are no others, because the connection is
/// closed after one answer.
struct Reply {
    code: u16,
    reason: &'static str,
    content_type: Option<&'static str>,
    allow: Option<&'static str>,
    body: Vec<u8>,
}

impl Reply {
    /// The answer that says nothing: a message that asked for no answer.
    fn no_content() -> Self {
        Self {
            code: 204,
            reason: "No Content",
            content_type: None,
            allow: None,
            body: Vec::new(),
        }
    }
}

/// The answer to a request this face itself cannot serve, in its own words.
fn refused(code: u16, reason: &'static str, why: impl Display) -> Reply {
    Reply {
        code,
        reason,
        content_type: Some("text/plain; charset=utf-8"),
        allow: None,
        body: format!("{why}\n").into_bytes(),
    }
}

/// Writes `reply`, and closes by the `Connection: close` it declares.
fn respond(stream: &mut TcpStream, reply: Reply) -> io::Result<()> {
    let mut head = format!("HTTP/1.1 {} {}\r\n", reply.code, reply.reason);
    if let Some(kind) = reply.content_type {
        head.push_str(&format!("Content-Type: {kind}\r\n"));
    }
    if let Some(methods) = reply.allow {
        head.push_str(&format!("Allow: {methods}\r\n"));
    }
    // A 204 carries no length: the protocol forbids one on it.
    if reply.code != 204 {
        head.push_str(&format!("Content-Length: {}\r\n", reply.body.len()));
    }
    head.push_str("Connection: close\r\n\r\n");
    stream.write_all(head.as_bytes())?;
    if !reply.body.is_empty() {
        stream.write_all(&reply.body)?;
    }
    stream.flush()
}

/// Where `needle` first sits in `haystack`, by bytes.
fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use std::io::Read;
    use std::net::{Ipv4Addr, Shutdown};

    use midori_plugin::SceneDocument;
    use serde_json::Value;

    use super::*;

    const SCENE: &str = r##"
schema = 1
id = "http-face"

[[nodes]]
id = "plate"
kind = "shape.rect"
[nodes.transform]
x = 10.0
[nodes.config]
size = [100.0, 50.0]
color = "#334155"
    "##;

    /// A face of the test's own, on a port nobody else claimed.
    fn opened() -> (SocketAddr, HttpFace, Arc<AtomicBool>) {
        let live = Arc::new(LiveScene::new(SceneDocument::parse(SCENE).unwrap()));
        let stop = Arc::new(AtomicBool::new(false));
        let face = spawn_http(&live, &stop, "127.0.0.1:0").unwrap();
        (face.addr, face, stop)
    }

    /// Ends a face: the accept loop joined, so the port is free again.
    fn close(face: HttpFace, stop: &Arc<AtomicBool>) {
        stop.store(true, Ordering::Relaxed);
        face.handle.join().unwrap();
    }

    /// One raw exchange: `raw` in, the status code, the head and the body out.
    /// The face closes every connection, so reading to the end is the whole
    /// answer.
    fn exchange(addr: SocketAddr, raw: &str) -> (u16, String, String) {
        let mut stream = TcpStream::connect(addr).unwrap();
        let _ = stream.set_read_timeout(Some(Duration::from_secs(30)));
        stream.write_all(raw.as_bytes()).unwrap();
        let mut whole = Vec::new();
        stream.read_to_end(&mut whole).unwrap();
        let text = String::from_utf8_lossy(&whole).into_owned();
        let (head, body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
        let code = head
            .lines()
            .next()
            .unwrap_or("")
            .split_whitespace()
            .nth(1)
            .and_then(|word| word.parse().ok())
            .unwrap_or(0);
        (code, head.to_owned(), body.to_owned())
    }

    fn post(addr: SocketAddr, body: &str) -> (u16, String, String) {
        exchange(
            addr,
            &format!(
                "POST /mcp HTTP/1.1\r\nHost: midori\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            ),
        )
    }

    fn get(addr: SocketAddr, path: &str) -> (u16, String, String) {
        exchange(
            addr,
            &format!("GET {path} HTTP/1.1\r\nHost: midori\r\nConnection: close\r\n\r\n"),
        )
    }

    /// The JSON-RPC object one POST is answered with.
    fn answered(addr: SocketAddr, body: &str) -> (u16, Value) {
        let (code, head, body) = post(addr, body);
        assert_eq!(code, 200, "{head}");
        // The whole body is one object: anything but a single message fails
        // this parse, which is the framing this face promises.
        let answer: Value = serde_json::from_str(&body).unwrap();
        (code, answer)
    }

    const INITIALIZE: &str = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"connector","version":"0"}}}"#;
    const LIST: &str = r#"{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}"#;
    const DESCRIBE: &str = r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"scene.describe","arguments":{}}}"#;

    /// TEST ①: three POSTs on a real listener drive the conversation a
    /// connector drives — the handshake, the list, and a read of the scene —
    /// each answered 200 with one JSON object, and the list answers the
    /// eleven tools the protocol publishes.
    #[test]
    fn three_posts_serve_a_whole_conversation() {
        let (addr, face, stop) = opened();
        let (code, answer) = answered(addr, INITIALIZE);
        assert_eq!(code, 200);
        assert!(answer.get("error").is_none(), "{answer}");
        assert_eq!(
            answer["result"]["protocolVersion"], "2025-03-26",
            "{answer}"
        );

        let (code, answer) = answered(addr, LIST);
        assert_eq!(code, 200);
        let tools = answer["result"]["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 11, "{} tools", tools.len());

        let (code, answer) = answered(addr, DESCRIBE);
        assert_eq!(code, 200);
        assert_eq!(answer["result"]["isError"], false, "{answer}");
        assert_eq!(
            answer["result"]["structuredContent"]["id"], "http-face",
            "{answer}"
        );
        close(face, &stop);
    }

    /// TEST ②: a message that asks for no answer is `204`, and carries no
    /// body and no length — the one status that must not have either.
    #[test]
    fn a_message_that_asks_for_no_answer_is_204() {
        let (addr, face, stop) = opened();
        let (code, head, body) = post(
            addr,
            r#"{"jsonrpc":"2.0","method":"notifications/initialized","params":{}}"#,
        );
        assert_eq!(code, 204, "{head}");
        assert!(body.is_empty(), "{body}");
        assert!(!head.contains("Content-Length"), "{head}");
        assert!(!head.contains("Content-Type"), "{head}");
        close(face, &stop);
    }

    /// TEST ③: an array is not a message, and the wire says so — carried as
    /// a plain 200, because the transport itself worked.
    #[test]
    fn a_batch_is_the_wires_invalid_request_not_the_faces() {
        let (addr, face, stop) = opened();
        let (code, answer) = answered(addr, r#"[{"jsonrpc":"2.0","id":1,"method":"tools/list"}]"#);
        assert_eq!(code, 200);
        assert_eq!(answer["error"]["code"], -32600, "{answer}");
        close(face, &stop);
    }

    /// TEST ④: the transport answers its own mistakes with its own statuses,
    /// and leaves the protocol's to the wire.
    #[test]
    fn the_transport_answers_its_own_mistakes() {
        let (addr, face, stop) = opened();
        let (code, _, body) = get(addr, "/health");
        assert_eq!(code, 200);
        assert_eq!(body, "ok\n");

        let (code, head, _) = get(addr, "/mcp");
        assert_eq!(code, 405, "{head}");
        assert!(head.contains("Allow: POST"), "{head}");

        let (code, _, _) = exchange(
            addr,
            "POST /elsewhere HTTP/1.1\r\nHost: midori\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        );
        assert_eq!(code, 404);

        let (code, _, _) = exchange(addr, "NONSENSE\r\n\r\n");
        assert_eq!(code, 400);

        let nine_mib = 9 * 1024 * 1024;
        let (code, _, _) = exchange(
            addr,
            &format!(
                "POST /mcp HTTP/1.1\r\nHost: midori\r\nContent-Length: {nine_mib}\r\nConnection: close\r\n\r\n"
            ),
        );
        assert_eq!(code, 413);
        close(face, &stop);
    }

    /// TEST ④'s second half: a header is read by its name, however it is
    /// spelled — the conventional `Content-Length` and the lower-case
    /// `content-length` of a connector that writes its own headers are read
    /// the same, and either way the body arrives whole and the answer is the
    /// wire's, not a parse error. (MUT anchor: matching the header names
    /// case-sensitively turns the canonical spelling into an unread body and
    /// goes red here.)
    #[test]
    fn headers_are_read_by_name_regardless_of_case() {
        let (addr, face, stop) = opened();
        for spelling in ["Content-Length", "content-length"] {
            let body = INITIALIZE;
            let raw = format!(
                "POST /mcp HTTP/1.1\r\nhost: midori\r\n{spelling}: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            let (code, head, answered) = exchange(addr, &raw);
            assert_eq!(code, 200, "{spelling}: {head}");
            assert!(
                head.contains("Content-Type: application/json"),
                "the answer is JSON, in {head}"
            );
            let answer: Value = serde_json::from_str(&answered).unwrap();
            assert!(
                answer.get("error").is_none(),
                "{spelling} was not read: {answer}"
            );
            assert_eq!(answer["result"]["protocolVersion"], "2025-03-26");
        }
        close(face, &stop);
    }

    /// TEST ⑤, and the mutation it exists to catch: one server per listener,
    /// not per request. The `initialize` of the first connection puts the
    /// *face* on the older semantics, and the second connection's POST —
    /// with no `_meta`, as the older semantics speak — is served, not
    /// refused with the stateless `-32602`. A face that made its server per
    /// request (the mutation: `wire::Server::new()` inside the POST route)
    /// turns this second answer into `-32602` and goes red here.
    #[test]
    fn the_second_post_still_speaks_the_first_ones_era() {
        let (addr, face, stop) = opened();
        let (code, answer) = answered(addr, INITIALIZE);
        assert_eq!(code, 200);
        assert!(answer.get("error").is_none(), "{answer}");

        let (code, answer) = answered(addr, DESCRIBE);
        assert_eq!(code, 200);
        assert!(
            answer.get("error").is_none(),
            "the era did not hold across connections: {answer}"
        );
        assert_eq!(answer["result"]["isError"], false, "{answer}");
        close(face, &stop);
    }

    /// TEST ⑥: an address that is not loopback is refused before anything
    /// listens, with the words that say why — and loopback binds, reading
    /// port 0 back as the port taken.
    #[test]
    fn a_face_off_this_machine_is_refused_before_it_listens() {
        let live = Arc::new(LiveScene::new(SceneDocument::parse(SCENE).unwrap()));
        let stop = Arc::new(AtomicBool::new(false));

        let error = spawn_http(&live, &stop, "0.0.0.0:3023").unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput, "{error}");
        assert!(error.to_string().contains("loopback"), "{error}");

        // TEST-NET-3: an address that would bind, and is not this machine's.
        let error = spawn_http(&live, &stop, "192.0.2.1:3023").unwrap_err();
        assert!(error.to_string().contains("loopback"), "{error}");

        let face = spawn_http(&live, &stop, "127.0.0.1:0").unwrap();
        assert!(face.addr.ip().is_loopback(), "{}", face.addr);
        assert_ne!(face.addr.port(), 0, "{}", face.addr);
        close(face, &stop);
    }

    /// A connection the face closed is closed: a second exchange on it finds
    /// nothing listening inside and fails, which is what one POST per
    /// connection means to the caller.
    #[test]
    fn every_answer_closes_its_connection() {
        let (addr, face, stop) = opened();
        let mut stream = TcpStream::connect(addr).unwrap();
        stream
            .write_all(
                format!(
                    "POST /mcp HTTP/1.1\r\nHost: midori\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{LIST}",
                    LIST.len()
                )
                .as_bytes(),
            )
            .unwrap();
        let mut whole = Vec::new();
        stream.read_to_end(&mut whole).unwrap();
        assert!(!whole.is_empty(), "the answer arrived");
        // The face half-closed nothing: the whole socket is down.
        let mut again = Vec::new();
        let second = stream.read_to_end(&mut again).unwrap();
        assert_eq!(second, 0, "the connection ended: {again:?}");
        let _ = stream.shutdown(Shutdown::Both);
        close(face, &stop);
    }

    /// A face bound to a real port is reachable on `127.0.0.1`, which is
    /// what the binary does with a flag value that names one.
    #[test]
    fn a_named_loopback_address_binds_where_it_names() {
        let live = Arc::new(LiveScene::new(SceneDocument::parse(SCENE).unwrap()));
        let stop = Arc::new(AtomicBool::new(false));
        let port = {
            let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
            listener.local_addr().unwrap().port()
        };
        let face = spawn_http(&live, &stop, &format!("127.0.0.1:{port}")).unwrap();
        assert_eq!(face.addr.port(), port, "{}", face.addr);
        let (code, _, body) = get(face.addr, "/health");
        assert_eq!(code, 200);
        assert_eq!(body, "ok\n");
        close(face, &stop);
    }
}
