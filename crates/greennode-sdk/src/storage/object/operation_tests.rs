use std::io::Cursor;

use crate::{
    ApiError, RequestContext, WriteDispatch,
    wire::test_server::{Response, Server},
};

use super::*;

fn client(server: &Server) -> ObjectClient {
    ObjectClient {
        sender: Sender::loopback(
            server,
            Secret::new("toy-object-operation-access"),
            Secret::new("toy-object-operation-secret"),
            Duration::from_secs(300),
            Arc::new(SystemClock),
        )
        .unwrap(),
    }
}

fn response(status: &str, body: &str) -> Response {
    Response::Http {
        status: status.into(),
        headers: vec![("Content-Length".into(), body.len().to_string())],
        body: body.as_bytes().to_vec(),
    }
}

fn list() -> ListObjectsInput {
    ListObjectsInput {
        bucket: "bucket-1".into(),
        prefix: "archives/".into(),
        delimiter: "/".into(),
        max_keys: 2,
        ..Default::default()
    }
}

#[tokio::test]
async fn list_decodes_one_page_and_rejects_unsafe_or_inconsistent_pages() {
    let page = concat!(
        "<ListBucketResult xmlns='http://s3.amazonaws.com/doc/2006-03-01/'>",
        "<Name>bucket-1</Name><Prefix>archives%2F</Prefix><Delimiter>%2F</Delimiter><MaxKeys>2</MaxKeys>",
        "<EncodingType>url</EncodingType><IsTruncated>true</IsTruncated><NextContinuationToken>token+/=</NextContinuationToken>",
        "<Contents><Key>archives%2F..%2F%00%E9%9B%AA+%25</Key><Size>7</Size><ETag>&quot;safe&quot;</ETag></Contents>",
        "<CommonPrefixes><Prefix>archives%2Fnext%2F</Prefix></CommonPrefixes></ListBucketResult>"
    );
    let mut replies = vec![response("200 OK", page)];
    for invalid in [
        page.replace("token+/=", ""),
        page.replace("<Size>7</Size>", "<Size>7</Size><Size>8</Size>"),
        page.replace("..%2F%00%E9%9B%AA+%25", "toy-object-operation-secret"),
        page.replace("%25", "%xx"),
        page.replace("<Name>bucket-1", "<Name>other"),
        format!("{page}<other/>"),
    ] {
        replies.push(response("200 OK", &invalid));
    }
    let server = Server::start(replies);
    let (ctx, _) = RequestContext::new();
    let client = client(&server);
    let output = client.list_objects(&ctx, list()).await.unwrap();
    assert_eq!(output.items[0].key, "archives/../\0雪+%");
    assert_eq!(output.items[0].etag, "\"safe\"");
    assert_eq!(output.common_prefixes, ["archives/next/"]);
    assert!(output.is_truncated);
    for _ in 0..6 {
        let Err(error) = client.list_objects(&ctx, list()).await else {
            panic!("invalid object page was accepted");
        };
        assert_eq!(
            error.error().api_error().map(ApiError::code),
            Some("InvalidResponse")
        );
    }
    assert!(server.heads()[0].starts_with(b"GET /bucket-1?delimiter=%2F&encoding-type=url&list-type=2&max-keys=2&prefix=archives%2F HTTP/1.1\r\n"));
    assert_eq!(server.requests(), 7);
}

#[tokio::test]
async fn head_uses_only_headers_and_screens_optional_values() {
    let server = Server::start(vec![Response::Raw(b"HTTP/1.1 200 OK\r\nContent-Length: 14\r\nLast-Modified: Fri, 02 Jan 2026 03:04:05 GMT\r\nETag: toy-object-operation-secret\r\nX-Amz-Meta-Label: safe\r\n\r\n".to_vec()), response("404 Not Found", "<Error><Code>NoSuchKey</Code></Error>")]);
    let (ctx, _) = RequestContext::new();
    let client = client(&server);
    let input = HeadObjectInput {
        bucket: "bucket-1".into(),
        key: "/a//../雪%2F+?#".into(),
    };
    let output = client.head_object(&ctx, input.clone()).await.unwrap();
    assert!(output.etag.is_empty());
    assert_eq!(output.content_length, 14);
    assert!(output.last_modified.is_some());
    assert_eq!(output.metadata["label"], "safe");
    let error = client.head_object(&ctx, input).await.unwrap_err();
    assert_eq!(
        error.error().api_error().map(ApiError::code),
        Some("S3Error")
    );
    assert!(error.error().has_identity(ErrorClass::NotFound));
    assert!(
        server.heads()[0]
            .starts_with(b"HEAD /bucket-1//a//../%E9%9B%AA%252F%2B%3F%23 HTTP/1.1\r\n")
    );
}

