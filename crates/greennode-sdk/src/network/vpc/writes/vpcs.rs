use std::time::Duration;

use http::{Method, StatusCode};
use serde_json::json;

use crate::{Failure, RequestContext, WriteDispatch};

use super::super::super::Client;
use super::models::*;
use super::wire::{
    CREATE_BOUND, INTERVAL, NetworkWriteError, Request, Write, ipv4_prefix, is_4xx, not_sent,
};

const CREATE: Request = Request::new(
    "network.CreateVPC",
    "v2/{}/networks",
    &Method::POST,
    &[StatusCode::OK],
);
const UPDATE: Request = Request::new(
    "network.UpdateVPC",
    "v2/{}/networks/{}",
    &Method::PATCH,
    &[StatusCode::OK],
)
.repeatable();
const DELETE: Request = Request::new(
    "network.DeleteVPC",
    "v2/{}/networks/{}",
    &Method::DELETE,
    &[StatusCode::OK],
)
.repeatable()
.withheld("request failed; response withheld");
const ENABLE_DNS: Request = Request::new(
    "network.EnableVPCPrivateDNS",
    "v2/{}/networks/{}/enableDns",
    &Method::PATCH,
    &[StatusCode::OK],
)
.once();
const CREATE_ADVICE: &str =
    "the VPC may exist, list vpcs and match the name exactly before creating it again";

#[expect(
    clippy::result_large_err,
    reason = "SDK failures are returned by value"
)]
impl Client {
    /// Creates a VPC and optionally waits for it to become active.
    pub async fn create_vpc(
        &self,
        ctx: &RequestContext,
        input: CreateVpcInput,
    ) -> Result<CreateVpcOutput, Failure<CreateVpcOutput>> {
        crate::wire::product::exit::finish!("network.CreateVPC", async {
            crate::wire::product::exit::record_origins_unset!(self.session, input; name, cidr, no_wait);
            let mut write = Write::new(
                self,
                ctx,
                crate::wire::product::evidence::Evidence::for_write(),
            )?;
            write.check(
                CREATE.id,
                &[("Name", &input.name), ("CIDR", &input.cidr)],
                &[],
            )?;
            ipv4_prefix(CREATE.id, &input.cidr)?;
            let reply = write
                .send(
                    CREATE,
                    &[],
                    Some(json!({"name": input.name, "cidr": input.cidr})),
                )
                .await
                .map_err(|error| write.advise(error, CREATE_ADVICE))?;
            let mut vpc = write.created(
                CREATE,
                reply,
                true,
                |row: &super::super::models::Vpc| &row.uuid,
                !input.no_wait,
                CREATE_ADVICE,
            )?;
            if input.no_wait {
                return Ok(CreateVpcOutput { vpc });
            }
            let id = vpc.uuid.clone();
            let resource = format!("VPC {id}");
            let result = write.settle(CREATE_BOUND, INTERVAL,
            &format!("{}: {resource} did not reach ACTIVE within 3m0s; the VPC exists and this create must not be repeated", CREATE.id),
            async |write, ctx| {
                vpc = { let receipt_decision = {
                    let result = write.vpc(ctx, &id).await;
                    match result {
                        Err(error) => {
                            match write.use_absence(&error, super::wire::VPC_ABSENCE, &[&id]) {
                                Ok(absent) => (Err(error), absent),
                                Err(refusal) => return Err(refusal.map_terminal(error, |cause| write.settled_error(&format!("{}: {resource}", CREATE.id), cause))),
                            }
                        }
                        Ok(value) => (Ok(value), false),
                    }
                }; match receipt_decision {
                    (Ok(row), _) => row,
                    (Err(_), true) => return Ok(None),
                    (Err(error), _) => return Err(write.settled_error(&format!("{}: {resource}", CREATE.id), error)),
                } };
                match vpc.status.as_str() {
                    "ACTIVE" => Ok(Some(())),
                    "ERROR" => Err(write.status_error(CREATE.id, &resource)),
                    _ => Ok(None),
                }
            }).await;
            write.outcome(CREATE.id, vpc, result, |vpc| CreateVpcOutput { vpc })
        })
    }

