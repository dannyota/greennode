use super::*;
use crate::{
    TestClock,
    wire::test_server::{Response as Script, Server},
};
use http::{HeaderValue, StatusCode};
use sha2::{Digest, Sha256};
use time::macros::datetime;

fn pair() -> (Secret, Secret) {
    (
        Secret::new("toy-access-id"),
        Secret::new("toy-signing-secret"),
    )
}

fn sender(server: &Server, clock: TestClock, timeout: Duration) -> Sender {
    let (access, secret) = pair();
    Sender::loopback(server, access, secret, timeout, Arc::new(clock)).unwrap()
}

fn request<'a>(path: &'a str, query: &'a [(&'a str, &'a str)]) -> Request<'a> {
    Request {
        method: Method::GET,
        path,
        query,
        headers: HeaderMap::new(),
        payload: Payload::Empty,
    }
}

#[test]
fn sigv4_matches_published_get_and_canonical_query_vectors() {
    let access = Secret::new("AKIAIOSFODNN7EXAMPLE");
    let secret = Secret::new("wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY");
    let signing = sign::Signing {
        region: "us-east-1",
        access_key: &access,
        secret_key: &secret,
        now: datetime!(2013-05-24 00:00 UTC),
    };
    for (uri, range, expected) in [
        (
            "https://examplebucket.s3.amazonaws.com/test.txt",
            true,
            "f0e8bdb87c964420e857bd35b5d6ed310bd44f0170aba48dd91039c6036bdb41",
        ),
        (
            "https://examplebucket.s3.amazonaws.com/?max-keys=2&prefix=J",
            false,
            "34b48302e7b5fa45bde8084f4b7868a86f0a534bc59db6670ed5711ef69dc6f7",
        ),
    ] {
        let mut headers = HeaderMap::new();
        if range {
            headers.insert(http::header::RANGE, HeaderValue::from_static("bytes=0-9"));
        }
        let signature = signing
            .apply(
                &Method::GET,
                &uri.parse().unwrap(),
                &mut headers,
                &Sha256::digest([]).into(),
            )
            .unwrap();
        assert!(
            signature.expose_secret() == expected,
            "published signature differs"
        );
        let header = headers.get(http::header::AUTHORIZATION).unwrap();
        assert!(header.is_sensitive());
        assert!(header.as_bytes().ends_with(expected.as_bytes()));
    }
}

#[tokio::test]
async fn signed_target_is_sent_verbatim_and_statuses_do_not_resend() {
    let server = Server::start(vec![
        Script::Raw(b"HTTP/1.1 307 Temporary Redirect\r\nLocation: /redirected\r\nContent-Length: 0\r\n\r\n".to_vec()),
        Script::Raw(b"HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\n\r\n".to_vec()),
        Script::Raw(b"HTTP/1.1 429 Too Many Requests\r\nContent-Length: 0\r\n\r\n".to_vec()),
        Script::Close,
    ]);
    let clock = TestClock::new(datetime!(2025-01-02 12:00 UTC));
    let sender = sender(&server, clock, Duration::from_secs(300));
    let (ctx, _) = RequestContext::new();
    let query = [
        ("z", "/"),
        ("z", " "),
        ("a", "é/猫 %2F+/?#&="),
        ("empty", ""),
    ];
    for (index, expected) in [
        StatusCode::TEMPORARY_REDIRECT,
        StatusCode::UNAUTHORIZED,
        StatusCode::TOO_MANY_REQUESTS,
    ]
    .into_iter()
    .enumerate()
    {
        let mut reply = sender
            .send(&ctx, request("/bucket//./a/../é %2F?#", &query))
            .await
            .unwrap();
        assert_eq!(reply.observed_status(), expected);
        assert!(reply.read(0).await.is_ok());
        assert_eq!(server.requests(), index + 1);
        let heads = server.heads();
        assert!(heads[index].starts_with(b"GET /bucket//./a/../%C3%A9%20%252F%3F%23?a=%C3%A9%2F%E7%8C%AB%20%252F%2B%2F%3F%23%26%3D&empty=&z=%20&z=%2F HTTP/1.1\r\n"));
        assert!(
            heads[index]
                .windows(b"authorization: AWS4-HMAC-SHA256".len())
                .any(|part| part == b"authorization: AWS4-HMAC-SHA256")
        );
    }
    assert!(sender.send(&ctx, request("/bucket", &[])).await.is_err());
    assert_eq!(server.requests(), 4);
    assert_eq!(server.connections(), 4);
}

