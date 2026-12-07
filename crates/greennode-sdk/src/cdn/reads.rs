use crate::wire::product::{
    evidence::Evidence,
    guard::{Guarded, SourceSet},
    output::{FieldScan, PublicOutput},
};
use bytes::Bytes;
use hmac::{Hmac, KeyInit, Mac};
use serde::Deserialize;
use serde_json::value::RawValue;
use std::collections::BTreeMap;

use crate::wire::product::lossy;
use sha2::Sha256;
use zeroize::Zeroizing;

use super::models::{flex_id, nullable};
use super::wire::{Call, convert, list, read_failure};
use super::{ApiKey, Certificate, Client, WebAccelerator, WebAcceleratorSummary, invalid};
use crate::wire::{
    product::options::PathIds,
    strict_json::{Shape, ShapeField},
};
use crate::{Error, ErrorClass, Failure, List, RequestContext, Secret};

const LIST_WEB: Call = Call::get("cdn.ListWebAccelerators", "v1/cdn/list");
pub(super) const GET_WEB: Call = Call {
    not_found: Some("no such CDN"),
    ..Call::get("cdn.GetWebAccelerator", "v1/cdn/detail/{}")
};
const LIST_CERTIFICATES: Call = Call {
    sensitive: true,
    ..Call::get("cdn.ListCertificates", "v1/certificate/list")
};
const GET_CERTIFICATE: Call = Call {
    sensitive: true,
    not_found: Some("no such certificate"),
    ..Call::get("cdn.GetCertificate", "v1/certificate/detail/{}")
};
const LIST_KEYS: Call = Call {
    sensitive: true,
    ..Call::get("cdn.ListAPIKeys", "v1/apikey/list")
};

/// Input for listing Web Accelerators.
#[derive(Clone, Copy, Default)]
pub struct ListWebAcceleratorsInput;

crate::error::debug_record!(ListWebAcceleratorsInput unit);

/// Web Accelerators in the account.
pub type ListWebAcceleratorsOutput = List<WebAcceleratorSummary>;

/// Input for a Web Accelerator detail read.
#[derive(Clone)]
pub struct GetWebAcceleratorInput {
    /// The Web Accelerator identifier.
    pub cdn_id: String,
}

crate::error::debug_record!(GetWebAcceleratorInput { cdn_id });

impl GetWebAcceleratorInput {
    /// Selects the Web Accelerator to read.
    pub fn new(cdn_id: impl Into<String>) -> Self {
        Self {
            cdn_id: cdn_id.into(),
        }
    }
}

/// The selected Web Accelerator.
#[derive(Clone, serde::Serialize)]
pub struct GetWebAcceleratorOutput {
    /// The configuration and status of the selected CDN.
    #[serde(rename = "WebAccelerator")]
    pub web_accelerator: WebAccelerator,
}

crate::wire::product::output::public_fields!(GetWebAcceleratorOutput { web_accelerator });

/// Input for listing certificates.
#[derive(Clone, Copy, Default)]
pub struct ListCertificatesInput;

crate::error::debug_record!(ListCertificatesInput unit);

/// Certificate metadata without PEM text.
pub type ListCertificatesOutput = List<Certificate>;

/// Input for a certificate detail read.
#[derive(Clone)]
pub struct GetCertificateInput {
    /// The certificate identifier.
    pub certificate_id: String,
}

crate::error::debug_record!(GetCertificateInput { certificate_id });

impl GetCertificateInput {
    /// Selects the certificate to read.
    pub fn new(certificate_id: impl Into<String>) -> Self {
        Self {
            certificate_id: certificate_id.into(),
        }
    }
}

/// The selected certificate and public PEM chain.
#[derive(Clone, serde::Serialize)]
pub struct GetCertificateOutput {
    /// The certificate detail.
    #[serde(rename = "Certificate")]
    pub certificate: Certificate,
}

crate::wire::product::output::public_fields!(GetCertificateOutput { certificate });

