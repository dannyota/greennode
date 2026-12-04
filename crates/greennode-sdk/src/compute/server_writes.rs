use crate::wire::product::guard::{Guarded, SourceSet, decide_with_sources};

use crate::model::wire::{Field, go_json};
use crate::wire::strict_json;
use http::{Method, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::wire::product::{evidence::Evidence, options::AttemptCheck, redirect::Retry};
use crate::{ApiError, Error, ErrorClass, Failure, RequestContext, WriteDispatch, error::SafeText};

use super::floating;
use super::mutation::{
    Mutation, ReplyPolicy, Settlement, not_sent, safe_server, settlement_error, status,
    with_screened_advice,
};
use super::quotes::{add_user_data, path_id, required, server_info};
use super::wire::{api, invalid_input};
use super::{Client, CreateServerInput, Server, UnexpectedStatus};

mod create;
mod delete;
use create::{create_body, create_error};

const CREATE: Mutation = Mutation {
    id: "compute.CreateServer",
    template: "v2/{}/servers",
    method: Method::POST,
    retry: Retry::Once,
    overflow_overrides_status: false,
    success: &[StatusCode::ACCEPTED],
};
const DELETE: Mutation = Mutation {
    id: "compute.DeleteServer",
    template: "v2/{}/servers/{}",
    method: Method::DELETE,
    retry: Retry::Repeatable,
    overflow_overrides_status: false,
    success: &[StatusCode::ACCEPTED],
};
const DISK_ADVICE: &str = "a 400 can mean a disk type is not offered in ZoneID; list the zone's types with volume.ListVolumeTypes and ZoneID";
const USER_DATA_WITHHELD: &str = "server message withheld: it may quote user data";
const CREATE_UNKNOWN: &str = "create response had no id; the server may exist, list servers and match the name exactly before creating it again";
const CREATE_AMBIGUOUS: &str = "create may have already reached the server; list servers and match the name exactly before creating it again";

/// Result of ordering a server.
#[derive(Clone, Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct CreateServerOutput {
    /// The last confirmed server data, or the ID and requested name.
    pub server: Server,
    /// Quoted estimated monthly price in VND.
    pub monthly_price: f64,
}

crate::wire::product::output::public_fields!(CreateServerOutput {
    server,
    monthly_price
});

/// Options for deleting a server.
#[derive(Clone, Default)]
pub struct DeleteServerInput {
    /// Server to delete.
    pub server_id: String,
    /// Delete attached data volumes as well as the boot volume.
    pub delete_volumes: bool,
    /// Return after the acknowledgement without waiting for deletion.
    pub no_wait: bool,
}

crate::error::debug_record!(DeleteServerInput {
    server_id,
    delete_volumes,
    no_wait
});

/// Volumes requested for deletion or retained when a server is deleted.
#[derive(Clone, Default, Serialize)]
pub struct DeleteServerOutput {
    /// Volumes requested for deletion if `delete_volumes` was selected.
    #[serde(rename = "DeletedVolumeIDs")]
    pub deleted_volume_ids: Vec<String>,
    /// Data volumes whose deletion has not been confirmed.
    #[serde(rename = "KeptVolumeIDs")]
    pub kept_volume_ids: Vec<String>,
}

crate::wire::product::output::public_fields!(DeleteServerOutput {
    deleted_volume_ids,
    kept_volume_ids
});

