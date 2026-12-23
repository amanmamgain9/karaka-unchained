//! A fake HTTP server on localhost, so the provider is tested without
//! DeepSeek or any network, as `karaka-anthropic`'s HTTP tests are.

#![allow(dead_code)]

use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

/// What the server does with one request, once it has read it.
#[derive(Clone)]
pub enum Reply {
    /// Writes these bytes and closes the connection.
    Respond(String),
    /// Writes these bytes and then holds the connection open, silent.
    Stall(String),
    /// Reads the request and never answers.
    Hang,
}

/// One request the server read.
#[derive(Clone, Debug)]
pub struct Received {
    /// The request line, such as `POST /v1/messages HTTP/1.1`.
    pub line: String,
    /// Lower-cased names, values as sent.
    pub headers: Vec<(String, String)>,
    pub body: String,
}

impl Received {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }

    pub fn json(&self) -> serde_json::Value {
        serde_json::from_str(&self.body).expect("the body is JSON")
    }
}

/// A server answering every request with what `reply` gives for it.
pub struct FakeServer {
    pub address: SocketAddr,
    received: Arc<Mutex<Vec<Received>>>,
    connections: Arc<AtomicUsize>,
}

impl FakeServer {
    pub async fn start(reply: impl Fn(&Received) -> Reply + Send + Sync + 'static) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let address = listener.local_addr().expect("address");
        let received = Arc::new(Mutex::new(Vec::new()));
        let connections = Arc::new(AtomicUsize::new(0));
        let reply = Arc::new(reply);
        let (log, count) = (Arc::clone(&received), Arc::clone(&connections));
        tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    return;
                };
                count.fetch_add(1, Ordering::SeqCst);
                let (log, reply) = (Arc::clone(&log), Arc::clone(&reply));
                tokio::spawn(async move {
                    let Some(request) = read_request(&mut socket).await else {
                        return;
                    };
                    let answer = reply(&request);
                    log.lock().unwrap().push(request);
                    match answer {
                        Reply::Respond(bytes) => {
                            let _ = socket.write_all(bytes.as_bytes()).await;
                            let _ = socket.shutdown().await;
                        }
                        Reply::Stall(bytes) => {
                            let _ = socket.write_all(bytes.as_bytes()).await;
                            std::future::pending::<()>().await;
                        }
                        Reply::Hang => std::future::pending::<()>().await,
                    }
                });
            }
        });
        Self {
            address,
            received,
            connections,
        }
    }

    /// A server answering every request with `response`.
    pub async fn always(response: String) -> Self {
        Self::start(move |_| Reply::Respond(response.clone())).await
    }

    /// `http://127.0.0.1:<port>` and `path`.
    pub fn url(&self, path: &str) -> String {
        format!("http://{}{path}", self.address)
    }

    pub fn received(&self) -> Vec<Received> {
        self.received.lock().unwrap().clone()
    }

    /// How many connections it accepted.
    pub fn connections(&self) -> usize {
        self.connections.load(Ordering::SeqCst)
    }
}

/// Reads one request: up to the end of the headers, then as many bytes of
/// body as `content-length` says. `None` if the client hung up first.
async fn read_request(socket: &mut TcpStream) -> Option<Received> {
    let mut bytes = Vec::new();
    let mut chunk = [0; 4096];
    let mut head_end = None;
    let mut total = None;
    loop {
        if head_end.is_none()
            && let Some(end) = bytes.windows(4).position(|window| window == b"\r\n\r\n")
        {
            let head = String::from_utf8_lossy(&bytes[..end]).to_lowercase();
            let length = head
                .lines()
                .find_map(|line| line.strip_prefix("content-length:"))
                .map_or(0, |value| value.trim().parse().expect("a number"));
            head_end = Some(end);
            total = Some(end + 4 + length);
        }
        if let (Some(end), Some(total)) = (head_end, total)
            && bytes.len() >= total
        {
            let head = String::from_utf8_lossy(&bytes[..end]).into_owned();
            let mut lines = head.split("\r\n");
            let line = lines.next().unwrap_or_default().to_owned();
            let headers = lines
                .filter_map(|line| line.split_once(':'))
                .map(|(name, value)| (name.trim().to_lowercase(), value.trim().to_owned()))
                .collect();
            let body = String::from_utf8_lossy(&bytes[end + 4..total]).into_owned();
            return Some(Received {
                line,
                headers,
                body,
            });
        }
        let read = socket.read(&mut chunk).await.ok()?;
        if read == 0 {
            return None;
        }
        bytes.extend_from_slice(&chunk[..read]);
    }
}

/// An HTTP/1.1 response that closes the connection after `body`.
pub fn http_response(status: &str, headers: &[(&str, &str)], body: &str) -> String {
    let mut response = format!("HTTP/1.1 {status}\r\n");
    for (name, value) in headers {
        response.push_str(&format!("{name}: {value}\r\n"));
    }
    response.push_str(&format!(
        "content-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    ));
    response
}

/// A JSON response with `status`.
pub fn json_response(status: &str, body: &serde_json::Value) -> String {
    http_response(
        status,
        &[("content-type", "application/json")],
        &body.to_string(),
    )
}

/// The head of a JSON response promising `length` bytes, and only `sent`
/// of them, for a body that never finishes.
pub fn partial_response(status: &str, length: usize, sent: &str) -> String {
    format!(
        "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {length}\r\n\r\n{sent}"
    )
}
