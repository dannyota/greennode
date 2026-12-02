use http::{HeaderMap, Method, StatusCode, header};
use time::{PrimitiveDateTime, format_description};

use crate::{
    Failure, RequestContext, WriteDispatch,
    wire::{
        product::options::allows_bucket,
        s3::{Payload, Reply, Request, SendFailure},
    },
};

use super::{
    DEFAULT_MAX_DOWNLOAD_BYTES, GetObjectInput, GetObjectOutput, HeadObjectInput, HeadObjectOutput,
    ObjectBody, ObjectClient,
    error::{invalid, object_error},
};

pub(super) const READ: WriteDispatch = WriteDispatch::NotAWrite;
pub(super) const WRITE: WriteDispatch = WriteDispatch::NotSent;

#[expect(clippy::result_large_err, reason = "Returns a typed preflight failure")]
pub(super) fn object_path<T>(
    bucket: &str,
    key: &str,
    dispatch: WriteDispatch,
) -> Result<String, Failure<T>> {
    if !allows_bucket(bucket) || key.is_empty() || key.len() > 1024 {
        return Err(invalid(
            "valid bucket and UTF-8 object key of at most 1024 bytes are required",
            dispatch,
        ));
    }
    Ok(format!("/{bucket}/{key}"))
}

#[expect(
    clippy::result_large_err,
    reason = "Matches the SDK Failure return contract"
)]
impl ObjectClient {
    /// Inspects metadata with one HEAD request.
    pub async fn head_object(
        &self,
        ctx: &RequestContext,
        input: HeadObjectInput,
    ) -> Result<HeadObjectOutput, Failure<HeadObjectOutput>> {
        crate::wire::s3::finish("storage.HeadObject", &self.sender, READ, async {
        const OP: &str = "storage.HeadObject";
        let path = object_path(&input.bucket, &input.key, READ)?;
        let mut reply = self
            .send_empty(ctx, OP, Method::HEAD, &path, &[], HeaderMap::new())
            .await
            .map_err(read_send)?;
        reply.close();
        let fail = |code, end| Failure::new(object_error(OP, Some(&reply), code, end), None, READ);
        if reply.observed_status() != StatusCode::OK {
            return Err(fail("S3Error", reply.check()));
        }
        let length = self
            .content_length(&reply, true)
            .ok_or_else(|| fail("InvalidResponse", reply.check()))?;
        let last_modified = self.scalar_header(&reply, "last-modified", 128).and_then(|value| {
            let format = format_description::parse_borrowed::<2>(
                "[weekday repr:short], [day] [month repr:short] [year] [hour]:[minute]:[second] GMT",
            ).ok()?;
            let parsed = PrimitiveDateTime::parse(value, &format).ok()?.assume_utc();
            self.screen_time(&reply, parsed)
        });
        let output = HeadObjectOutput {
            content_length: length,
            etag: self.header_text(&reply, "etag", 1024),
            content_type: self.header_text(&reply, "content-type", 256),
            last_modified,
            metadata: self.user_metadata(&reply),
            version_id: self.header_text(&reply, "x-amz-version-id", 1024),
            server_side_encryption: self.header_text(&reply, "x-amz-server-side-encryption", 128),
        };
        if let Some(end) = reply.check() {
            return Err(fail("RequestFailed", Some(end)));
        }
        Ok(output)
        }).await
    }

    /// Obtains an owned download body with finite length and deadline limits.
    pub async fn get_object(
        &self,
        ctx: &RequestContext,
        input: GetObjectInput,
    ) -> Result<GetObjectOutput, Failure<GetObjectOutput>> {
        crate::wire::s3::finish("storage.GetObject", &self.sender, READ, async {
            const OP: &str = "storage.GetObject";
            let limit = match input.max_bytes {
                0 => DEFAULT_MAX_DOWNLOAD_BYTES,
                value if (1..i64::MAX).contains(&value) => value,
                _ => {
                    return Err(invalid(
                        "object input and finite download bound are required",
                        READ,
                    ));
                }
            };
            let path = object_path(&input.bucket, &input.key, READ)?;
            let mut reply = self
                .send_empty(ctx, OP, Method::GET, &path, &[], HeaderMap::new())
                .await
                .map_err(read_send)?;
            if reply.observed_status() != StatusCode::OK {
                return Err(Failure::new(
                    self.response_error_with_condition(OP, &mut reply, false)
                        .await,
                    None,
                    READ,
                ));
            }
            let fail =
                |code, end| Failure::new(object_error(OP, Some(&reply), code, end), None, READ);
            let length = self
                .content_length(&reply, false)
                .ok_or_else(|| fail("RequestFailed", None))?;
            if length > limit {
                return Err(fail("ObjectTooLarge", None));
            }
            let etag = self.first_header(&reply, "etag", 1024);
            let content_type = self.first_header(&reply, "content-type", 256);
            if let Some(end) = reply.check() {
                return Err(fail("RequestFailed", Some(end)));
            }
            Ok(GetObjectOutput {
                content_length: if reply.metadata_reflects(&length.to_string()) {
                    -1
                } else {
                    length
                },
                body: ObjectBody::new(reply, length, limit),
                etag,
                content_type,
            })
        })
        .await
    }

    pub(super) async fn send_empty(
        &self,
        ctx: &RequestContext,
        operation: &'static str,
        method: Method,
        path: &str,
        query: &[(&str, &str)],
        headers: HeaderMap,
    ) -> Result<Reply, SendFailure> {
        self.sender
            .send(
                ctx,
                Request {
                    operation,
                    method,
                    path,
                    query,
                    headers,
                    payload: Payload::Empty,
                },
            )
            .await
    }

    fn content_length(&self, reply: &Reply, screened: bool) -> Option<i64> {
        let headers = reply.headers().get_all(header::CONTENT_LENGTH);
        let mut values = headers.iter();
        let Some(value) = values.next() else {
            return Some(-1);
        };
        let value = value.to_str().ok()?;
        if values.any(|next| next.as_bytes() != value.as_bytes())
            || !value.bytes().all(|byte| byte.is_ascii_digit())
            || (screened && !self.metadata_value(reply, value, value.len()))
        {
            return None;
        }
        value.parse().ok()
    }

    pub(super) fn header_text(&self, reply: &Reply, name: &str, bound: usize) -> String {
        self.scalar_header(reply, name, bound)
            .unwrap_or_default()
            .to_owned()
    }

    pub(super) fn first_header(&self, reply: &Reply, name: &str, bound: usize) -> String {
        reply
            .headers()
            .get(name)
            .and_then(|value| std::str::from_utf8(value.as_bytes()).ok())
            .filter(|value| self.metadata_value(reply, value, bound))
            .unwrap_or_default()
            .to_owned()
    }
}

pub(super) fn read_send<T>(failure: SendFailure) -> Failure<T> {
    Failure::new(failure.error, None, READ)
}
