use std::collections::BTreeMap;

use serde::{Serialize, Serializer};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use tokio::io::{AsyncRead, AsyncSeek};

use super::ObjectBody;

/// Maximum byte length of a single PUT.
pub const MAX_PUT_OBJECT_SIZE: i64 = 5_000_000_000;
/// Download bound used when the caller supplies zero.
pub const DEFAULT_MAX_DOWNLOAD_BYTES: i64 = 5_000_000_000;

/// Selects a single bounded page of names in a bucket.
#[derive(Clone, Default)]
pub struct ListObjectsInput {
    /// Bucket to list.
    pub bucket: String,
    /// Exact UTF-8 prefix, up to 1024 bytes.
    pub prefix: String,
    /// Grouping delimiter, either empty or `/`.
    pub delimiter: String,
    /// Opaque continuation token from a previous page.
    pub continuation_token: String,
    /// Maximum number of objects and common prefixes. Zero selects 1000.
    pub max_keys: i32,
}

/// Metadata for a listed object.
#[derive(Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct ObjectSummary {
    /// Exact object key.
    pub key: String,
    /// Size in bytes.
    pub size: i64,
    /// Optional opaque entity tag.
    #[serde(rename = "ETag")]
    pub etag: String,
    /// Last modification time, when present and valid.
    #[serde(serialize_with = "timestamp")]
    pub last_modified: Option<OffsetDateTime>,
    /// Optional storage class.
    pub storage_class: String,
}

/// One page of object metadata and common prefixes.
#[derive(Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct ListObjectsOutput {
    /// Objects returned by this page.
    pub items: Vec<ObjectSummary>,
    /// Prefix groups returned by this page.
    pub common_prefixes: Vec<String>,
    /// Requested combined page bound.
    pub max_keys: i32,
    /// Whether another page is available.
    pub is_truncated: bool,
    /// Opaque token for the next explicit request.
    pub next_continuation_token: String,
}

/// Selects the exact object key to inspect.
#[derive(Clone, Default)]
pub struct HeadObjectInput {
    /// Bucket containing the object.
    pub bucket: String,
    /// Exact object key.
    pub key: String,
}

/// Screened object metadata from HEAD.
#[derive(Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct HeadObjectOutput {
    /// Object size in bytes, or -1 when absent.
    pub content_length: i64,
    /// Optional opaque entity tag.
    #[serde(rename = "ETag")]
    pub etag: String,
    /// Optional content type.
    pub content_type: String,
    /// Last modification time, when present and valid.
    #[serde(serialize_with = "timestamp")]
    pub last_modified: Option<OffsetDateTime>,
    /// Screened metadata with lowercase names and the S3 prefix removed.
    pub metadata: BTreeMap<String, String>,
    /// Optional observed version ID.
    #[serde(rename = "VersionID")]
    pub version_id: String,
    /// Optional observed server-side encryption mode.
    pub server_side_encryption: String,
}

/// Selects an exact object key and a finite download bound.
#[derive(Clone, Default)]
pub struct GetObjectInput {
    /// Bucket containing the object.
    pub bucket: String,
    /// Exact object key.
    pub key: String,
    /// Maximum download size in bytes. Zero uses the default.
    pub max_bytes: i64,
}

/// Screened download metadata and an owned body.
#[derive(Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct GetObjectOutput {
    /// Bounded body which must reach clean EOF to confirm completion.
    #[serde(skip)]
    pub body: ObjectBody,
    /// Declared size in bytes, or -1 when absent or withheld.
    pub content_length: i64,
    /// Optional opaque entity tag.
    #[serde(rename = "ETag")]
    pub etag: String,
    /// Optional content type.
    pub content_type: String,
}

crate::error::debug_record!(GetObjectOutput => |self, f| {
    f.debug_struct("GetObjectOutput")
        .field("content_length", &self.content_length)
        .field("etag", &self.etag)
        .field("content_type", &self.content_type)
        .finish()
});

