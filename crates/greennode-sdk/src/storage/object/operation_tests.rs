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