/// Input for listing API key metadata.
#[derive(Clone, Copy, Default)]
pub struct ListApiKeysInput;

crate::error::debug_record!(ListApiKeysInput unit);

/// API key metadata without key values.
pub type ListApiKeysOutput = List<ApiKey>;

#[derive(Deserialize, Default)]
#[serde(default)]
struct CertificateWire {
    #[serde(flatten)]
    certificate: Certificate,
    #[serde(rename = "privateKey", deserialize_with = "nullable")]
    private_key: String,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct ApiKeyWire {
    #[serde(flatten)]
    metadata: ApiKey,
    #[serde(deserialize_with = "nullable")]
    token: String,
}

#[derive(Deserialize)]
struct State {
    #[serde(rename = "cdnId", deserialize_with = "flex_id")]
    id: String,
    status: i64,
}

const STATE: Shape<'static> = Shape::Object(&[
    ShapeField {
        name: "cdnId",
        shape: Shape::Any,
    },
    ShapeField {
        name: "type",
        shape: Shape::Any,
    },
    ShapeField {
        name: "domainName",
        shape: Shape::Any,
    },
    ShapeField {
        name: "cdnDomain",
        shape: Shape::Any,
    },
    ShapeField {
        name: "cName",
        shape: Shape::Any,
    },
    ShapeField {
        name: "status",
        shape: Shape::Any,
    },
    ShapeField {
        name: "statusName",
        shape: Shape::Any,
    },
    ShapeField {
        name: "sslId",
        shape: Shape::Any,
    },
    ShapeField {
        name: "lbType",
        shape: Shape::Any,
    },
    ShapeField {
        name: "originHostHeader",
        shape: Shape::Any,
    },
    ShapeField {
        name: "failOverErrorCode",
        shape: Shape::Any,
    },
    ShapeField {
        name: "useSsl",
        shape: Shape::Any,
    },
    ShapeField {
        name: "useSmallFile",
        shape: Shape::Any,
    },
    ShapeField {
        name: "enableGzip",
        shape: Shape::Any,
    },
    ShapeField {
        name: "childrenRule",
        shape: Shape::Any,
    },
    ShapeField {
        name: "childrenAdvanceRule",
        shape: Shape::Any,
    },
    ShapeField {
        name: "upstreams",
        shape: Shape::Array(&Shape::Object(&[
            ShapeField {
                name: "cdnUpstreamId",
                shape: Shape::Any,
            },
            ShapeField {
                name: "priority",
                shape: Shape::Any,
            },
            ShapeField {
                name: "ipaddress",
                shape: Shape::Any,
            },
            ShapeField {
                name: "status",
                shape: Shape::Any,
            },
        ])),
    },
    ShapeField {
        name: "defaultRuleAction",
        shape: Shape::Array(&Shape::Object(&[
            ShapeField {
                name: "id",
                shape: Shape::Any,
            },
            ShapeField {
                name: "actionName",
                shape: Shape::Any,
            },
            ShapeField {
                name: "value",
                shape: Shape::Any,
            },
            ShapeField {
                name: "order",
                shape: Shape::Any,
            },
        ])),
    },
]);

#[derive(serde::Serialize)]
pub(super) struct WebDetail {
    pub(super) raw: Box<RawValue>,
    pub(super) status: i64,
    pub(super) model: WebAccelerator,
}

crate::error::debug_record!(WebDetail { raw, status, model });

impl PublicOutput for WebDetail {
    fn public_reflects(&self, scan: &FieldScan<'_>, identifier: bool) -> bool {
        scan.field(&self.raw, identifier, "data", "data")
            || scan.field(&self.status, identifier, "status", "status")
            || scan.field(&self.model, identifier, "model", "model")
    }
}

fn screened<T: serde::Serialize>(
    output: T,
    call: &Call,
    evidence: &Evidence,
) -> Result<T, Failure<T>> {
    if evidence.serialized_output_reflects(&output) {
        return Err(read_failure(evidence.screen_error(call.unexpected(200))));
    }
    Ok(output)
}