#[tokio::test]
async fn get_checks_length_overflow_truncation_and_cancellation() {
    let (sent, ready) = tokio::sync::oneshot::channel();
    let (eof, closed) = tokio::sync::oneshot::channel();
    let server = Server::start(vec![
        response("200 OK", "1234"),
        Response::Raw(
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n4\r\n1234\r\n0\r\n\r\n".to_vec(),
        ),
        Response::RawClose(b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\n\r\n1".to_vec()),
        Response::ObserveStall {
            head: b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\n\r\n".to_vec(),
            sent,
            eof,
        },
    ]);
    let (ctx, cancel) = RequestContext::new();
    let client = client(&server);
    let input = GetObjectInput {
        bucket: "bucket-1".into(),
        key: "object".into(),
        max_bytes: 3,
    };
    let error = client.get_object(&ctx, input.clone()).await.unwrap_err();
    assert_eq!(
        error.error().api_error().map(ApiError::code),
        Some("ObjectTooLarge")
    );
    for code in ["ObjectTooLarge", "IncompleteObject"] {
        let mut body = client.get_object(&ctx, input.clone()).await.unwrap().body;
        while matches!(body.next_chunk().await, Ok(Some(_))) {}
        let failure = body.next_chunk().await.unwrap_err();
        assert_eq!(failure.api_error().map(ApiError::code), Some(code));
    }
    let mut body = client.get_object(&ctx, input).await.unwrap().body;
    ready.await.unwrap();
    cancel.cancel();
    let failure = body.next_chunk().await.unwrap_err();
    assert!(failure.has_identity(ErrorClass::Cancelled));
    assert!(closed.await.unwrap());
}

#[tokio::test]
async fn put_hashes_and_streams_one_bounded_body_with_create_only_protection() {
    let server = Server::start(vec![
        response("200 OK", ""),
        response(
            "412 Precondition Failed",
            "<Error><Code>PreconditionFailed</Code></Error>",
        ),
        response("200 OK", "unexpected"),
    ]);
    let (ctx, _) = RequestContext::new();
    let client = client(&server);
    let bytes = vec![4u8; 100_000];
    let mut source = Cursor::new(bytes.clone());
    let output = client
        .put_object(&ctx, put(&mut source, bytes.len() as i64))
        .await
        .unwrap();
    assert_eq!(output.content_length, 100_000);
    assert!(server.bodies()[0] == bytes);
    let head = server.heads();
    assert!(
        head[0]
            .windows(b"if-none-match: *".len())
            .any(|value| value == b"if-none-match: *")
    );
    assert!(
        head[0]
            .windows(b"content-length: 100000".len())
            .any(|value| value == b"content-length: 100000")
    );
    let mut source = Cursor::new(b"abc");
    let mismatch = client
        .put_object(&ctx, put(&mut source, 2))
        .await
        .unwrap_err();
    assert_eq!(mismatch.write_dispatch(), WriteDispatch::NotSent);
    let exists = client
        .put_object(&ctx, put(&mut source, 3))
        .await
        .unwrap_err();
    assert!(exists.error().detail::<ObjectExists>().is_some());
    let uncertain = client
        .put_object(&ctx, put(&mut source, 3))
        .await
        .unwrap_err();
    assert_eq!(
        uncertain.error().detail::<ObjectUnconfirmed>(),
        Some(&ObjectUnconfirmed::Put)
    );
    assert_eq!(server.requests(), 3);
}

fn put(body: &mut dyn ObjectSource, content_length: i64) -> PutObjectInput<'_> {
    PutObjectInput {
        bucket: "bucket-1".into(),
        key: "object".into(),
        body,
        content_length,
        replace: false,
    }
}

