use data_encoding::HEXLOWER;
use http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncSeekExt, SeekFrom};
use zeroize::Zeroizing;

use crate::{
    ContextEnd, Failure, RequestContext,
    wire::s3::{Payload, ReadFailure, Request, path_and_query},
};

use super::{
    CopyObjectInput, CopyObjectOutput, DeleteObjectInput, DeleteObjectOutput, MAX_PUT_OBJECT_SIZE,
    ObjectClient, ObjectSource, ObjectUnconfirmed, PutObjectInput, PutObjectOutput,
    error::{invalid, object_error},
    reads::{WRITE, object_path},
    xml::{Fields, known_code},
};

const COPY: &str = "storage.CopyObject";
const DELETE: &str = "storage.DeleteObject";
const PUT: &str = "storage.PutObject";
const COPY_LIMIT: usize = 64 * 1024;

#[expect(
    clippy::result_large_err,
    reason = "Matches the SDK Failure return contract"
)]
impl ObjectClient {
    /// Replaces the destination with one native copy of the current source name.
    pub async fn copy_object(
        &self,
        ctx: &RequestContext,
        input: CopyObjectInput,
    ) -> Result<CopyObjectOutput, Failure<CopyObjectOutput>> {
        crate::wire::s3::finish("storage.CopyObject", &self.sender, WRITE, async {
            let outcome = ObjectUnconfirmed::Copy;
            if !input.replace {
                return Err(invalid(
                    "native create-only copy is unavailable; Replace must be true",
                    WRITE,
                ));
            }
            let source = object_path(&input.source_bucket, &input.source_key, WRITE)?;
            let destination = object_path(&input.bucket, &input.key, WRITE)?;
            if input.source_bucket == input.bucket && input.source_key == input.key {
                return Err(invalid("source and destination must be distinct", WRITE));
            }
            let header = HeaderValue::try_from(path_and_query(&source, &[]))
                .map_err(|_| invalid("invalid copy source", WRITE))?;
            let mut headers = HeaderMap::new();
            headers.insert("x-amz-copy-source", header);
            let mut reply = self
                .send_empty(ctx, COPY, Method::PUT, &destination, &[], headers)
                .await
                .map_err(|failure| outcome.rejected(failure))?;
            if reply.observed_status() != StatusCode::OK {
                return Err(outcome.response_failure(self, &mut reply, false).await);
            }
            let raw = reply.read(COPY_LIMIT).await.map(Zeroizing::new);
            let fail = |code, end| outcome.confirmation_failure(&reply, code, end);
            let result = match raw {
                Ok(raw) => copy_fields(&raw),
                Err(ReadFailure::TooLarge) => Err("InvalidResponse"),
                Err(ReadFailure::Context(end)) => return Err(fail("RequestFailed", Some(end))),
                Err(_) => return Err(fail("RequestFailed", None)),
            };
            if let Some(end) = reply.check() {
                return Err(fail("RequestFailed", Some(end)));
            }
            let (etag, modified) = result.map_err(|code| {
                let code = if known_code(code).is_some() && !self.metadata_value(&reply, code, 64) {
                    "S3Error"
                } else {
                    code
                };
                fail(code, None)
            })?;
            let output = CopyObjectOutput {
                etag: if self.metadata_value(&reply, &etag, 1024) {
                    etag
                } else {
                    String::new()
                },
                last_modified: self.xml_time(&reply, &modified),
                version_id: self.header_text(&reply, "x-amz-version-id", 1024),
                source_version_id: self.header_text(&reply, "x-amz-copy-source-version-id", 1024),
                server_side_encryption: self.header_text(
                    &reply,
                    "x-amz-server-side-encryption",
                    128,
                ),
            };
            if let Some(end) = reply.check() {
                return Err(fail("RequestFailed", Some(end)));
            }
            Ok(output)
        })
        .await
    }

    /// Sends one unconditional DELETE for the current name and accepts HTTP 204.
    pub async fn delete_object(
        &self,
        ctx: &RequestContext,
        input: DeleteObjectInput,
    ) -> Result<DeleteObjectOutput, Failure<DeleteObjectOutput>> {
        crate::wire::s3::finish("storage.DeleteObject", &self.sender, WRITE, async {
            let outcome = ObjectUnconfirmed::Delete;
            let path = object_path(&input.bucket, &input.key, WRITE)?;
            let mut reply = self
                .send_empty(ctx, DELETE, Method::DELETE, &path, &[], HeaderMap::new())
                .await
                .map_err(|failure| outcome.rejected(failure))?;
            if reply.observed_status() != StatusCode::NO_CONTENT {
                return Err(outcome.response_failure(self, &mut reply, false).await);
            }
            reply.close();
            Ok(DeleteObjectOutput {
                delete_marker: match self.scalar_header(&reply, "x-amz-delete-marker", 5) {
                    Some("true") => Some(true),
                    Some("false") => Some(false),
                    _ => None,
                },
                version_id: self.header_text(&reply, "x-amz-version-id", 1024),
            })
        })
        .await
    }