#[expect(
    clippy::result_large_err,
    reason = "The public API returns Failure by value"
)]
impl Client {
    /// Checks inventory and pricing, sends one create, and confirms the result unless declined.
    pub async fn create_server(
        &self,
        ctx: &RequestContext,
        input: CreateServerInput,
    ) -> Result<CreateServerOutput, Failure<CreateServerOutput>> {
        crate::wire::product::exit::finish!("compute.CreateServer", async {
            #[cfg(any(test, feature = "test-support"))]
            self.session
                .record_origin_input(&input, Some(&CreateServerInput::default()));
            let mut evidence = Evidence::for_write();
            required(
                CREATE.id,
                &[
                    ("Name", !input.name.is_empty()),
                    ("ZoneID", !input.zone_id.is_empty()),
                    ("FlavorID", !input.flavor_id.is_empty()),
                    ("ImageID", !input.image_id.is_empty()),
                    ("VPCID", !input.vpc_id.is_empty()),
                    ("SubnetID", !input.subnet_id.is_empty()),
                    ("SecurityGroupIDs", !input.security_group_ids.is_empty()),
                    ("RootDiskSize", input.root_disk_size != 0),
                    ("RootDiskTypeID", !input.root_disk_type_id.is_empty()),
                ],
            )
            .map_err(|error| not_sent(*error))?;
            crate::quote::check_max_price(CREATE.id, input.max_price).map_err(not_sent)?;
            let floating_groups = input
                .attach_floating_ip
                .then(|| floating::groups(CREATE.id, &input.security_group_ids))
                .transpose()
                .map_err(|error| not_sent(*error))?;
            let watch = floating::FloatingWatch::default();
            let observer = |credentials: &_| watch.check(credentials);
            let attempt_check = input.attach_floating_ip.then_some(AttemptCheck(&observer));
            let info = server_info(CREATE.id, &input).map_err(|error| not_sent(*error))?;
            let body = create_body(&input).map_err(|error| not_sent(*error))?;
            self.guard_write(
                ctx,
                &json!([
                    body,
                    input.max_price,
                    input.user_data.as_ref().map(|data| data.expose_secret())
                ]),
                &mut evidence,
            )
            .map_err(|error| not_sent(*error))?;
            add_user_data(&input, &mut evidence);
            let preflight = self.server_deadline(ctx);
            let mut write_sources = self
                .refuse_server_name(&preflight, &input.name, &mut evidence, attempt_check)
                .await?;
            let snapshot = if let Some(ids) = &floating_groups {
                let (digest, snap_sources) = self
                    .exposure_snapshot(
                        &preflight,
                        ids,
                        input.allow_open_login,
                        &mut evidence,
                        attempt_check,
                        &write_sources,
                    )
                    .await
                    .map_err(|error| not_sent(*error))?;
                write_sources = snap_sources;
                Some(digest)
            } else {
                None
            };
            let quoted = self
                .create_quote(ctx, &input, info, &mut evidence, &write_sources)
                .await
                .map_err(|error| not_sent(*error))?;
            let quote = quoted.quote;
            if input.attach_floating_ip {
                watch
                    .retain_quote(&quote, &evidence)
                    .map_err(|error| not_sent(*error))?;
            }
            let price_sources = check_price(
                CREATE.id,
                &quoted.primary,
                quote.optimum_price,
                input.max_price,
                &evidence,
            )
            .map_err(|error| {
                let error = *error;
                if input.attach_floating_ip
                    && (error.has_class(ErrorClass::PriceAboveMax)
                        || error.has_class(ErrorClass::Unpriced))
                {
                    let reason = error.api_error().map_or("", ApiError::message);
                    let message = format!("conservative monthly estimate: {reason}");
                    not_sent(with_screened_advice(error, &message, &evidence))
                } else {
                    not_sent(error)
                }
            })?;
            write_sources.extend(&price_sources);
            write_sources.extend(&quoted.extra_sources);
            if let (Some(ids), Some(snapshot)) = (&floating_groups, snapshot) {
                let (current, snap_sources) = self
                    .exposure_snapshot(
                        ctx,
                        ids,
                        input.allow_open_login,
                        &mut evidence,
                        attempt_check,
                        &write_sources,
                    )
                    .await
                    .map_err(|error| not_sent(*error))?;
                write_sources = snap_sources;
                if current != snapshot {
                    let error = api(
                        "",
                        None,
                        "UnexpectedStatus",
                        "compute: unexpected status: security group snapshot changed",
                        &evidence,
                    )
                    .with_detail(UnexpectedStatus);
                    return Err(not_sent(error));
                }
            }
            let sensitive = input
                .user_data
                .as_ref()
                .is_some_and(|data| !data.expose_secret().is_empty());
            let policy =
                attempt_check.map_or_else(|| ReplyPolicy::from(sensitive), ReplyPolicy::Floating);
            let body = self
                .send_mutation(
                    ctx,
                    &CREATE,
                    (&[], Some(&body)),
                    policy,
                    &write_sources,
                    &mut evidence,
                )
                .await
                .map_err(|failed| create_error(failed, sensitive, &evidence))?;
            let receipt = create_id(&body, &evidence)
                .map_err(|error| Failure::new(*error, None, WriteDispatch::MayHaveBeenSent))?;
            let id = receipt
                .recheck(&evidence)
                .map_err(|error| Failure::new(*error, None, WriteDispatch::MayHaveBeenSent))?
                .to_owned();
            let mut server = Server {
                uuid: id.clone(),
                name: input.name,
                ..Server::default()
            };
            let mut settled_sources = SourceSet::default();
            let mut settlement = if input.no_wait {
                Ok(())
            } else {
                let empty = SourceSet::default();
                match self
                    .settle_server_with_attempt(
                        ctx,
                        (&id, Settlement::Created(&receipt)),
                        &empty,
                        &mut server,
                        &mut evidence,
                        attempt_check,
                    )
                    .await
                {
                    Ok(sources) => {
                        settled_sources = sources;
                        Ok(())
                    }
                    Err(error) => Err(error),
                }
            };
            if !input.no_wait
                && input.attach_floating_ip
                && settlement.is_ok()
                && !floating::address_settled(&server, &evidence)
            {
                settlement = self
                    .settle_server_with_attempt(
                        ctx,
                        (&id, Settlement::FloatingAddress(&receipt)),
                        &settled_sources,
                        &mut server,
                        &mut evidence,
                        attempt_check,
                    )
                    .await
                    .map(drop);
            }
            let safe_floating =
                !input.attach_floating_ip || floating::can_return_server(&server, &evidence);
            let output = receipt
                .recheck(&evidence)
                .ok()
                .and_then(|_| safe_server(server, &evidence))
                .filter(|_| {
                    safe_floating
                        && !evidence.output_reflects(&json!(quote.optimum_price))
                        && !evidence.reflects_fixed_two(quote.optimum_price)
                        && (!input.attach_floating_ip
                            || !evidence.identifier_output_reflects(&json!(quote.optimum_price)))
                        && (!input.attach_floating_ip
                            || !evidence.text_reflects(&crate::output_number::fixed_two(
                                quote.optimum_price,
                            )))
                })
                .map(|server| CreateServerOutput {
                    server,
                    monthly_price: quote.optimum_price,
                })
                .filter(|output| {
                    !input.attach_floating_ip || !evidence.serialized_output_reflects(output)
                });
            match (settlement, output) {
                (Ok(()), Some(output)) => Ok(output),
                (Ok(()), None) => Err(Failure::new(
                    invalid_response(&evidence),
                    None,
                    WriteDispatch::MayHaveBeenSent,
                )),
                (Err(error), output) => Err(Failure::new(
                    settlement_error(
                        CREATE.id,
                        *error,
                        "inspect get-server or list-servers before creating again",
                        &evidence,
                    ),
                    output,
                    WriteDispatch::MayHaveBeenSent,
                )),
            }
        })
    }
}