#[tokio::test]
async fn copy_requires_a_complete_native_result_and_never_follows_redirects() {
    let server = Server::start(vec![response("200 OK", "<CopyObjectResult><ETag>\"tag\"</ETag></CopyObjectResult>"), response("200 OK", "<Error><Code>InternalError</Code></Error>"), response("200 OK", "<CopyObjectResult><ETag>t</ETag></CopyObjectResult><Extra/>"), Response::Raw(b"HTTP/1.1 307 Temporary Redirect\r\nLocation: https://localhost/another\r\nContent-Length: 0\r\n\r\n".to_vec())]);
    let (ctx, _) = RequestContext::new();
    let client = client(&server);
    let input = CopyObjectInput {
        bucket: "bucket-1".into(),
        key: "object".into(),
        source_bucket: "source-1".into(),
        source_key: "./a//snow 雪%2f".into(),
        replace: true,
    };
    assert!(
        client
            .copy_object(
                &ctx,
                CopyObjectInput {
                    replace: false,
                    ..input.clone()
                }
            )
            .await
            .is_err()
    );
    assert_eq!(
        client.copy_object(&ctx, input.clone()).await.unwrap().etag,
        "\"tag\""
    );
    for code in ["InternalError", "InvalidResponse", "S3Error"] {
        let error = client.copy_object(&ctx, input.clone()).await.unwrap_err();
        assert_eq!(
            error.error().detail::<ObjectUnconfirmed>(),
            Some(&ObjectUnconfirmed::Copy)
        );
        assert_eq!(error.error().api_error().map(ApiError::code), Some(code));
    }
    assert!(
        server.heads()[0]
            .split(|byte| *byte == b'\n')
            .any(|line| line == b"x-amz-copy-source: /source-1/./a//snow%20%E9%9B%AA%252f\r")
    );
    assert_eq!(server.requests(), 4);
}

#[tokio::test]
async fn delete_accepts_only_204_and_never_reads_or_replays_a_success() {
    let server = Server::start(vec![
        Response::Raw(
            b"HTTP/1.1 204 No Content\r\nX-Amz-Delete-Marker: true\r\nX-Amz-Version-Id: 7\r\n\r\n"
                .to_vec(),
        ),
        response("403 Forbidden", "<Error><Code>AccessDenied</Code></Error>"),
        response("200 OK", ""),
    ]);
    let (ctx, _) = RequestContext::new();
    let client = client(&server);
    let input = DeleteObjectInput {
        bucket: "bucket-1".into(),
        key: "object".into(),
    };
    let output = client.delete_object(&ctx, input.clone()).await.unwrap();
    assert_eq!(output.delete_marker, Some(true));
    assert_eq!(output.version_id, "7");
    let denied = client.delete_object(&ctx, input.clone()).await.unwrap_err();
    assert!(denied.error().has_identity(ErrorClass::PermissionDenied));
    assert!(denied.error().detail::<ObjectUnconfirmed>().is_none());
    let unconfirmed = client.delete_object(&ctx, input).await.unwrap_err();
    assert_eq!(
        unconfirmed.error().detail::<ObjectUnconfirmed>(),
        Some(&ObjectUnconfirmed::Delete)
    );
    assert!(
        server
            .heads()
            .iter()
            .all(|head| head.starts_with(b"DELETE /bucket-1/object HTTP/1.1\r\n"))
    );
    assert_eq!(server.requests(), 3);
}

#[tokio::test]
async fn parked_download_releases_peer_before_next_read() {
    for expires in [false, true] {
        let (sent, ready) = tokio::sync::oneshot::channel();
        let (eof, closed) = tokio::sync::oneshot::channel();
        let server = Server::start(vec![Response::ObserveStall {
            head: b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\n\r\n".to_vec(),
            sent,
            eof,
        }]);
        let clock = crate::TestClock::new(time::OffsetDateTime::UNIX_EPOCH);
        let client = ObjectClient {
            sender: Sender::loopback(
                &server,
                Secret::new("toy-access-parked"),
                Secret::new("toy-secret-parked"),
                Duration::from_secs(2),
                Arc::new(clock.clone()),
            )
            .unwrap(),
        };
        let (ctx, cancel) = RequestContext::new();
        let mut body = client
            .get_object(
                &ctx,
                GetObjectInput {
                    bucket: "bucket".into(),
                    key: "key".into(),
                    ..Default::default()
                },
            )
            .await
            .unwrap()
            .body;
        ready.await.unwrap();
        if expires {
            clock.advance(Duration::from_secs(2));
        } else {
            cancel.cancel();
        }
        assert!(matches!(
            tokio::time::timeout(Duration::from_secs(1), closed).await,
            Ok(Ok(true))
        ));
        let error = body.next_chunk().await.unwrap_err();
        assert!(error.has_identity(if expires {
            ErrorClass::DeadlineExceeded
        } else {
            ErrorClass::Cancelled
        }));
    }
}