impl Client {
    /// Lists Web Accelerators in the account.
    pub async fn list_web_accelerators(
        &self,
        ctx: &RequestContext,
        _: ListWebAcceleratorsInput,
    ) -> Result<ListWebAcceleratorsOutput, Failure<ListWebAcceleratorsOutput>> {
        crate::wire::product::exit::finish!("cdn.ListWebAccelerators", async {
            #[cfg(any(test, feature = "test-support"))]
            self.session.record_origin_input(&(), Some(&()));
            let mut evidence = Evidence::new();
            let items = self
                .call_with_policy(
                    ctx,
                    &LIST_WEB,
                    (&[], Bytes::new()),
                    &SourceSet::default(),
                    &mut evidence,
                    |data, evidence, _reply| {
                        let mut items =
                            list::<WebAcceleratorSummary>(&LIST_WEB, data.as_deref(), true)
                                .map_err(|failure| Box::new(failure.into_parts().0))?;
                        for item in &mut items {
                            item.redact(evidence);
                        }
                        #[cfg(any(test, feature = "test-support"))]
                        _reply.record_projection(&items);
                        Ok(items)
                    },
                )
                .await
                .map_err(convert)?;
            screened(List { items }, &LIST_WEB, &evidence)
        })
    }

    /// Reads the Web Accelerator with the requested identifier.
    pub async fn get_web_accelerator(
        &self,
        ctx: &RequestContext,
        input: GetWebAcceleratorInput,
    ) -> Result<GetWebAcceleratorOutput, Failure<GetWebAcceleratorOutput>> {
        crate::wire::product::exit::finish!("cdn.GetWebAccelerator", async {
            crate::wire::product::exit::record_origins_unset!(self.session, input; cdn_id);
            if !PathIds::Strict.allows(&input.cdn_id) {
                return Err(invalid());
            }
            let mut evidence = Evidence::new();
            let mut detail = self
                .read_web_detail(ctx, GET_WEB.id, &input.cdn_id, &mut evidence)
                .await
                .map_err(convert)?;
            detail.model.redact(&evidence);
            screened(
                GetWebAcceleratorOutput {
                    web_accelerator: detail.model,
                },
                &GET_WEB,
                &evidence,
            )
        })
    }

    async fn read_web_detail(
        &self,
        ctx: &RequestContext,
        id: &'static str,
        cdn_id: &str,
        evidence: &mut Evidence,
    ) -> Result<WebDetail, Failure<()>> {
        let call = Call { id, ..GET_WEB };
        let mut user_uuids = Vec::new();
        let detail = self
            .call_with_policy(
                ctx,
                &call,
                (&[cdn_id], Bytes::new()),
                &SourceSet::default(),
                evidence,
                |data, evidence, _reply| {
                    let detail = decode_web_detail(
                        &call,
                        cdn_id,
                        data,
                        evidence.field_names(),
                        &mut user_uuids,
                    )?;
                    #[cfg(any(test, feature = "test-support"))]
                    _reply.record_projection(&detail.model);
                    Ok(detail)
                },
            )
            .await?;
        for uuid in user_uuids {
            evidence.add_received_redaction(&uuid);
        }
        Ok(detail)
    }

    pub(super) async fn read_guard_detail(
        &self,
        ctx: &RequestContext,
        id: &'static str,
        cdn_id: &str,
        sources: &SourceSet,
        evidence: &mut Evidence,
        poll: bool,
    ) -> Result<Guarded<WebDetail>, Failure<()>> {
        let guard = super::wire::GuardCall(Call { id, ..GET_WEB }, poll);
        let mut user_uuids = Vec::new();
        let detail = self
            .call_guard_source(ctx, &guard, &[cdn_id], sources, evidence, |call, data| {
                decode_web_detail(
                    call,
                    cdn_id,
                    data,
                    crate::wire::strict_json::FieldNames::Canonical,
                    &mut user_uuids,
                )
            })
            .await?;
        for uuid in user_uuids {
            evidence.add_received_redaction(&uuid);
        }
        Ok(detail)
    }

