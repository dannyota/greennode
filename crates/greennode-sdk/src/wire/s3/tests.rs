use super::*;
use crate::{
    TestClock,
    wire::test_server::{Response as Script, Server},
};
use http::{HeaderValue, StatusCode};
use http_body_util::Full;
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
        operation: "storage.GetObject",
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
async fn signed_reply_reuses_one_matcher_for_metadata_and_errors() {
    let server = Server::start(vec![Script::Raw(
        b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n".to_vec(),
    )]);
    let sender = sender(
        &server,
        TestClock::new(datetime!(2025-01-02 12:00 UTC)),
        Duration::from_secs(300),
    );
    let (ctx, _) = RequestContext::new();
    let reply = sender
        .send(&ctx, request("/bucket/key", &[]))
        .await
        .unwrap();
    assert!(reply.screening.prepared.get().is_none());
    assert!(!reply.metadata_reflects("ordinary"));
    let prepared = reply.screening.prepared.get().unwrap();
    assert!(!reply.reflects("ordinary"));
    assert!(std::ptr::eq(
        prepared,
        reply.screening.prepared.get().unwrap()
    ));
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
                body: RequestBody::Test(
                    Full::new(bytes)
                        .map_err(|never| match never {})
                        .boxed_unsync(),
                ),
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

#[test]
fn sigv4_matches_published_put_vector() {
    let access = Secret::new("AKIAIOSFODNN7EXAMPLE");
    let secret = Secret::new("wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY");
    let signing = sign::Signing {
        region: "us-east-1",
        access_key: &access,
        secret_key: &secret,
        now: datetime!(2013-05-24 00:00 UTC),
    };
    let uri = Uri::builder()
        .scheme("https")
        .authority("examplebucket.s3.amazonaws.com")
        .path_and_query(sign::path_and_query("/test$file.text", &[]))
        .build()
        .unwrap();
    let mut headers = HeaderMap::new();
    headers.insert(
        header::DATE,
        HeaderValue::from_static("Fri, 24 May 2013 00:00:00 GMT"),
    );
    headers.insert(
        "x-amz-storage-class",
        HeaderValue::from_static("REDUCED_REDUNDANCY"),
    );
    let signature = signing
        .apply(
            &Method::PUT,
            &uri,
            &mut headers,
            &Sha256::digest(b"Welcome to Amazon S3.").into(),
        )
        .unwrap();
    assert!(
        signature.expose_secret()
            == "98ad721746da40c64f1a55b78f14c238d841ea1380cd77a1b5971af0ece108bd"
    );
}

#[test]
fn sigv4_uses_utc_day_across_the_local_day_boundary() {
    let (access, secret) = pair();
    let uri = "https://example.test/bucket".parse().unwrap();
    let hash = Sha256::digest([]).into();
    let mut headers = HeaderMap::new();
    let signature = |now, headers: &mut _| {
        sign::Signing {
            region: "HCM04",
            access_key: &access,
            secret_key: &secret,
            now,
        }
        .apply(&Method::GET, &uri, headers, &hash)
        .unwrap()
    };
    let actual = signature(datetime!(2025-01-02 00:30 +01:00), &mut headers);
    let expected = signature(datetime!(2025-01-01 23:30 UTC), &mut HeaderMap::new());
    assert!(actual.expose_secret() == expected.expose_secret());
    assert!(headers["x-amz-date"] == "20250101T233000Z");
    assert!(
        headers[header::AUTHORIZATION]
            .to_str()
            .unwrap()
            .contains("/20250101/HCM04/s3/aws4_request")
    );
}

#[test]
fn sigv4_joins_duplicate_header_values_in_order_after_normalizing_each_value() {
    let (access, secret) = pair();
    let signing = sign::Signing {
        region: "HCM04",
        access_key: &access,
        secret_key: &secret,
        now: datetime!(2025-01-01 23:30 UTC),
    };
    let uri = "https://example.test/bucket".parse().unwrap();
    let hash = Sha256::digest([]).into();
    let signature = |mut headers| {
        signing
            .apply(&Method::GET, &uri, &mut headers, &hash)
            .unwrap()
    };
    let name = "x-amz-meta-label";
    let mut headers = HeaderMap::new();
    headers.append(name, HeaderValue::from_static("  first\t value "));
    headers.append(name, HeaderValue::from_static(" second  value "));
    let actual = signature(headers);
    let mut headers = HeaderMap::new();
    headers.insert(name, HeaderValue::from_static("first value,second value"));
    let expected = signature(headers.clone());
    headers.insert(name, HeaderValue::from_static("second value,first value"));
    let reversed = signature(headers);
    assert!(actual.expose_secret() == expected.expose_secret());
    assert!(actual.expose_secret() != reversed.expose_secret());
}

#[tokio::test]
async fn untrusted_s3_tls_refuses_before_sending_http() {
    let server = Server::start(Vec::new());
    let (access, secret) = pair();
    let sender = Sender::build(
        "HCM04",
        server.address.to_string().parse().unwrap(),
        access,
        secret,
        Duration::from_secs(300),
        Arc::new(TestClock::new(datetime!(2025-01-01 23:30 UTC))),
        Trust::webpki(),
    )
    .unwrap();
    let (ctx, _) = RequestContext::new();
    let result = sender
        .send(
            &ctx,
            Request {
                operation: "storage.PutObject",
                method: Method::PUT,
                ..request("/bucket/key", &[])
            },
        )
        .await;
    assert_eq!(server.connections(), 1);
    assert_eq!(server.requests(), 0);
    let Some(failure) = result.err() else {
        panic!("untrusted TLS accepted");
    };
    assert_eq!(failure.dispatch, WriteDispatch::NotSent);
    assert_s3_transport_fields(&failure.error);
    assert!(
        failure
            .error
            .to_string()
            .contains("TLS certificate verification failed: unknown authority")
    );
}

#[tokio::test]
async fn s3_failed_dial_reports_request_failed_without_a_resend() {
    let server = Server::start_stopping_after(
        vec![Script::Raw(
            b"HTTP/1.1 204 No Content\r\nContent-Length: 0\r\n\r\n".to_vec(),
        )],
        1,
    );
    let sender = sender(
        &server,
        TestClock::new(datetime!(2025-01-01 23:30 UTC)),
        Duration::from_secs(300),
    );
    let (ctx, _) = RequestContext::new();
    assert!(sender.send(&ctx, request("/bucket", &[])).await.is_ok());
    let result = sender
        .send(
            &ctx,
            Request {
                operation: "storage.PutObject",
                method: Method::PUT,
                ..request("/bucket/key", &[])
            },
        )
        .await;
    let Some(failure) = result.err() else {
        panic!("dial to stopped listener succeeded");
    };
    assert_eq!(failure.dispatch, WriteDispatch::NotSent);
    assert_s3_transport_fields(&failure.error);
    assert!(
        failure
            .error
            .to_string()
            .contains("dial: connect: connection refused")
    );
    assert_eq!(server.connections(), 1);
}

fn assert_s3_transport_fields(error: &Error) {
    let api = error.api_error().unwrap();
    assert_eq!(api.code(), "RequestFailed");
    assert_eq!(api.message(), "object request failed");
    assert_eq!(api.operation(), "storage.PutObject");
    assert_eq!(api.status(), None);
    assert!(!api.retryable());
}

#[tokio::test]
async fn s3_rejects_oversized_response_head() {
    let server = Server::start(vec![Script::RawClose(
        format!(
            "HTTP/1.1 200 OK\r\nContent-Length: 0\r\nX-Test: {}\r\n\r\n",
            "x".repeat(48 * 1024)
        )
        .into_bytes(),
    )]);
    let sender = sender(
        &server,
        TestClock::new(datetime!(2025-01-01 23:30 UTC)),
        Duration::from_secs(300),
    );
    let (ctx, _) = RequestContext::new();
    let result = sender
        .send(
            &ctx,
            Request {
                method: Method::PUT,
                ..request("/bucket/key", &[])
            },
        )
        .await;
    assert!(result.is_err_and(|failure| failure.dispatch == WriteDispatch::MayHaveBeenSent));
    assert_eq!(server.requests(), 1);
}

#[tokio::test]
async fn s3_connect_deadline_uses_the_injected_clock() {
    use tokio::io::AsyncReadExt;

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let clock = TestClock::new(datetime!(2025-01-01 23:30 UTC));
    let (access, secret) = pair();
    let sender = Sender::build(
        "HCM04",
        listener.local_addr().unwrap().to_string().parse().unwrap(),
        access,
        secret,
        Duration::from_secs(300),
        Arc::new(clock.clone()),
        Trust::webpki(),
    )
    .unwrap();
    let (ctx, _) = RequestContext::new();
    let bytes = Bytes::from_static(b"payload");
    let sha256 = Sha256::digest(&bytes).into();
    let send = sender.send(
        &ctx,
        Request {
            method: Method::PUT,
            payload: Payload::Streamed {
                body: RequestBody::Test(
                    Full::new(bytes)
                        .map_err(|never| match never {})
                        .boxed_unsync(),
                ),
                sha256,
            },
            ..request("/bucket/key", &[])
        },
    );
    let mut send = std::pin::pin!(send);
    let receive = async {
        let (mut stream, _) = listener.accept().await.unwrap();
        stream.read_u8().await.unwrap();
        stream
    };
    let _stream = tokio::select! {
        _ = &mut send => panic!("request ended before TLS handshake"),
        stream = receive => stream,
    };
    clock.advance(Duration::from_secs(39));
    assert!(std::future::poll_fn(|cx| Poll::Ready(send.as_mut().poll(cx).is_pending())).await);
    clock.advance(Duration::from_secs(1));
    let result = tokio::time::timeout(Duration::from_secs(2), &mut send)
        .await
        .expect("connector did not follow the injected clock");
    assert!(result.is_err_and(|failure| {
        failure.dispatch == WriteDispatch::NotSent
            && failure.error.to_string().contains("timed out")
    }));
}

#[tokio::test]
async fn received_headers_win_a_cancellation_race_and_body_reads_cancel() {
    for status in [
        StatusCode::NO_CONTENT,
        StatusCode::FORBIDDEN,
        StatusCode::INTERNAL_SERVER_ERROR,
    ] {
        let (context, cancel) = RequestContext::new();
        let clock = TestClock::new(time::OffsetDateTime::UNIX_EPOCH);
        let response = receive_head(&context, &clock, async {
            cancel.cancel();
            status
        })
        .await;
        assert_eq!(response, Ok(status));
        assert_eq!(
            bounded(&context, &clock, std::future::ready(())).await,
            Err(ContextEnd::Cancelled)
        );
    }
}

#[tokio::test]
async fn test_sender_refuses_nonloopback_before_connector() {
    let server = Server::start(vec![]);
    let clock = TestClock::new(time::OffsetDateTime::UNIX_EPOCH);
    let mut sender = sender(&server, clock, Duration::from_secs(30));
    sender.authority = http::uri::Authority::from_static("s3.example.invalid");
    let (context, _) = RequestContext::new();
    let error = sender
        .send(&context, request("/bucket/key", &[]))
        .await
        .err()
        .unwrap();
    assert_eq!(
        error
            .error
            .detail::<crate::RecoveryAdvice>()
            .map(crate::RecoveryAdvice::message),
        Some("S3 test builds require a loopback TLS fixture")
    );
    assert_eq!(server.connections(), 0);
}