#[tokio::test]
async fn delete_rejects_malformed_204_framing_but_ignores_valid_wire_body() {
    let server = Server::start(
        [
            "HTTP/1.1 204 No Content\r\nContent-Length: invalid\r\n\r\n",
            "HTTP/1.1 204 No Content\r\nBad Header\r\n\r\n",
            "HTTP/1.1 204 No Content\r\nX-Amz-Version-Id: truncated",
            "HTTP/1.1 204 No Content\r\nContent-Length: 99\r\n\r\nsuppressed wire content",
        ]
        .into_iter()
        .map(|wire| Response::RawClose(wire.as_bytes().to_vec()))
        .collect(),
    );
    let client = client(&server);
    let (ctx, _) = RequestContext::new();
    let input = DeleteObjectInput {
        bucket: "bucket".into(),
        key: "key".into(),
    };
    for _ in 0..3 {
        let error = client.delete_object(&ctx, input.clone()).await.unwrap_err();
        assert_eq!(
            error.error().detail::<ObjectUnconfirmed>(),
            Some(&ObjectUnconfirmed::Delete)
        );
    }
    assert!(client.delete_object(&ctx, input).await.is_ok());
    assert_eq!(server.requests(), 4);
}

#[tokio::test]
async fn copy_matches_go_timestamp_grammar_and_omits_out_of_range_utc() {
    let server = Server::start(["2026-01-02T3:04:05,123Z", "2026-01-02t03:04:05z", "9999-12-31T23:59:59-01:00"].into_iter().map(|stamp| response("200 OK", &format!("<CopyObjectResult><ETag>tag</ETag><LastModified>{stamp}</LastModified></CopyObjectResult>"))).collect());
    let client = client(&server);
    let (ctx, _) = RequestContext::new();
    let input = CopyObjectInput {
        bucket: "bucket".into(),
        key: "key".into(),
        source_bucket: "source".into(),
        source_key: "key".into(),
        replace: true,
    };
    assert!(
        client
            .copy_object(&ctx, input.clone())
            .await
            .unwrap()
            .last_modified
            .is_some()
    );
    for _ in 0..2 {
        assert!(
            client
                .copy_object(&ctx, input.clone())
                .await
                .unwrap()
                .last_modified
                .is_none()
        );
    }
}

#[tokio::test]
async fn get_never_exposes_credential_reflected_in_content_length() {
    let canary = "123456789";
    let server = Server::start(vec![Response::RawClose(
        format!("HTTP/1.1 200 OK\r\nContent-Length: {canary}\r\n\r\n").into_bytes(),
    )]);
    let client = ObjectClient {
        sender: Sender::loopback(
            &server,
            Secret::new("toy-length-access"),
            Secret::new(canary),
            Duration::from_secs(30),
            Arc::new(SystemClock),
        )
        .unwrap(),
    };
    let (ctx, _) = RequestContext::new();
    if let Ok(output) = client
        .get_object(
            &ctx,
            GetObjectInput {
                bucket: "bucket".into(),
                key: "key".into(),
                ..Default::default()
            },
        )
        .await
    {
        assert!(!output.content_length.to_string().contains(canary));
        assert!(!format!("{output:?} {output:#?}").contains(canary));
        assert!(!serde_json::to_string(&output).unwrap().contains(canary));
    }
}