    /// Lists certificate metadata without PEM text.
    pub async fn list_certificates(
        &self,
        ctx: &RequestContext,
        _: ListCertificatesInput,
    ) -> Result<ListCertificatesOutput, Failure<ListCertificatesOutput>> {
        crate::wire::product::exit::finish!("cdn.ListCertificates", async {
            #[cfg(any(test, feature = "test-support"))]
            self.session.record_origin_input(&(), Some(&()));
            let mut evidence = Evidence::new();
            let items = self
                .call_with_policy(
                    ctx,
                    &LIST_CERTIFICATES,
                    (&[], Bytes::new()),
                    &SourceSet::default(),
                    &mut evidence,
                    |data, evidence, _reply| {
                        let rows =
                            list::<CertificateWire>(&LIST_CERTIFICATES, data.as_deref(), true)
                                .map_err(|failure| Box::new(failure.into_parts().0))?;
                        let mut items = Vec::with_capacity(rows.len());
                        for row in rows {
                            if !evidence.add_issued_secret(&Secret::new(row.private_key)) {
                                return Err(Box::new(Error::new(ErrorClass::InvalidInput)));
                            }
                            let mut certificate = row.certificate;
                            certificate.certificate.clear();
                            certificate.ca_root.clear();
                            items.push(certificate);
                        }
                        for certificate in &mut items {
                            certificate.redact(evidence);
                        }
                        #[cfg(any(test, feature = "test-support"))]
                        _reply.record_projection(&items);
                        Ok(items)
                    },
                )
                .await
                .map_err(convert)?;
            screened(List { items }, &LIST_CERTIFICATES, &evidence)
        })
    }

    /// Reads certificate metadata and its public PEM chain.
    pub async fn get_certificate(
        &self,
        ctx: &RequestContext,
        input: GetCertificateInput,
    ) -> Result<GetCertificateOutput, Failure<GetCertificateOutput>> {
        crate::wire::product::exit::finish!("cdn.GetCertificate", async {
            crate::wire::product::exit::record_origins_unset!(self.session, input; certificate_id);
            if !PathIds::Strict.allows(&input.certificate_id) {
                return Err(invalid());
            }
            let mut evidence = Evidence::new();
            let certificate = self
                .call_with_policy(
                    ctx,
                    &GET_CERTIFICATE,
                    (&[&input.certificate_id], Bytes::new()),
                    &SourceSet::default(),
                    &mut evidence,
                    |data, evidence, _reply| {
                        let row: CertificateWire = data
                            .as_deref()
                            .and_then(|data| lossy::from_slice(data.get().as_bytes()).ok())
                            .ok_or_else(|| Box::new(GET_CERTIFICATE.unexpected(200)))?;
                        if !evidence.add_issued_secret(&Secret::new(row.private_key)) {
                            return Err(Box::new(Error::new(ErrorClass::InvalidInput)));
                        }
                        let mut certificate = row.certificate;
                        certificate.redact(evidence);
                        #[cfg(any(test, feature = "test-support"))]
                        _reply.record_projection(&certificate);
                        Ok(certificate)
                    },
                )
                .await
                .map_err(convert)?;
            screened(
                GetCertificateOutput { certificate },
                &GET_CERTIFICATE,
                &evidence,
            )
        })
    }

