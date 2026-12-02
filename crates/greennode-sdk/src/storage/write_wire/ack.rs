use serde::Deserialize;
use serde_json::value::RawValue;

use super::*;
use crate::storage::project_write_models::ProjectRecord;
use crate::wire::strict_json::{Shape, ShapeField, validate_canonical_shape};

#[derive(Debug)]
pub(in crate::storage) struct ProjectWriteRefused;

impl crate::error::DetailValue for ProjectWriteRefused {}

pub(in crate::storage) struct ProjectEcho {
    pub(in crate::storage) record: ProjectRecord,
    pub(in crate::storage) checkout: bool,
}

impl ProjectEcho {
    pub(super) fn decode(raw: &RawValue) -> Option<Self> {
        let record = ProjectRecord::decode(raw)?;
        let checkout = record
            .fields
            .get("redirectUrl")
            .and_then(|raw| serde_json::from_str::<String>(raw.get()).ok())
            .is_some_and(|url| !url.trim().is_empty());
        Some(Self { record, checkout })
    }
}

pub(super) fn charge_decode(bytes: usize) -> bool {
    bytes <= CAP && active_budget().is_some_and(|budget| budget.charge(bytes.saturating_mul(4)))
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(in crate::storage) struct Ack {
    #[serde(skip)]
    pub(in crate::storage) status: Option<u16>,
    #[serde(skip)]
    pub(in crate::storage) acknowledged: Option<AcknowledgedId>,
    #[serde(skip)]
    pub(in crate::storage) sources: Option<SourceSet>,
    #[serde(skip)]
    pub(super) gone: Option<KeyAlreadyGone>,
    #[serde(skip)]
    pub(in crate::storage) project: Option<ProjectEcho>,
    #[serde(skip)]
    pub(in crate::storage) issued: Option<Secret>,
    pub(in crate::storage) success: Option<bool>,
    pub(in crate::storage) code: Option<Box<RawValue>>,
    pub(in crate::storage) error_msg: Option<String>,
    pub(in crate::storage) data: Option<Box<RawValue>>,
}

const fn member(name: &'static str) -> ShapeField<'static> {
    ShapeField {
        name,
        shape: Shape::Any,
    }
}

const ACK: Shape<'static> = Shape::Object(&[
    member("success"),
    member("code"),
    member("errorMsg"),
    member("data"),
    member("datas"),
    member("isNext"),
]);

pub(super) fn key_has_other_container(text: &str) -> bool {
    serde_json::from_str::<std::collections::BTreeMap<String, &RawValue>>(text).is_ok_and(
        |fields| {
            fields
                .keys()
                .any(|key| crate::wire::strict_json::field_matches("datas", key))
        },
    )
}

pub(super) fn decode(text: &str, status: u16) -> Option<Ack> {
    validate_canonical_shape(text.as_bytes(), &ACK, text.len()).ok()?;
    let mut ack: Ack = serde_json::from_str(text).ok()?;
    ack.success?;
    ack.status = Some(status);
    Some(ack)
}

pub(super) fn project_refusal_code(code: &str) -> bool {
    code.parse::<u16>()
        .is_ok_and(|code| matches!(code, 112 | 114 | 400..=499))
}

pub(super) fn project_refusal(
    op: &'static str,
    status: u16,
    code: &str,
    evidence: &Evidence,
) -> Error {
    api(
        op,
        Some(status),
        code,
        "server refused project write; response withheld",
        evidence,
    )
    .with_outer_detail(ProjectWriteRefused)
}

impl Ack {
    pub(super) fn id(&self, op: &str) -> Option<String> {
        let id = match op {
            CREATE_PROJECT => self.project.as_ref()?.record.project.id.clone(),
            CREATE_KEY => {
                let raw = self.data.as_deref()?.get();
                let fields: std::collections::BTreeMap<String, &RawValue> =
                    serde_json::from_str(raw).ok()?;
                serde_json::from_str(fields.get("userKeyId")?.get()).ok()?
            }
            _ => return None,
        };
        PathIds::Strict.allows(&id).then_some(id)
    }

    pub(in crate::storage) fn confirmation_sources(
        &self,
        op: &'static str,
    ) -> Result<SourceSet, Box<Error>> {
        self.acknowledged
            .as_ref()
            .map(AcknowledgedId::sources)
            .or_else(|| self.sources.clone())
            .ok_or_else(|| Box::new(unsafe_guard_response(op)))
    }

    pub(in crate::storage) fn code(&self) -> Option<String> {
        let raw = self.code.as_deref()?.get();
        match raw.as_bytes().first() {
            Some(b'"') => serde_json::from_str(raw).ok(),
            Some(b'-' | b'0'..=b'9') => Some(raw.to_owned()),
            _ => None,
        }
    }

    #[expect(
        clippy::result_large_err,
        reason = "Write failures retain the error and dispatch state"
    )]
    pub(in crate::storage) fn accepted(
        &self,
        op: &'static str,
        evidence: &Evidence,
        withheld: Option<&str>,
    ) -> Result<(), Failure<()>> {
        if self.success == Some(true) {
            return Ok(());
        }
        let code = self.code().unwrap_or_default();
        if matches!(op, CREATE_PROJECT | DELETE_PROJECT)
            && let Some(status) = self.status
            && project_refusal_code(&code)
        {
            return Err(sent(project_refusal(op, status, &code, evidence)));
        }
        let sanitized = sanitize_error_text(
            self.error_msg.as_deref().unwrap_or_default(),
            evidence.credentials(),
        );
        let text = sanitized.as_str();
        let message = withheld.unwrap_or_else(|| {
            text.get(..text.floor_char_boundary(text.len().min(256)))
                .unwrap_or_default()
        });
        let error = api(op, self.status, &code, message, evidence);
        let error = match &self.gone {
            Some(proof) => error.with_receipt_detail(proof.clone()),
            None => error,
        };
        Err(sent(error))
    }
}
