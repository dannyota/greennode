use std::collections::VecDeque;
use std::net::{SocketAddr, TcpListener};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};
use std::thread::{self, JoinHandle};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::oneshot;
use tokio_rustls::{
    TlsAcceptor,
    rustls::{ServerConfig, pki_types::PrivatePkcs8KeyDer},
};

pub enum Response {
    Http {
        status: String,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
    },
    Raw(Vec<u8>),
    RawClose(Vec<u8>),
    Close,
    ResetMidBody(oneshot::Sender<()>),
    ResetResponseBody {
        head: Vec<u8>,
        reset: oneshot::Receiver<()>,
    },
    Stall(oneshot::Sender<()>, usize),
    StallBeforeHead(oneshot::Sender<()>),
    ObserveStall {
        head: Vec<u8>,
        sent: oneshot::Sender<()>,
        eof: oneshot::Sender<bool>,
    },
    #[cfg(test)]
    Gated {
        ready: oneshot::Sender<()>,
        proceed: oneshot::Receiver<()>,
        response: Vec<u8>,
    },
    Fragment {
        first: oneshot::Sender<()>,
        proceed: oneshot::Receiver<()>,
        last: oneshot::Sender<bool>,
    },
}

pub struct Server {
    pub root_der: rustls::pki_types::CertificateDer<'static>,
    pub origin: String,
    pub address: SocketAddr,
    fixture: (SocketAddr, rustls::pki_types::CertificateDer<'static>),
    requests: Arc<AtomicUsize>,
    connections: Arc<AtomicUsize>,
    protocol: Arc<AtomicUsize>,
    heads: Arc<Mutex<Vec<Vec<u8>>>>,
    bodies: Arc<Mutex<Vec<Vec<u8>>>>,
    shutdown: Option<oneshot::Sender<()>>,
    thread: Option<JoinHandle<()>>,
}

impl Server {
    #[cfg(test)]
    pub(crate) fn oversized(status: &str) -> Response {
        let size = (8 << 20) + 1;
        let mut bytes =
            format!("HTTP/1.1 {status}\r\nTransfer-Encoding: chunked\r\n\r\n{size:x}\r\n")
                .into_bytes();
        bytes.resize(bytes.len() + size, b' ');
        bytes.extend_from_slice(b"\r\n0\r\n\r\n");
        Response::RawClose(bytes)
    }

    pub fn start(responses: Vec<Response>) -> Self {
        Self::start_inner(|_| responses, None, None)
    }

    #[cfg(test)]
    pub(crate) fn start_stopping_after(responses: Vec<Response>, count: usize) -> Self {
        Self::start_inner(|_| responses, Some(count), None)
    }

    #[cfg(test)]
    pub(crate) fn start_with(responses: impl FnOnce(SocketAddr) -> Vec<Response>) -> Self {
        Self::start_inner(responses, None, None)
    }

    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub fn start_with_probes(
        responses: Vec<Response>,
        caller_path: &str,
        caller: &str,
        project: Option<(&str, &str)>,
    ) -> Self {
        let mut probes = vec![(caller_path.to_owned(), caller.as_bytes().to_vec())];
        if let Some((path, body)) = project {
            probes.push((path.to_owned(), body.as_bytes().to_vec()));
        }
        Self::start_inner(|_| responses, None, Some(probes))
    }