    /// Lists key metadata and marks the key used for this request.
    pub async fn list_api_keys(
        &self,
        ctx: &RequestContext,
        _: ListApiKeysInput,
    ) -> Result<ListApiKeysOutput, Failure<ListApiKeysOutput>> {
        crate::wire::product::exit::finish!("cdn.ListAPIKeys", async {
            #[cfg(any(test, feature = "test-support"))]
            self.session.record_origin_input(&(), Some(&()));
            let mut evidence = Evidence::new();
            let items = self
                .call_with_policy(
                    ctx,
                    &LIST_KEYS,
                    (&[], Bytes::new()),
                    &SourceSet::default(),
                    &mut evidence,
                    |data, evidence, _reply| {
                        let rows = list::<ApiKeyWire>(&LIST_KEYS, data.as_deref(), false)
                            .map_err(|failure| Box::new(failure.into_parts().0))?;
                        let key = self
                            .session
                            .cdn_key()
                            .ok_or_else(|| Box::new(Error::new(ErrorClass::NoCredentials)))?;
                        let comparator = {
                            let mut comparison_key = Zeroizing::new([0; 32]);
                            getrandom::fill(comparison_key.as_mut())
                                .map_err(|_| Box::new(Error::new(ErrorClass::Api)))?;
                            Hmac::<Sha256>::new_from_slice(comparison_key.as_ref())
                                .map_err(|_| Box::new(Error::new(ErrorClass::Api)))?
                        };
                        let mut expected = comparator.clone();
                        expected.update(key.expose_secret().as_bytes());
                        let expected = expected.finalize().into_bytes();
                        let mut items = Vec::with_capacity(rows.len());
                        for row in rows {
                            let mut metadata = row.metadata;
                            let token = Secret::new(row.token);
                            if !evidence.add_issued_secret(&token) {
                                return Err(Box::new(Error::new(ErrorClass::InvalidInput)));
                            }
                            let mut tag = comparator.clone();
                            tag.update(token.expose_secret().as_bytes());
                            metadata.current = !token.expose_secret().is_empty()
                                && tag.verify_slice(&expected).is_ok();
                            items.push(metadata);
                        }
                        for metadata in &mut items {
                            metadata.redact(evidence);
                        }
                        #[cfg(any(test, feature = "test-support"))]
                        _reply.record_projection(&items);
                        Ok(items)
                    },
                )
                .await
                .map_err(convert)?;
            screened(List { items }, &LIST_KEYS, &evidence)
        })
    }
}

fn decode_web_detail(
    call: &Call,
    cdn_id: &str,
    data: Option<Box<serde_json::value::RawValue>>,
    names: crate::wire::strict_json::FieldNames,
    user_uuids: &mut Vec<Secret>,
) -> Result<WebDetail, Box<Error>> {
    let malformed = || Box::new(call.unexpected(200));
    let raw = data.ok_or_else(malformed)?;
    let (state, mut model, uuids): (State, WebAccelerator, Vec<Secret>) =
        lossy::with_normalized(raw.get().as_bytes(), |text| {
            if names.has_case_variant(text.as_bytes(), &STATE) {
                return Err(Box::new(
                    crate::wire::product::operation::unsafe_guard_response(call.id),
                ));
            }
            names
                .validate(text.as_bytes(), &STATE, text.len())
                .map_err(|_| malformed())?;
            let state: State = serde_json::from_str(text).map_err(|_| malformed())?;
            if state.id != cdn_id {
                return Err(malformed());
            }
            let model = serde_json::from_str(text).map_err(|_| malformed())?;
            let fields: BTreeMap<String, &RawValue> =
                serde_json::from_str(text).map_err(|_| malformed())?;
            let mut uuids = Vec::new();
            for (key, raw) in fields {
                if crate::wire::strict_json::field_matches(&key, "userUuid") {
                    let uuid: Option<String> =
                        serde_json::from_str(raw.get()).map_err(|_| malformed())?;
                    uuids.extend(uuid.filter(|value| !value.is_empty()).map(Secret::new));
                }
            }
            Ok((state, model, uuids))
        })?;
    user_uuids.extend(uuids);
    model.status = super::Field::Value(state.status);
    Ok(WebDetail {
        raw,
        status: state.status,
        model,
    })
}