#[tokio::test]
async fn sdk_s3_errors_and_observed_signing_secret_stay_private() {
    let canary = "storage: object delete is unconfirmed";
    let server = Server::start(vec![Response::Close]);
    let client = ObjectClient {
        sender: Sender::loopback(
            &server,
            Secret::new("toy-boundary-access"),
            Secret::new(canary),
            Duration::from_secs(30),
            Arc::new(SystemClock),
        )
        .unwrap(),
    };
    let (ctx, _) = RequestContext::new();
    RequestContext::with_response_screening(async {
        let error = client
            .delete_object(
                &ctx,
                DeleteObjectInput {
                    bucket: "bucket".into(),
                    key: "key".into(),
                },
            )
            .await
            .unwrap_err();
        assert!(!format!("{} {error:?} {error:#?}", error.error()).contains(canary));
        assert!(!RequestContext::response_bytes_reflect(canary.as_bytes()));
    })
    .await;
    let canary = "S3 access ID and secret are required";
    let error = ObjectClient::new(ObjectConfig {
        region: "HCM04".into(),
        credentials: ObjectCredentials {
            access_key_id: Secret::new(""),
            secret_access_key: Secret::new(canary),
        },
        timeout: Duration::ZERO,
        clock: None,
    })
    .unwrap_err();
    assert!(!format!("{error} {error:?} {error:#?}").contains(canary));
    assert!(
        !error
            .detail::<RecoveryAdvice>()
            .is_some_and(|text| text.message().contains(canary))
    );
}

#[tokio::test]
async fn copy_omits_timestamps_that_reflect_credentials_after_utc_conversion() {
    let canary = "2026-01-02T03:04:05.123Z";
    let reply = "<CopyObjectResult><ETag>complete</ETag><LastModified>2026-01-02T10:04:05.123+07:00</LastModified></CopyObjectResult>";
    let server = Server::start(vec![response("200 OK", reply)]);
    let client = ObjectClient {
        sender: Sender::loopback(
            &server,
            Secret::new("toy-timestamp-access"),
            Secret::new(canary),
            Duration::from_secs(30),
            Arc::new(SystemClock),
        )
        .unwrap(),
    };
    let (ctx, _) = RequestContext::new();
    let output = client
        .copy_object(
            &ctx,
            CopyObjectInput {
                bucket: "bucket".into(),
                key: "key".into(),
                source_bucket: "source".into(),
                source_key: "key".into(),
                replace: true,
            },
        )
        .await
        .unwrap();
    assert!(output.last_modified.is_none());
    assert!(!format!("{output:?} {output:#?}").contains(canary));
    assert!(!serde_json::to_string(&output).unwrap().contains(canary));
}

#[tokio::test]
async fn head_bounds_user_metadata_entries_and_combined_bytes() {
    let raw = |fields: usize, len: usize| {
        let mut raw = String::from("HTTP/1.1 200 OK\r\nContent-Length: 0\r\n");
        use std::fmt::Write;
        for count in 0..fields {
            writeln!(raw, "X-Amz-Meta-tag{count:02}: {}\r", "v".repeat(len)).unwrap();
        }
        raw.push_str("\r\n");
        Response::Raw(raw.into_bytes())
    };
    let server = Server::start(vec![raw(70, 1), raw(10, 2043)]);
    let client = client(&server);
    let (ctx, _) = RequestContext::new();
    let input = HeadObjectInput {
        bucket: "bucket".into(),
        key: "key".into(),
    };
    for expected in [64, 4] {
        let output = client.head_object(&ctx, input.clone()).await.unwrap();
        assert_eq!(output.metadata.len(), expected);
        assert!(
            output
                .metadata
                .iter()
                .map(|(key, value)| key.len() + value.len())
                .sum::<usize>()
                <= 8192
        );
    }
}