/// A seekable, asynchronously readable upload source.
pub trait ObjectSource: AsyncRead + AsyncSeek + Send + Unpin {}
impl<T: AsyncRead + AsyncSeek + Send + Unpin> ObjectSource for T {}

/// Selects a destination and borrows the entire seekable upload source.
pub struct PutObjectInput<'a> {
    /// Destination bucket.
    pub bucket: String,
    /// Exact destination key.
    pub key: String,
    /// Source starting at offset zero. The caller retains ownership.
    pub body: &'a mut dyn ObjectSource,
    /// Declared source length, through [`MAX_PUT_OBJECT_SIZE`].
    pub content_length: i64,
    /// Permits unconditional replacement of the current key.
    pub replace: bool,
}

/// Accepted upload metadata.
#[derive(Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct PutObjectOutput {
    /// Accepted byte count.
    pub content_length: i64,
    /// SHA-256 of the validated source bytes.
    #[serde(rename = "SHA256")]
    pub sha256: String,
    /// Optional opaque entity tag.
    #[serde(rename = "ETag")]
    pub etag: String,
}

/// Selects distinct source and destination names in the client's region.
#[derive(Clone, Default)]
pub struct CopyObjectInput {
    /// Source bucket.
    pub source_bucket: String,
    /// Exact source key.
    pub source_key: String,
    /// Destination bucket.
    pub bucket: String,
    /// Exact destination key.
    pub key: String,
    /// Explicitly authorizes replacement and must be true.
    pub replace: bool,
}

/// Screened copy metadata. Version fields are observations.
#[derive(Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct CopyObjectOutput {
    /// Optional opaque entity tag.
    #[serde(rename = "ETag")]
    pub etag: String,
    /// Last modification time, when present and valid.
    #[serde(serialize_with = "timestamp")]
    pub last_modified: Option<OffsetDateTime>,
    /// Optional destination version ID.
    #[serde(rename = "VersionID")]
    pub version_id: String,
    /// Optional source version ID.
    #[serde(rename = "SourceVersionID")]
    pub source_version_id: String,
    /// Optional observed server-side encryption mode.
    pub server_side_encryption: String,
}

/// Selects the current object name for unconditional deletion.
#[derive(Clone, Default)]
pub struct DeleteObjectInput {
    /// Bucket containing the current key.
    pub bucket: String,
    /// Exact key to delete.
    pub key: String,
}

/// Optional observations from an accepted deletion.
#[derive(Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct DeleteObjectOutput {
    /// Whether a delete marker was reported.
    pub delete_marker: Option<bool>,
    /// Optional observed version ID.
    #[serde(rename = "VersionID")]
    pub version_id: String,
}

fn timestamp<S: Serializer>(
    value: &Option<OffsetDateTime>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    match value {
        Some(value) => {
            serializer.serialize_str(&value.format(&Rfc3339).map_err(serde::ser::Error::custom)?)
        }
        None => serializer.serialize_none(),
    }
}

crate::wire::product::output::public_fields!(ObjectSummary {
    key,
    size,
    etag,
    last_modified,
    storage_class
});
crate::wire::product::output::public_fields!(ListObjectsOutput {
    items,
    common_prefixes,
    max_keys,
    is_truncated,
    next_continuation_token
});
crate::wire::product::output::public_fields!(HeadObjectOutput {
    content_length,
    etag,
    content_type,
    last_modified,
    metadata,
    version_id,
    server_side_encryption
});
crate::wire::product::output::public_fields!(PutObjectOutput {
    content_length,
    sha256,
    etag
});
crate::wire::product::output::public_fields!(CopyObjectOutput {
    etag,
    last_modified,
    version_id,
    source_version_id,
    server_side_encryption
});
crate::wire::product::output::public_fields!(DeleteObjectOutput {
    delete_marker,
    version_id
});

crate::wire::product::output::public_fields!(custom_debug GetObjectOutput { body, content_length, etag, content_type });