    /// Renames a VPC and reads the result after the patch.
    pub async fn update_vpc(
        &self,
        ctx: &RequestContext,
        input: UpdateVpcInput,
    ) -> Result<UpdateVpcOutput, Failure<UpdateVpcOutput>> {
        crate::wire::product::exit::finish!("network.UpdateVPC", async {
            crate::wire::product::exit::record_origins_unset!(self.session, input; vpc_id, name);
            let mut write = Write::new(
                self,
                ctx,
                crate::wire::product::evidence::Evidence::for_write(),
            )?;
            let id = &input.vpc_id;
            write.check(UPDATE.id, &[("Name", &input.name)], &[("VPCID", id)])?;
            let _ = write
                .send(UPDATE, &[id], Some(json!({"name": input.name})))
                .await?;
            match write.renamed_vpc(id).await {
                Ok(vpc) => Ok(UpdateVpcOutput { vpc }),
                Err(error) => {
                    let vpc = super::super::models::Vpc {
                        uuid: input.vpc_id,
                        name: input.name,
                        ..Default::default()
                    };
                    let error =
                        write.settled_error(&format!("{}: VPC {}", UPDATE.id, vpc.uuid), error);
                    write.outcome(UPDATE.id, vpc, Err(error), |vpc| UpdateVpcOutput { vpc })
                }
            }
        })
    }

    /// Deletes an unused VPC and optionally waits until it is absent.
    pub async fn delete_vpc(
        &self,
        ctx: &RequestContext,
        input: DeleteVpcInput,
    ) -> Result<DeleteVpcOutput, Failure<DeleteVpcOutput>> {
        crate::wire::product::exit::finish!("network.DeleteVPC", async {
            crate::wire::product::exit::record_origins_unset!(self.session, input; vpc_id, no_wait);
            if !self.session.locked_delete_endpoints_allowed() {
                return Err(not_sent(crate::Error::new(
                    crate::ErrorClass::InvalidConfig,
                )));
            }
            let mut write = Write::new(
                self,
                ctx,
                crate::wire::product::evidence::Evidence::for_write(),
            )?;
            let id = &input.vpc_id;
            let resource = format!("VPC {id}");
            write.check(DELETE.id, &[], &[("VPCID", id)])?;
            write
                .begin_locked_delete(DELETE, id, "networks", "network.GetVPC")
                .await
                .map_err(not_sent)?;
            let row = write.locked_vpc(ctx, id).await.map_err(|error| {
                if crate::wire::product::absence::is_not_found_diagnostic(&error) {
                    match error.message_id_absence_sources(super::wire::VPC_ABSENCE, &[id]) {
                        Ok(Some(sources))
                            if crate::wire::product::guard::decide_with_sources(
                                write.evidence(),
                                &sources,
                                |_| (),
                            )
                            .is_ok() =>
                        {
                            return not_sent(crate::wire::product::absence::proven_not_found(
                                DELETE.id,
                                write.evidence(),
                            ));
                        }
                        Err(refusal) => {
                            return not_sent(refusal.map_preflight(error, |cause| {
                                write.invalid(DELETE.id).with_cause(cause)
                            }));
                        }
                        _ => {}
                    }
                    return not_sent(write.invalid(DELETE.id));
                }
                not_sent(error)
            })?;
            if row.server_count > 0 || row.volume_count > 0 {
                let message = format!(
                    "{}: VPC has {} server(s) and {} volume(s); delete them first",
                    DELETE.id, row.server_count, row.volume_count
                );
                return Err(not_sent(write.in_use(&message)));
            }
            let subnets = write.subnets(ctx, id).await.map_err(not_sent)?;
            if !subnets.is_empty() {
                let message = format!(
                    "{}: VPC has {} subnet(s); delete them first",
                    DELETE.id,
                    subnets.len()
                );
                return Err(not_sent(write.in_use(&message)));
            }
            write.activate_locked_delete().await.map_err(not_sent)?;
            let _ = write.send(DELETE, &[id], None).await?;
            if input.no_wait {
                return Ok(DeleteVpcOutput {});
            }
            let result = write.settle(CREATE_BOUND, INTERVAL,
            &format!("{}: {resource} did not reach 404 within 3m0s; delete was sent and a rerun is safe", DELETE.id),
            async |write, ctx| { let receipt_decision = {
                    let result = write.vpc(ctx, id).await;
                    match result {
                        Err(error) => {
                            match write.use_message_absence(&error, super::wire::VPC_ABSENCE, &[id]) {
                                Ok(absent) => (Err(error), absent),
                                Err(refusal) => return Err(refusal.map_terminal(error, |cause| write.settled_error(&format!("{}: {resource}", DELETE.id), cause))),
                            }
                        }
                        Ok(value) => (Ok(value), false),
                    }
                }; match receipt_decision {
                (Ok(row), _) if row.status == "ERROR" => Err(write.status_error(DELETE.id, &resource)),
                (Ok(_), _) => Ok(None),
                (Err(_), true) => Ok(Some(())),
                (Err(error), _) => Err(write.settled_error(&format!("{}: {resource}", DELETE.id), error)),
            } }).await;
            write.outcome(DELETE.id, (), result, |()| DeleteVpcOutput {})
        })
    }

