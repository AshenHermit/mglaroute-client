//! Loopback credential-injecting relay for the desktop system proxy.
//!
//! WinInet (`ProxyServer` registry) and GNOME `gsettings` cannot reliably send
//! `Proxy-Authorization` from credentials embedded in the proxy URL. The OS
//! proxy therefore points at this unauthenticated loopback listener, which
//! forwards every HTTP CONNECT/request to the authenticated xray `mixed`
//! inbound with a `Proxy-Authorization: Basic` header. Credentials stay in
//! process memory; they never enter the registry, environment or logs.

use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use base64::Engine;

const READ_TIMEOUT: Duration = Duration::from_secs(30);

struct RelayState {
    stop: AtomicBool,
    target_port: u16,
    auth_header: Vec<u8>,
}

/// Bound loopback relay that injects Basic proxy auth into every request.
/// Dropping it signals the accept loop to exit.
pub struct AuthRelay {
    addr: SocketAddr,
    state: Arc<RelayState>,
    handle: Option<thread::JoinHandle<()>>,
}

impl AuthRelay {
    /// Bind an ephemeral loopback port and start forwarding to the
    /// authenticated xray `mixed` inbound on `target_port`.
    pub fn start(target_port: u16, username: &str, password: &str) -> io::Result<Self> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        listener.set_nonblocking(true)?;
        let addr = listener.local_addr()?;
        let encoded = base64::engine::general_purpose::STANDARD
            .encode(format!("{username}:{password}"));
        let state = Arc::new(RelayState {
            stop: AtomicBool::new(false),
            target_port,
            auth_header: format!("Proxy-Authorization: Basic {encoded}\r\n").into_bytes(),
        });
        let loop_state = Arc::clone(&state);
        let handle = thread::spawn(move || accept_loop(listener, loop_state));
        Ok(Self {
            addr,
            state,
            handle: Some(handle),
        })
    }

    /// Stable `127.0.0.1:<port>` OS proxy server string.
    pub fn server(&self) -> String {
        format!("127.0.0.1:{}", self.addr.port())
    }
}

impl Drop for AuthRelay {
    fn drop(&mut self) {
        self.state.stop.store(true, Ordering::Release);
        // Wake the accept loop with a loopback connection; set_nonblocking
        // avoids blocking forever on a stopped relay.
        let _ = TcpStream::connect(self.addr);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn accept_loop(listener: TcpListener, state: Arc<RelayState>) {
    loop {
        match listener.accept() {
            Ok((stream, _)) => {
                let relay = Arc::clone(&state);
                let _ = thread::Builder::new()
                    .name("mglaroute-proxy-relay".into())
                    .spawn(move || serve_client(stream, &relay));
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                if state.stop.load(Ordering::Acquire) {
                    return;
                }
                thread::sleep(Duration::from_millis(20));
            }
            Err(_) => {
                if state.stop.load(Ordering::Acquire) {
                    return;
                }
                thread::sleep(Duration::from_millis(20));
            }
        }
    }
}

fn serve_client(mut client: TcpStream, state: &RelayState) {
    let _ = client.set_read_timeout(Some(READ_TIMEOUT));
    let mut first = [0u8; 8192];
    let read = match client.read(&mut first) {
        Ok(0) | Err(_) => return,
        Ok(read) => read,
    };
    let header_end = match find_header_end(&first[..read]) {
        Some(end) => end,
        None => return,
    };
    let mut upstream = match TcpStream::connect(("127.0.0.1", state.target_port)) {
        Ok(stream) => stream,
        Err(_) => return,
    };
    let _ = upstream.set_read_timeout(Some(READ_TIMEOUT));
    let mut request = Vec::with_capacity(read + state.auth_header.len());
    // Insert the auth header after the request line, before other headers.
    let line_end = match first[..header_end]
        .windows(2)
        .position(|window| window == b"\r\n")
    {
        Some(pos) => pos + 2,
        None => return,
    };
    request.extend_from_slice(&first[..line_end]);
    request.extend_from_slice(&state.auth_header);
    request.extend_from_slice(&first[line_end..read]);
    if upstream.write_all(&request).is_err() {
        return;
    }
    let _ = bidirectional_copy(client, upstream);
}

fn find_header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|window| window == b"\r\n\r\n").map(|pos| pos + 4)
}

fn bidirectional_copy(client: TcpStream, upstream: TcpStream) -> io::Result<()> {
    let mut downstream = client.try_clone()?;
    let mut up_read = upstream.try_clone()?;
    let client_to_upstream = thread::spawn(move || {
        let mut up = upstream;
        io::copy(&mut downstream, &mut up)
    });
    let mut client_write = client;
    let upstream_to_client = io::copy(&mut up_read, &mut client_write);
    let _ = client_to_upstream.join();
    upstream_to_client.map(|_| ())
}

/// Base64 header value for `Proxy-Authorization: Basic`, exposed for tests.
#[cfg(test)]
fn basic_auth_header(username: &str, password: &str) -> String {
    let encoded =
        base64::engine::general_purpose::STANDARD.encode(format!("{username}:{password}"));
    format!("Proxy-Authorization: Basic {encoded}\r\n")
}

#[cfg(test)]
mod tests {
    use super::{basic_auth_header, find_header_end, AuthRelay};
    use std::io::{Read, Write};
    use std::net::TcpListener;

    #[test]
    fn auth_header_uses_standard_basic_encoding() {
        assert_eq!(basic_auth_header("u", "p"), "Proxy-Authorization: Basic dTpw\r\n");
    }

    #[test]
    fn header_end_detects_crlf_crlf() {
        assert_eq!(find_header_end(b"GET / HTTP/1.1\r\n\r\nbody"), Some(18));
        assert_eq!(find_header_end(b"GET / HTTP/1.1\r\n"), None);
    }

    #[test]
    fn relay_injects_proxy_authorization_before_forwarding() {
        let target = TcpListener::bind(("127.0.0.1", 0)).expect("bind target");
        let target_port = target.local_addr().expect("addr").port();
        let relay = AuthRelay::start(target_port, "user", "secret").expect("relay");
        assert!(
            relay.server().starts_with("127.0.0.1:"),
            "OS proxy must stay on loopback"
        );
        let peer = std::thread::spawn(move || {
            let (mut upstream, _) = target.accept().expect("accept");
            let mut buf = [0u8; 1024];
            let n = upstream.read(&mut buf).expect("read");
            upstream
                .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
                .expect("write");
            String::from_utf8_lossy(&buf[..n]).into_owned()
        });
        let mut client = std::net::TcpStream::connect(relay.server()).expect("connect relay");
        client
            .write_all(b"CONNECT example.com:443 HTTP/1.1\r\nHost: example.com:443\r\n\r\n")
            .expect("write request");
        let mut response = [0u8; 128];
        client.read(&mut response).expect("read response");
        let received = peer.join().expect("peer");
        assert!(
            received.contains("Proxy-Authorization: Basic dXNlcjpzZWNyZXQ="),
            "relay must inject Basic auth: {received}"
        );
        assert!(
            received.contains("CONNECT example.com:443 HTTP/1.1\r\n"),
            "request line must be preserved"
        );
    }
}
