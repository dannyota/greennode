use serde::Serialize;

use super::{Client, S3Key};
use crate::{
    Secret,
    wire::product::{
        evidence::{HeldEvidence, Redactor},
        guard::{CachedSources, DetachedAcknowledgement},
    },
};

/// Storage key creation returned no usable secret.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct NoSecret;

/// Selects a project for a new S3 key.
#[derive(Clone)]
pub struct CreateS3KeyInput {
    /// Name or ID from the region catalog.
    pub region: String,
    /// vStorage project identifier.
    pub project_id: String,
}

impl CreateS3KeyInput {
    /// Selects a project in the configured region.
    pub fn new(project_id: impl Into<String>) -> Self {
        Self {
            region: String::new(),
            project_id: project_id.into(),
        }
    }
}

/// Metadata and the one-time secret for a newly issued S3 key.
#[derive(Serialize)]
pub struct CreateS3KeyOutput {
    #[serde(flatten)]
    pub(super) key: S3Key,
    #[serde(rename = "SecretKey")]
    pub(super) secret_key: Secret,
    #[serde(skip)]
    pub(super) evidence: HeldEvidence,
    #[serde(skip)]
    pub(super) acknowledged: DetachedAcknowledgement,
    #[serde(skip)]
    pub(super) client: Client,
    #[serde(skip)]
    pub(super) region_id: String,
    #[serde(skip)]
    pub(super) region_sources: CachedSources,
}

crate::error::debug_record!(CreateS3KeyOutput => |self, f| {
    f.debug_struct("CreateS3KeyOutput")
        .field("key", &self.key)
        .finish_non_exhaustive()
});

impl CreateS3KeyOutput {
    /// Returns the new key's metadata from the provider.
    pub fn key(&self) -> &S3Key {
        &self.key
    }

    /// Borrows the issued secret for one-time delivery.
    pub fn secret_key(&self) -> &Secret {
        &self.secret_key
    }

    /// Screens a proposed display value against the secrets observed during creation.
    pub fn redact_reflections<'a>(&self, text: &'a str) -> &'a str {
        if self.evidence.id_reflects(text) {
            "<redacted>"
        } else {
            text
        }
    }
}

/// Selects an S3 key for deletion.
pub struct DeleteS3KeyInput {
    /// Name or ID from the region catalog.
    pub region: String,
    /// vStorage project identifier.
    pub project_id: String,
    /// ID of the S3 key to delete.
    pub user_key_id: String,
}

impl DeleteS3KeyInput {
    /// Selects a key in a vStorage project.
    pub fn new(project_id: impl Into<String>, user_key_id: impl Into<String>) -> Self {
        Self {
            region: String::new(),
            project_id: project_id.into(),
            user_key_id: user_key_id.into(),
        }
    }
}

/// Selects a project key and a service account to attach it to.
pub struct AttachS3KeyInput {
    /// Name or ID from the region catalog.
    pub region: String,
    /// vStorage project identifier.
    pub project_id: String,
    /// ID of the S3 key to attach.
    pub user_key_id: String,
    /// IAM service-account ID without a prefix.
    pub service_account_id: String,
}

impl AttachS3KeyInput {
    /// Selects a key and its intended service account.
    pub fn new(
        project_id: impl Into<String>,
        user_key_id: impl Into<String>,
        service_account_id: impl Into<String>,
    ) -> Self {
        Self {
            region: String::new(),
            project_id: project_id.into(),
            user_key_id: user_key_id.into(),
            service_account_id: service_account_id.into(),
        }
    }
}

/// Selects an S3 key to detach from its current service account.
#[derive(Clone)]
pub struct DetachS3KeyInput {
    /// Name or ID from the region catalog.
    pub region: String,
    /// vStorage project identifier.
    pub project_id: String,
    /// ID of the S3 key to detach.
    pub user_key_id: String,
}

impl DetachS3KeyInput {
    /// Selects a key in a vStorage project.
    pub fn new(project_id: impl Into<String>, user_key_id: impl Into<String>) -> Self {
        Self {
            region: String::new(),
            project_id: project_id.into(),
            user_key_id: user_key_id.into(),
        }
    }
}

/// Selects a vStorage project and service account for principal registration.
#[derive(Clone)]
pub struct EnsureServiceAccountPrincipalInput {
    /// Name or ID from the region catalog.
    pub region: String,
    /// vStorage project identifier.
    pub project_id: String,
    /// IAM service-account ID without a prefix.
    pub service_account_id: String,
}

impl EnsureServiceAccountPrincipalInput {
    /// Selects a vStorage project and service account.
    pub fn new(project_id: impl Into<String>, service_account_id: impl Into<String>) -> Self {
        Self {
            region: String::new(),
            project_id: project_id.into(),
            service_account_id: service_account_id.into(),
        }
    }
}

/// Acknowledgement of key deletion.
#[derive(Clone, Copy, Default, Serialize)]
pub struct DeleteS3KeyOutput {}
/// Acknowledgement of key attachment.
#[derive(Clone, Copy, Default, Serialize)]
pub struct AttachS3KeyOutput {}
/// Acknowledgement of key detachment.
#[derive(Clone, Copy, Default, Serialize)]
pub struct DetachS3KeyOutput {}

/// The vStorage sub-user and its canonical principal ARN.
#[derive(Clone, PartialEq, Eq, Serialize)]
pub struct EnsureServiceAccountPrincipalOutput {
    /// Storage sub-user identifier of the service account.
    #[serde(rename = "SubUserID")]
    pub sub_user_id: String,
    /// Principal ARN used in bucket policies.
    #[serde(rename = "PrincipalARN")]
    pub principal_arn: String,
}

impl crate::wire::product::output::PublicOutput for CreateS3KeyOutput {
    fn public_reflects(
        &self,
        scan: &crate::wire::product::output::FieldScan<'_>,
        identifier: bool,
    ) -> bool {
        self.key.public_reflects(scan, identifier)
    }
}
crate::wire::product::output::public_fields!(DeleteS3KeyOutput {});
crate::wire::product::output::public_fields!(AttachS3KeyOutput {});
crate::wire::product::output::public_fields!(DetachS3KeyOutput {});
crate::wire::product::output::public_fields!(EnsureServiceAccountPrincipalOutput {
    sub_user_id,
    principal_arn
});

crate::error::debug_record!(NoSecret unit);
crate::error::debug_record!(CreateS3KeyInput { region, project_id });
crate::error::debug_record!(DetachS3KeyInput {
    region,
    project_id,
    user_key_id
});

crate::error::debug_record!(EnsureServiceAccountPrincipalInput {
    region,
    project_id,
    service_account_id
});