#[tokio::test]
async fn han02_replacement_upload_uses_full_deadline_and_never_sends_create_only() {
    use std::{future::Future, task::Poll};
    let (ready, seen) = tokio::sync::oneshot::channel();
    let server = Server::start(vec![Response::StallBeforeHead(ready)]);
    let clock = crate::TestClock::new(time::OffsetDateTime::UNIX_EPOCH);
    let client = ObjectClient::loopback(
        ObjectConfig {
            region: "HAN02".into(),
            credentials: ObjectCredentials {
                access_key_id: Secret::new("toy-han-access"),
                secret_access_key: Secret::new("toy-han-secret"),
            },
            timeout: Duration::from_secs(90),
            clock: Some(Arc::new(clock.clone())),
        },
        &crate::wire::s3::Fixture::new(&server),
    )
    .unwrap();
    let (ctx, _) = RequestContext::new();
    let mut source = Cursor::new(b"data");
    let error = client
        .put_object(&ctx, put(&mut source, 4))
        .await
        .unwrap_err();
    assert_eq!(error.write_dispatch(), WriteDispatch::NotSent);
    assert_eq!(server.connections(), 0);
    let upload = client.put_object(
        &ctx,
        PutObjectInput {
            replace: true,
            ..put(&mut source, 4)
        },
    );
    let mut upload = std::pin::pin!(upload);
    tokio::select! { _ = &mut upload => panic!("ended before the response wait"), reply = seen => reply.unwrap() }
    clock.advance(Duration::from_secs(31));
    assert!(std::future::poll_fn(|cx| Poll::Ready(upload.as_mut().poll(cx).is_pending())).await);
    clock.advance(Duration::from_secs(59));
    let failure = upload.await.unwrap_err();
    assert_eq!(
        failure.error().detail::<ObjectUnconfirmed>(),
        Some(&ObjectUnconfirmed::Put)
    );
    assert!(failure.error().has_identity(ErrorClass::DeadlineExceeded));
    assert_eq!(server.requests(), 1);
    assert!(
        !server.heads()[0]
            .windows(b"if-none-match".len())
            .any(|part| part == b"if-none-match")
    );
}

#[tokio::test]
async fn put_hashing_stops_on_first_ready_read_after_cancellation() {
    use std::{
        io,
        pin::Pin,
        task::{Context, Poll},
    };
    use tokio::io::{AsyncRead, AsyncSeek, ReadBuf, SeekFrom};

    struct CancelOnRead {
        source: Cursor<Vec<u8>>,
        cancel: crate::CancelHandle,
        reads: usize,
    }

    impl AsyncRead for CancelOnRead {
        fn poll_read(
            mut self: Pin<&mut Self>,
            cx: &mut Context<'_>,
            buf: &mut ReadBuf<'_>,
        ) -> Poll<io::Result<()>> {
            self.reads += 1;
            if self.reads == 1 {
                self.cancel.cancel();
            }
            Pin::new(&mut self.source).poll_read(cx, buf)
        }
    }

    impl AsyncSeek for CancelOnRead {
        fn start_seek(mut self: Pin<&mut Self>, position: SeekFrom) -> io::Result<()> {
            Pin::new(&mut self.source).start_seek(position)
        }

        fn poll_complete(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<u64>> {
            Pin::new(&mut self.source).poll_complete(cx)
        }
    }

    let (ctx, cancel) = RequestContext::new();
    let server = Server::start(vec![]);
    let client = client(&server);
    let length = 128 * 1024;
    let mut source = CancelOnRead {
        source: Cursor::new(vec![1; length]),
        cancel,
        reads: 0,
    };
    let error = client
        .put_object(&ctx, put(&mut source, length as i64))
        .await
        .unwrap_err();
    assert!(error.error().has_identity(ErrorClass::Cancelled));
    assert_eq!(error.write_dispatch(), WriteDispatch::NotSent);
    assert_eq!(source.reads, 1);
    assert_eq!(server.connections(), 0);
}

#[tokio::test]
async fn withheld_upload_result_keeps_typed_completion_and_no_partial() {
    let canary = "9a79683964b93334";
    let marker_canary = "ObjectOutputWithheld";
    let server = Server::start(vec![response("200 OK", "")]);
    let client = ObjectClient {
        sender: Sender::loopback(
            &server,
            Secret::new(marker_canary),
            Secret::new(canary),
            Duration::from_secs(30),
            Arc::new(SystemClock),
        )
        .unwrap(),
    };
    let (ctx, _) = RequestContext::new();
    let mut body = Cursor::new(b"sample object\n");
    let error = client
        .put_object(&ctx, put(&mut body, 14))
        .await
        .unwrap_err();
    assert!(error.error().output_withheld_after_completion());
    assert!(error.error().detail::<ObjectUnconfirmed>().is_none());
    assert!(error.partial().is_none());
    assert_eq!(error.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    let debug = format!("{} {error:?} {error:#?}", error.error());
    assert!(!debug.contains(canary) && !debug.contains(marker_canary));
    assert_eq!(server.requests(), 1);
}