    #[expect(
        clippy::disallowed_methods,
        reason = "RFC 9110 sections 5.1 and 7.6.1 define ASCII HTTP fields and tokens"
    )]
    fn start_inner(
        responses: impl FnOnce(SocketAddr) -> Vec<Response>,
        stop_after: Option<usize>,
        probes: Option<Vec<(String, Vec<u8>)>>,
    ) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let address = listener.local_addr().unwrap();
        let rcgen::CertifiedKey { cert, signing_key } =
            rcgen::generate_simple_self_signed(vec!["localhost".into(), address.ip().to_string()])
                .unwrap();
        let mut config = ServerConfig::builder()
            .with_no_client_auth()
            .with_single_cert(
                vec![cert.der().clone()],
                PrivatePkcs8KeyDer::from(signing_key.serialize_der()).into(),
            )
            .unwrap();
        config.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
        let root_der = cert.der().clone();
        let requests = Arc::new(AtomicUsize::new(0));
        let connections = Arc::new(AtomicUsize::new(0));
        let request_count = Arc::clone(&requests);
        let connection_count = Arc::clone(&connections);
        let protocol = Arc::new(AtomicUsize::new(0));
        let protocol_count = Arc::clone(&protocol);
        let heads = Arc::new(Mutex::new(Vec::new()));
        let request_heads = Arc::clone(&heads);
        let bodies = Arc::new(Mutex::new(Vec::new()));
        let request_bodies = Arc::clone(&bodies);
        let responses = Arc::new(Mutex::new(VecDeque::from(responses(address))));
        let probes = Arc::new(probes.unwrap_or_default());
        let (shutdown, mut stop) = oneshot::channel();
        let thread = thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            runtime.block_on(async move {
                let mut listener = Some(tokio::net::TcpListener::from_std(listener).unwrap());
                let (stop_accept, mut stop_accept_rx) = tokio::sync::mpsc::unbounded_channel::<oneshot::Sender<()>>();
                let acceptor = TlsAcceptor::from(Arc::new(config));
                let mut tasks = tokio::task::JoinSet::new();
                loop {
                    tokio::select! {
                        _ = &mut stop => break,
                        Some(ack) = stop_accept_rx.recv() => {
                            drop(listener.take());
                            let _ = ack.send(());
                        },
                        result = async { listener.as_ref().unwrap().accept().await }, if listener.is_some() => {
                            let (stream, _) = result.unwrap();
                            connection_count.fetch_add(1, Ordering::SeqCst);
                            let acceptor = acceptor.clone();
                            let responses = Arc::clone(&responses);
                            let probes = Arc::clone(&probes);
                            let requests = Arc::clone(&request_count);
                            let protocol = Arc::clone(&protocol_count);
                            let request_heads = Arc::clone(&request_heads);
                            let request_bodies = Arc::clone(&request_bodies);
                            let stop_accept = stop_accept.clone();
                            tasks.spawn(async move {
                                let timeout = std::time::Duration::from_secs(60);
                                let Ok(Ok(mut stream)) = tokio::time::timeout(timeout, acceptor.accept(stream)).await else { return; };
                                let negotiated = match stream.get_ref().1.alpn_protocol() { Some(b"h2") => 3, Some(b"http/1.1") => 2, _ => 1 };
                                protocol.store(negotiated, Ordering::SeqCst);
                                loop {
                                    let keep_open = tokio::time::timeout(timeout, async {
                                        let mut head = Vec::new();
                                        while !head.ends_with(b"\r\n\r\n") {
                                            let mut byte = [0];
                                            if stream.read_exact(&mut byte).await.is_err() { return false; }
                                            head.push(byte[0]);
                                            if head.len() > 65536 { return false; }
                                        }
                                        request_heads.lock().unwrap().push(head.clone());
                                        let text = String::from_utf8_lossy(&head);
                                        let length = text.lines().filter_map(|line| line.split_once(':')).find_map(|(key, value)| {
                                            if key.eq_ignore_ascii_case("content-length") { value.trim().parse::<usize>().ok() } else { None }
                                        }).unwrap_or(0);
                                        if length > 8 * 1024 * 1024 { return false; }
                                        let request_line = text.lines().next().unwrap_or("");
                                        let path = request_line.strip_prefix("GET ").and_then(|line| line.split_once(' ')).map(|(path, _)| path);
                                        let probe = path.and_then(|path| probes.iter().find(|(expected, _)| expected == path));
                                        let response = probe.map(|(_, body)| Response::Http {
                                            status: "200 OK".into(),
                                            headers: vec![("Content-Length".into(), body.len().to_string())],
                                            body: body.clone(),
                                        }).or_else(|| responses.lock().unwrap().pop_front());
                                        let Some(response) = response else { return false; };
                                        let response = match response {
                                            Response::ResetMidBody(notify) => {
                                                let mut byte = [0];
                                                if stream.read_exact(&mut byte).await.is_err() { return false; }
                                                if stream.get_ref().0.set_zero_linger().is_err() { return false; }
                                                let _ = notify.send(());
                                                return false;
                                            }
                                            response => response,
                                        };
                                        let mut body = vec![0; length];
                                        if stream.read_exact(&mut body).await.is_err() { return false; }
                                        request_bodies.lock().unwrap().push(body);
                                        let count = requests.fetch_add(1, Ordering::SeqCst) + 1;
                                        let final_response = stop_after == Some(count);
                                        if final_response {
                                            let (ack, done) = oneshot::channel();
                                            if stop_accept.send(ack).is_err() || done.await.is_err() { return false; }
                                        }
                                        let mut close = final_response;
                                        let bytes = match response {
                                            Response::ResetMidBody(_) => unreachable!(),
                                            Response::ResetResponseBody { head, reset } => {
                                                if stream.write_all(&head).await.is_err() || stream.flush().await.is_err() { return false; }
                                                if reset.await.is_ok() { let _ = stream.get_ref().0.set_zero_linger(); }
                                                return false;
                                            }
                                            #[cfg(test)]
                                            Response::Gated { ready, proceed, response } => {
                                                let _ = ready.send(());
                                                if proceed.await.is_err() { return false; }
                                                response
                                            }
                                            Response::Fragment { first, proceed, last } => {
                                                if stream.write_all(b"HTTP/1.1 401 Unauthorized\r\nTransfer-Encoding: chunked\r\nTrailer: X-Trailer\r\n\r\n3\r\nabc\r\n").await.is_err() || stream.flush().await.is_err() { return false; }
                                                let _ = first.send(());
                                                if proceed.await.is_err() { return false; }
                                                let written = stream.write_all(b"1\r\nd\r\n0\r\nX-Trailer: done\r\n\r\n").await.is_ok() && stream.flush().await.is_ok();
                                                let _ = last.send(written);
                                                return false;
                                            }
                                            Response::ObserveStall { head, sent, eof } => {
                                                if stream.write_all(&head).await.is_err() || stream.flush().await.is_err() { return false; }
                                                let _ = sent.send(());
                                                let mut byte = [0];
                                                let result = stream.read(&mut byte).await;
                                                let _ = eof.send(matches!(result, Ok(0)) || matches!(result, Err(ref e) if matches!(e.kind(), std::io::ErrorKind::UnexpectedEof | std::io::ErrorKind::ConnectionReset)));
                                                return false;
                                            }
                                            Response::Close => return false,
                                            Response::StallBeforeHead(started) => {
                                                let _ = started.send(());
                                                std::future::pending::<()>().await;
                                                return false;
                                            }
                                            Response::Stall(started, length) => {
                                                if stream.write_all(format!("HTTP/1.1 200 OK\r\nContent-Length: {length}\r\n\r\n").as_bytes()).await.is_err() || stream.flush().await.is_err() { return false; }
                                                let _ = started.send(());
                                                std::future::pending::<()>().await;
                                                return false;
                                            }
                                            Response::RawClose(bytes) => {
                                                let _ = stream.write_all(&bytes).await;
                                                let _ = stream.flush().await;
                                                return false;
                                            }
                                            Response::Raw(bytes) => bytes,
                                            Response::Http { status, headers, body } => {
                                                let mut bytes = format!("HTTP/1.1 {status}\r\n").into_bytes();
                                                for (name, value) in headers {
                                                    close |= (name.eq_ignore_ascii_case("content-length")
                                                        && value.parse::<usize>().is_ok_and(|length| length > body.len()))
                                                        || (name.eq_ignore_ascii_case("connection")
                                                            && value.eq_ignore_ascii_case("close"));
                                                    bytes.extend_from_slice(format!("{name}: {value}\r\n").as_bytes());
                                                }
                                                if final_response { bytes.extend_from_slice(b"Connection: close\r\n"); }
                                                bytes.extend_from_slice(b"\r\n");
                                                bytes.extend_from_slice(&body);
                                                bytes
                                            }
                                        };
                                        if stream.write_all(&bytes).await.is_err() || stream.flush().await.is_err() { return false; }
                                        !close
                                    }).await.unwrap_or(false);
                                    if !keep_open { return; }
                                }
                            });
                        }
                    }
                }
                tasks.shutdown().await;
            });
        });
        Self {
            fixture: (address, root_der.clone()),
            root_der,
            origin: format!("https://localhost:{}", address.port()),
            address,
            requests,
            connections,
            protocol,
            heads,
            bodies,
            shutdown: Some(shutdown),
            thread: Some(thread),
        }
    }
    pub(crate) fn fixture(&self) -> (SocketAddr, &rustls::pki_types::CertificateDer<'static>) {
        (self.fixture.0, &self.fixture.1)
    }
    pub fn heads(&self) -> Vec<Vec<u8>> {
        self.heads.lock().unwrap().clone()
    }
    pub fn bodies(&self) -> Vec<Vec<u8>> {
        self.bodies.lock().unwrap().clone()
    }
    pub fn protocol(&self) -> usize {
        self.protocol.load(Ordering::SeqCst)
    }
    pub fn connections(&self) -> usize {
        self.connections.load(Ordering::SeqCst)
    }
    pub fn requests(&self) -> usize {
        self.requests.load(Ordering::SeqCst)
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        if let Some(stop) = self.shutdown.take() {
            let _ = stop.send(());
        }
        if let Some(thread) = self.thread.take() {
            thread.join().unwrap();
        }
    }
}
