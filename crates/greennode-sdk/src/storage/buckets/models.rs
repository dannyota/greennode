use crate::List;
use crate::model::wire::model;
use serde::Serialize;

model! {
    @ true;
    /// A vStorage bucket as reported by the management API.
    pub struct Bucket {
        /// Bucket name.
        name: String => "name", "Name";
        /// Number of objects.
        object_count: i64 => "count", "ObjectCount";
        /// Stored bytes.
        size_bytes: i64 => "size", "SizeBytes";
        /// Whether the bucket is public.
        is_public: bool => "isPublic", "IsPublic";
        /// Whether versioning is enabled.
        is_versioned: bool => "isVersioned", "IsVersioned";
        /// Creation date as reported by the provider.
        created_date: String => "createdDate", "CreatedDate";
        /// Last modification date as reported by the provider.
        last_modified: String => "lastModified", "LastModified";
        /// Provider bucket type.
        bucket_type: String => "type", "Type";
        /// Provider version location.
        version_location: String => "versionLocation", "VersionLocation";
    }
}

model! {
    @ true;
    /// One cross-origin rule for a bucket.
    pub struct CORSRule {
        /// Origins the rule matches.
        #[serde(serialize_with = "crate::model::wire::serialize_slice")]
        allowed_origins: Option<Vec<String>> => "allowedOrigins", "AllowedOrigins";
        /// Uppercase HTTP methods the rule allows.
        #[serde(serialize_with = "crate::model::wire::serialize_slice")]
        allowed_methods: Option<Vec<String>> => "allowedMethods", "AllowedMethods";
        /// Request headers the rule allows.
        #[serde(serialize_with = "crate::model::wire::serialize_slice")]
        allowed_headers: Option<Vec<String>> => "allowedHeaders", "AllowedHeaders";
        /// Seconds a browser may cache the preflight response.
        max_age_seconds: i64 => "maxAgeSeconds", "MaxAgeSeconds";
        /// On writes, expose the allowed headers to the browser.
        expose_allowed_headers: bool => "exposeAllowedHeaders", "ExposeAllowedHeaders";
        /// Provider-reported exposed headers. Writes ignore this field.
        #[serde(serialize_with = "crate::model::wire::serialize_slice")]
        exposed_headers: Option<Vec<String>> => "exposedHeaders", "ExposedHeaders";
    }
}

/// A bucket cannot be deleted without proof that it is empty.
pub struct BucketNotEmpty;

crate::error::debug_record!(BucketNotEmpty unit);

/// The bucket exists and its requested encryption setup needs confirmation.
pub struct BucketEncryptionIncomplete;

crate::error::debug_record!(BucketEncryptionIncomplete unit);

/// Input for `ListBuckets`.
#[derive(Clone, Default)]
pub struct ListBucketsInput {
    /// A catalog name or ID. Empty uses the configured region.
    pub region: String,
    /// The vStorage project identifier.
    pub project_id: String,
}

crate::error::debug_record!(ListBucketsInput { region, project_id });

/// Input for `GetBucket`.
#[derive(Clone, Default)]
pub struct GetBucketInput {
    /// A catalog name or ID. Empty uses the configured region.
    pub region: String,
    /// The vStorage project identifier.
    pub project_id: String,
    /// The vStorage bucket name.
    pub bucket: String,
}

crate::error::debug_record!(GetBucketInput {
    region,
    project_id,
    bucket
});

/// Input for `CreateBucket`.
#[derive(Clone, Default)]
pub struct CreateBucketInput {
    /// A catalog name or ID. Empty uses the configured region.
    pub region: String,
    /// The vStorage project identifier.
    pub project_id: String,
    /// The vStorage bucket name.
    pub bucket: String,
    /// Enable default encryption before returning.
    pub encryption: bool,
}

crate::error::debug_record!(CreateBucketInput {
    region,
    project_id,
    bucket,
    encryption
});

/// Input for `DeleteBucket`.
#[derive(Clone, Default)]
pub struct DeleteBucketInput {
    /// A catalog name or ID. Empty uses the configured region.
    pub region: String,
    /// The vStorage project identifier.
    pub project_id: String,
    /// The vStorage bucket name.
    pub bucket: String,
    /// Return after the delete is accepted.
    pub no_wait: bool,
}