fn create_id(
    reply: &crate::wire::product::sender::Response,
    evidence: &Evidence,
) -> Result<crate::wire::product::guard::AcknowledgedId, Box<Error>> {
    let invalid = || Box::new(invalid_response(evidence));
    #[derive(Deserialize)]
    struct Acknowledgement {
        data: Option<Created>,
    }

    #[derive(Deserialize)]
    struct Created {
        uuid: Option<Field<String>>,
    }

    use strict_json::{Shape, ShapeField};
    const SHAPE: Shape<'_> = Shape::Object(&[ShapeField {
        name: "data",
        shape: Shape::Object(&[ShapeField {
            name: "uuid",
            shape: Shape::Any,
        }]),
    }]);
    let receipt = reply.clean_receipt().ok_or_else(invalid)?;
    let id = receipt.decode(|body| {
        let id = if body.is_empty() {
            String::new()
        } else {
            let text = go_json(body);
            strict_json::validate_exact_shape(text.as_bytes(), &SHAPE, text.len())
                .map_err(|_| invalid())?;
            serde_json::from_str::<Option<Acknowledgement>>(&text)
                .map_err(|_| invalid())?
                .and_then(|ack| ack.data)
                .and_then(|data| data.uuid)
                .map_or_else(String::new, |uuid| uuid.0)
        };
        if id.is_empty() {
            return Err(Box::new(api(
                CREATE.id,
                Some(202),
                "",
                CREATE_UNKNOWN,
                evidence,
            )));
        }
        if evidence.id_reflects(&id) || path_id(CREATE.id, "ServerID", &id).is_err() {
            return Err(invalid());
        }
        Ok(id)
    })?;
    receipt.bind_id(&id)
}

fn invalid_response(evidence: &Evidence) -> Error {
    api(
        CREATE.id,
        Some(202),
        "InvalidResponse",
        CREATE_AMBIGUOUS,
        evidence,
    )
}

pub(super) fn check_price<T>(
    op: &str,
    source: &Guarded<T>,
    quoted: f64,
    cap: f64,
    evidence: &Evidence,
) -> Result<SourceSet, Box<Error>> {
    let invalid = || {
        Box::new(api(
            "pricing.GetQuote",
            Some(200),
            "InvalidResponse",
            "invalid quote response; body withheld",
            evidence,
        ))
    };
    let priced = Guarded::price_from(source, evidence, quoted, cap).map_err(|_| invalid())?;
    let sources = priced.sources().map_err(|_| invalid())?.clone();
    let (quoted, cap) = priced.into_checked(evidence).map_err(|_| invalid())?;
    let (class, code, message) = if quoted == 0.0 {
        (
            ErrorClass::Unpriced,
            "Unpriced",
            format!(
                "vngcloud: quote priced the order at 0; refusing to order an unpriced paid resource: {op}: quote {quoted} VND"
            ),
        )
    } else if quoted > cap {
        (
            ErrorClass::PriceAboveMax,
            "PriceAboveMax",
            format!(
                "vngcloud: quoted price is above MaxPrice: {op}: quote {quoted:.0} VND exceeds MaxPrice {cap:.0} VND"
            ),
        )
    } else {
        return Ok(sources);
    };
    Err(Box::new(
        Error::new(class).with_cause(api("", None, code, &message, evidence)),
    ))
}