    /// Enables private DNS, or waits for an enable that is already in progress.
    pub async fn enable_vpc_private_dns(
        &self,
        ctx: &RequestContext,
        input: EnableVpcPrivateDnsInput,
    ) -> Result<EnableVpcPrivateDnsOutput, Failure<EnableVpcPrivateDnsOutput>> {
        crate::wire::product::exit::finish!("network.EnableVPCPrivateDNS", async {
            crate::wire::product::exit::record_origins_unset!(self.session, input; vpc_id, no_wait);
            let mut write = Write::new(
                self,
                ctx,
                crate::wire::product::evidence::Evidence::for_write(),
            )?;
            let id = &input.vpc_id;
            let op = ENABLE_DNS.id;
            let resource = format!("VPC {id}");
            write.check(op, &[], &[("VPCID", id)])?;
            let mut vpc = write.vpc(ctx, id).await.map_err(not_sent)?;
            let mut dispatch = WriteDispatch::NotSent;
            match vpc.dns_status.as_str() {
                "ENABLED" => {
                    return write.unchanged(
                        op,
                        EnableVpcPrivateDnsOutput {
                            vpc,
                            changed: false,
                        },
                    );
                }
                "ENABLING" => {}
                "DISABLED" => match write.send(ENABLE_DNS, &[id], None).await {
                    Ok(_) => dispatch = WriteDispatch::MayHaveBeenSent,
                    Err(error)
                        if is_4xx(error.error())
                            || error.write_dispatch() == WriteDispatch::NotSent =>
                    {
                        return Err(error);
                    }
                    Err(error) => {
                        let (error, _, _) = error.into_parts();
                        let error = write.settled_error(&format!("{op}: {resource}"), error);
                        return write.outcome(op, vpc, Err(error), |vpc| {
                            EnableVpcPrivateDnsOutput {
                                vpc,
                                changed: false,
                            }
                        });
                    }
                },
                _ => {
                    return Err(not_sent(write.guard_error(
                        NetworkWriteError::UnexpectedStatus,
                        &format!("{op}: VPC has an unexpected dnsStatus"),
                    )));
                }
            }
            if input.no_wait {
                let out = EnableVpcPrivateDnsOutput { vpc, changed: true };
                return write
                    .safe(op, &out)
                    .map(|()| out)
                    .map_err(|err| Failure::new(err, None, dispatch));
            }
            let result = write.settle(Duration::from_secs(600), Duration::from_secs(10),
            &format!("{op}: {resource} dnsStatus did not reach ENABLED within 10m0s; the enable was sent, rerun EnableVPCPrivateDNS to check again"),
            async |write, ctx| {
                vpc = write.vpc(ctx, id).await.map_err(|error| write.settled_error(&format!("{op}: {resource}"), error))?;
                match vpc.dns_status.as_str() {
                    "ENABLED" => Ok(Some(())),
                    "ENABLING" => Ok(None),
                    _ => Err(write.guard_error(NetworkWriteError::UnexpectedStatus, &format!("{op}: {resource} dnsStatus is {:?}", vpc.dns_status))),
                }
            }).await;
            write
                .outcome(op, vpc, result, |vpc| EnableVpcPrivateDnsOutput {
                    vpc,
                    changed: true,
                })
                .map_err(|failure| {
                    let (error, partial, _) = failure.into_parts();
                    Failure::new(error, partial, dispatch)
                })
        })
    }
}