crate::error::debug_record!(DeleteBucketInput {
    region,
    project_id,
    bucket,
    no_wait
});

/// Input for `GetBucketCORS`.
#[derive(Clone, Default)]
pub struct GetBucketCORSInput {
    /// A catalog name or ID. Empty uses the configured region.
    pub region: String,
    /// The vStorage project identifier.
    pub project_id: String,
    /// The vStorage bucket name.
    pub bucket: String,
}

crate::error::debug_record!(GetBucketCORSInput {
    region,
    project_id,
    bucket
});

/// Input for `PutBucketCORS`.
#[derive(Clone, Default)]
pub struct PutBucketCORSInput {
    /// A catalog name or ID. Empty uses the configured region.
    pub region: String,
    /// The vStorage project identifier.
    pub project_id: String,
    /// The vStorage bucket name.
    pub bucket: String,
    /// Replacement CORS rules. Supply at least one rule.
    pub rules: Vec<CORSRule>,
}

crate::error::debug_record!(PutBucketCORSInput {
    region,
    project_id,
    bucket,
    rules
});

/// Input for `DeleteBucketCORS`.
#[derive(Clone, Default)]
pub struct DeleteBucketCORSInput {
    /// A catalog name or ID. Empty uses the configured region.
    pub region: String,
    /// The vStorage project identifier.
    pub project_id: String,
    /// The vStorage bucket name.
    pub bucket: String,
}

crate::error::debug_record!(DeleteBucketCORSInput {
    region,
    project_id,
    bucket
});

/// Input for `GetBucketPolicy`.
#[derive(Clone, Default)]
pub struct GetBucketPolicyInput {
    /// A catalog name or ID. Empty uses the configured region.
    pub region: String,
    /// The vStorage project identifier.
    pub project_id: String,
    /// The vStorage bucket name.
    pub bucket: String,
}

crate::error::debug_record!(GetBucketPolicyInput {
    region,
    project_id,
    bucket
});

/// Input for `PutBucketPolicy`.
#[derive(Clone, Default)]
pub struct PutBucketPolicyInput {
    /// A catalog name or ID. Empty uses the configured region.
    pub region: String,
    /// The vStorage project identifier.
    pub project_id: String,
    /// The vStorage bucket name.
    pub bucket: String,
    /// The unchanged JSON policy document.
    pub policy: String,
}

crate::error::debug_record!(PutBucketPolicyInput {
    region,
    project_id,
    bucket,
    policy
});

/// Input for `DeleteBucketPolicy`.
#[derive(Clone, Default)]
pub struct DeleteBucketPolicyInput {
    /// A catalog name or ID. Empty uses the configured region.
    pub region: String,
    /// The vStorage project identifier.
    pub project_id: String,
    /// The vStorage bucket name.
    pub bucket: String,
}

crate::error::debug_record!(DeleteBucketPolicyInput {
    region,
    project_id,
    bucket
});

/// Input for `GetBucketEncryption`.
#[derive(Clone, Default)]
pub struct GetBucketEncryptionInput {
    /// A catalog name or ID. Empty uses the configured region.
    pub region: String,
    /// The vStorage project identifier.
    pub project_id: String,
    /// The vStorage bucket name.
    pub bucket_name: String,
}

crate::error::debug_record!(GetBucketEncryptionInput {
    region,
    project_id,
    bucket_name
});

/// Input for `PutBucketEncryption`.
#[derive(Clone, Default)]
pub struct PutBucketEncryptionInput {
    /// A catalog name or ID. Empty uses the configured region.
    pub region: String,
    /// The vStorage project identifier.
    pub project_id: String,
    /// The vStorage bucket name.
    pub bucket_name: String,
    /// Required target encryption state.
    pub enabled: Option<bool>,
}

crate::error::debug_record!(PutBucketEncryptionInput {
    region,
    project_id,
    bucket_name,
    enabled
});

/// Input for `GetBucketVersioning`.
#[derive(Clone, Default)]
pub struct GetBucketVersioningInput {
    /// A catalog name or ID. Empty uses the configured region.
    pub region: String,
    /// The vStorage project identifier.
    pub project_id: String,
    /// The vStorage bucket name.
    pub bucket: String,
}