#[tokio::test]
async fn bodyless_deadline_includes_header_wait_and_respects_caller() {
    for limit in [5, 30] {
        let (ready, seen) = tokio::sync::oneshot::channel();
        let server = Server::start(vec![Script::StallBeforeHead(ready)]);
        let clock = TestClock::new(datetime!(2025-01-02 12:00 UTC));
        let sender = sender(&server, clock.clone(), Duration::from_secs(300));
        let (ctx, _) = RequestContext::new();
        let ctx = ctx.child_with_deadline(
            clock.monotonic_now() + Duration::from_secs(if limit == 5 { 5 } else { 60 }),
        );
        let send = sender.send(&ctx, request("/bucket", &[]));
        let advance = async {
            seen.await.unwrap();
            clock.advance(Duration::from_secs(limit));
        };
        let (outcome, ()) = tokio::join!(send, advance);
        assert!(outcome.is_err_and(|error| error.error.has_identity(ErrorClass::DeadlineExceeded)));
        assert_eq!(server.requests(), 1);
    }
}

#[tokio::test]
async fn body_is_bounded_at_and_across_chunk_boundaries() {
    let exact = Script::Raw(b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\n1234".to_vec());
    let chunked = Script::Raw(
        b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n3\r\n123\r\n2\r\n45\r\n0\r\n\r\n"
            .to_vec(),
    );
    let server = Server::start(vec![exact, chunked]);
    let clock = TestClock::new(datetime!(2025-01-02 12:00 UTC));
    let sender = sender(&server, clock, Duration::from_secs(300));
    let (ctx, _) = RequestContext::new();
    let mut reply = sender.send(&ctx, request("/bucket", &[])).await.unwrap();
    assert!(reply.read(4).await.is_ok_and(|body| body == b"1234"));
    let mut reply = sender.send(&ctx, request("/bucket", &[])).await.unwrap();
    assert!(matches!(reply.read(4).await, Err(ReadFailure::TooLarge)));
}

#[tokio::test]
async fn streamed_request_waits_for_its_operation_deadline_and_reports_dispatch() {
    let (ready, seen) = tokio::sync::oneshot::channel();
    let server = Server::start(vec![Script::StallBeforeHead(ready)]);
    let clock = TestClock::new(datetime!(2025-01-02 12:00 UTC));
    let sender = sender(&server, clock.clone(), Duration::from_secs(90));
    let (ctx, _) = RequestContext::new();
    let bytes = Bytes::from_static(b"payload");
    let sha256 = Sha256::digest(&bytes).into();
    let send = sender.send(
        &ctx,
        Request {
            method: Method::PUT,
            payload: Payload::Streamed {
                body: Full::new(bytes)
                    .map_err(|never| match never {})
                    .boxed_unsync(),
                sha256,
            },
            ..request("/bucket/key", &[])
        },
    );
    let mut send = std::pin::pin!(send);
    tokio::select! {
        _ = &mut send => panic!("request ended before the head wait"),
        ready = seen => ready.unwrap(),
    }
    clock.advance(Duration::from_secs(30));
    assert!(std::future::poll_fn(|cx| Poll::Ready(send.as_mut().poll(cx).is_pending())).await);
    clock.advance(Duration::from_secs(60));
    assert!(send.await.is_err_and(|failure| {
        failure.dispatch == WriteDispatch::MayHaveBeenSent
            && failure.error.has_identity(ErrorClass::DeadlineExceeded)
    }));
    assert_eq!(server.requests(), 1);
}

#[tokio::test(start_paused = true)]
async fn connector_cancels_a_stalled_tls_handshake_at_forty_seconds() {
    use tokio::io::AsyncReadExt;

    let (release, hold) = std::sync::mpsc::channel::<()>();
    let clock_guard = tokio::task::spawn_blocking(move || {
        let _ = hold.recv();
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let authority = listener.local_addr().unwrap().to_string();
    let uri = format!("https://{authority}/").parse().unwrap();
    let mut connector = Connector(verified_connector(Trust::webpki(), Some(TCP_TIMEOUT)).unwrap());
    let connect = connector.call(uri);
    let mut connect = std::pin::pin!(connect);
    let receiving = async {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut byte = [0];
        stream.read_exact(&mut byte).await.unwrap();
        stream
    };
    let mut receiving = std::pin::pin!(receiving);
    let _stream = tokio::select! {
        _ = &mut connect => panic!("TLS handshake ended before the server answered"),
        stream = &mut receiving => stream,
    };
    tokio::time::advance(Duration::from_secs(39)).await;
    assert!(std::future::poll_fn(|cx| Poll::Ready(connect.as_mut().poll(cx).is_pending())).await);
    tokio::time::advance(Duration::from_millis(1001)).await;
    assert!(
        connect
            .await
            .is_err_and(|error| error.is::<tokio::time::error::Elapsed>())
    );
    drop(release);
    clock_guard.await.unwrap();
}