    /// Hashes, rewinds and sends the borrowed source once within the operation deadline.
    pub async fn put_object(
        &self,
        ctx: &RequestContext,
        input: PutObjectInput<'_>,
    ) -> Result<PutObjectOutput, Failure<PutObjectOutput>> {
        crate::wire::s3::finish("storage.PutObject", &self.sender, WRITE, async {
            let outcome = ObjectUnconfirmed::Put;
            let length = input.content_length;
            if !(0..=MAX_PUT_OBJECT_SIZE).contains(&length) {
                return Err(invalid(
                    "object body and bounded length are required",
                    WRITE,
                ));
            }
            let path = object_path(&input.bucket, &input.key, WRITE)?;
            if self.sender.region() == "HAN02" && !input.replace {
                return Err(invalid(
                    "HAN02 create-only object writes are unavailable",
                    WRITE,
                ));
            }
            let ctx = self
                .sender
                .operation_context(ctx)
                .map_err(|error| Failure::new(error, None, WRITE))?;
            let cancelled = |end: ContextEnd| {
                Failure::new(
                    object_error(PUT, None, "RequestFailed", Some(end)),
                    None,
                    WRITE,
                )
            };
            let hash = self
                .sender
                .within(
                    &ctx,
                    hash_source(input.body, length as u64, || {
                        self.sender.check(&ctx).is_none()
                    }),
                )
                .await
                .map_err(cancelled)?
                .map_err(|_| invalid("object body length or seek failed", WRITE))?;
            let mut headers = HeaderMap::new();
            headers.insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/octet-stream"),
            );
            if !input.replace {
                headers.insert(header::IF_NONE_MATCH, HeaderValue::from_static("*"));
            }
            let (mut reply, complete) = self
                .sender
                .upload(
                    &ctx,
                    Request {
                        operation: PUT,
                        method: Method::PUT,
                        path: &path,
                        query: &[],
                        headers,
                        payload: Payload::Empty,
                    },
                    input.body,
                    length as u64,
                    hash,
                )
                .await
                .map_err(|failure| outcome.rejected(failure))?;
            if reply.observed_status() != StatusCode::OK {
                return Err(outcome
                    .response_failure(self, &mut reply, !input.replace)
                    .await);
            }
            let end = match reply.read(0).await {
                Ok(_) if reply.check().is_none() && complete => {
                    return Ok(PutObjectOutput {
                        content_length: length,
                        sha256: HEXLOWER.encode(&hash),
                        etag: self.first_header(&reply, "etag", 1024),
                    });
                }
                Err(ReadFailure::Context(end)) => Some(end),
                _ => reply.check(),
            };
            Err(outcome.confirmation_failure(&reply, "RequestFailed", end))
        })
        .await
    }
}

async fn hash_source(
    body: &mut dyn ObjectSource,
    length: u64,
    active: impl Fn() -> bool,
) -> Result<[u8; 32], ()> {
    if body.seek(SeekFrom::Start(0)).await.map_err(|_| ())? != 0 {
        return Err(());
    }
    let mut remaining = length;
    let mut sha = Sha256::new();
    let mut buffer = Zeroizing::new(vec![0; 32 * 1024]);
    while remaining != 0 {
        if !active() {
            return Err(());
        }
        let bound = remaining.min(buffer.len() as u64) as usize;
        let count = body.read(&mut buffer[..bound]).await.map_err(|_| ())?;
        if !active() || count == 0 {
            return Err(());
        }
        sha.update(&buffer[..count]);
        remaining -= count as u64;
        tokio::task::consume_budget().await;
    }
    if !active()
        || body.read(&mut buffer[..1]).await.map_err(|_| ())? != 0
        || !active()
        || body.seek(SeekFrom::Start(0)).await.map_err(|_| ())? != 0
    {
        return Err(());
    }
    Ok(sha.finalize().into())
}

fn copy_fields(raw: &[u8]) -> Result<(String, String), &'static str> {
    const INVALID: &str = "InvalidResponse";
    let (mut parser, root) =
        Fields::open(raw, COPY_LIMIT, &["CopyObjectResult", "Error"]).map_err(|()| INVALID)?;
    let mut etag = None;
    let mut modified = None;
    let mut code = None;
    while let Some(element) = parser.next().map_err(|()| INVALID)? {
        let (slot, bound) = match (root.as_str(), element.name.as_str()) {
            ("CopyObjectResult", "ETag") => (&mut etag, 1024),
            ("CopyObjectResult", "LastModified") => (&mut modified, 128),
            ("Error", "Code") => (&mut code, 64),
            _ => {
                parser.skip().map_err(|()| INVALID)?;
                continue;
            }
        };
        if !element.same_namespace || slot.is_some() {
            return Err(INVALID);
        }
        *slot = Some(parser.scalar(bound).map_err(|()| INVALID)?);
    }
    parser.finish().map_err(|()| INVALID)?;
    if root == "Error" {
        return Err(code.as_deref().and_then(known_code).unwrap_or("S3Error"));
    }
    let etag = etag.filter(|value| !value.is_empty()).ok_or(INVALID)?;
    Ok((etag, modified.unwrap_or_default()))
}