crate::error::debug_record!(GetBucketVersioningInput {
    region,
    project_id,
    bucket
});

/// Input for `PutBucketVersioning`.
#[derive(Clone, Default)]
pub struct PutBucketVersioningInput {
    /// A catalog name or ID. Empty uses the configured region.
    pub region: String,
    /// The vStorage project identifier.
    pub project_id: String,
    /// The vStorage bucket name.
    pub bucket: String,
    /// Required target versioning state.
    pub enabled: Option<bool>,
}

crate::error::debug_record!(PutBucketVersioningInput {
    region,
    project_id,
    bucket,
    enabled
});

/// Result of `ListBuckets`.
pub type ListBucketsOutput = List<Bucket>;

/// Result of `GetBucket`.
#[derive(Clone, Default, Serialize)]
#[serde(transparent)]
pub struct GetBucketOutput {
    /// Bucket details.
    pub bucket: Bucket,
}

crate::wire::product::output::public_fields!(GetBucketOutput { bucket });

/// Result of `CreateBucket`.
#[derive(Clone, Default, Serialize)]
#[serde(transparent)]
pub struct CreateBucketOutput {
    /// Bucket details after creation.
    pub bucket: Bucket,
}

crate::wire::product::output::public_fields!(CreateBucketOutput { bucket });

/// Result of `DeleteBucket`.
#[derive(Clone, Default, Serialize)]
pub struct DeleteBucketOutput {}

crate::wire::product::output::public_fields!(DeleteBucketOutput {});

/// Result of `GetBucketCORS`.
#[derive(Clone, Default, Serialize)]
pub struct GetBucketCORSOutput {
    /// The configured cross-origin rules.
    #[serde(rename = "Rules")]
    pub rules: Vec<CORSRule>,
}

crate::wire::product::output::public_fields!(GetBucketCORSOutput { rules });

/// Result of `PutBucketCORS`.
#[derive(Clone, Default, Serialize)]
pub struct PutBucketCORSOutput {}

crate::wire::product::output::public_fields!(PutBucketCORSOutput {});

/// Result of `DeleteBucketCORS`.
#[derive(Clone, Default, Serialize)]
pub struct DeleteBucketCORSOutput {}

crate::wire::product::output::public_fields!(DeleteBucketCORSOutput {});

/// Result of `GetBucketPolicy`.
#[derive(Clone, Default, Serialize)]
pub struct GetBucketPolicyOutput {
    /// The provider policy text, or an empty string.
    #[serde(rename = "Policy")]
    pub policy: String,
}

crate::wire::product::output::public_fields!(GetBucketPolicyOutput { policy });

/// Result of `PutBucketPolicy`.
#[derive(Clone, Default, Serialize)]
pub struct PutBucketPolicyOutput {}

crate::wire::product::output::public_fields!(PutBucketPolicyOutput {});

/// Result of `DeleteBucketPolicy`.
#[derive(Clone, Default, Serialize)]
pub struct DeleteBucketPolicyOutput {}

crate::wire::product::output::public_fields!(DeleteBucketPolicyOutput {});

/// Result of `GetBucketEncryption`.
#[derive(Clone, Default, Serialize)]
pub struct GetBucketEncryptionOutput {
    /// Whether encryption is enabled.
    #[serde(rename = "Enabled")]
    pub enabled: bool,
}

crate::wire::product::output::public_fields!(GetBucketEncryptionOutput { enabled });

/// Result of `PutBucketEncryption`.
#[derive(Clone, Default, Serialize)]
pub struct PutBucketEncryptionOutput {}

crate::wire::product::output::public_fields!(PutBucketEncryptionOutput {});

/// Result of `GetBucketVersioning`.
#[derive(Clone, Default, Serialize)]
pub struct GetBucketVersioningOutput {
    /// Whether versioning is enabled.
    #[serde(rename = "Enabled")]
    pub enabled: bool,
    /// The status as reported by the provider.
    #[serde(rename = "Status")]
    pub status: String,
}

crate::wire::product::output::public_fields!(GetBucketVersioningOutput { enabled, status });

/// Result of `PutBucketVersioning`.
#[derive(Clone, Default, Serialize)]
pub struct PutBucketVersioningOutput {}

crate::wire::product::output::public_fields!(PutBucketVersioningOutput {});
