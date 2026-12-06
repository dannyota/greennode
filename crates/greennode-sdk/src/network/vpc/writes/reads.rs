mod identity;

use identity::{identified, vpc_output};
use std::collections::HashSet;

use serde::Serialize;
use serde_json::value::RawValue;

use crate::model::wire::{Field, WireField, go_json};
use crate::wire::product::{
    evidence::SentCredentials,
    guard::{ReceiptClass, SourceSet, decide_with_sources},
    options::{AttemptCheck, Options, PathIds},
    output::PublicOutput,
};
use crate::{DEFAULT_PAGE, DEFAULT_PAGE_SIZE, Error, ErrorClass, PagedList, RequestContext};

use super::super::super::{
    ElasticNetworkInterface, RouteTable, VirtualIpAddress,
    connectivity::INTERFACES,
    inventory::{Selection, acknowledgement_refusal, bind_response},
    route_inventory::InventoryRead,
    routes::ROUTE_TABLE,
    virtual_ip::VIRTUAL_IPS,
    wire::Fields,
};
use super::super::{
    GET_DHCP,
    models::{DhcpOptions, NetworkAcl, Subnet, Vpc},
    policy::{GET_ACL, LIST_ACLS},
    subnets::{BY_VPC, GET_SUBNET, GET_VPC, SubnetWire},
    wire::{Read, Walk, fallback_sources},
};
use super::wire::{Write, screen_value};

#[derive(Debug)]
pub(super) struct AclAbsentAfterServerError;

impl crate::error::DetailValue for AclAbsentAfterServerError {}

#[derive(Debug)]
pub(super) struct AclAbsenceUnprovenAfterServerError;

impl crate::error::DetailValue for AclAbsenceUnprovenAfterServerError {}

const VPC: &[&str] = &[
    "id",
    "status",
    "elasticIps",
    "displayName",
    "createdAt",
    "cidr",
    "dhcpOptionName",
    "dhcpOptionId",
    "routeTableName",
    "routeTableId",
    "zone",
    "dnsStatus",
    "dnsId",
    "mtu",
    "serverCount",
    "volumeCount",
];
const ZONE: &[&str] = &[
    "uuid",
    "name",
    "zoneType",
    "isDefault",
    "description",
    "isEnabled",
    "openstackZone",
    "ipRanges",
    "serverCount",
    "volumeCount",
];
const DHCP: &[&str] = &[
    "uuid",
    "name",
    "status",
    "dnsServers",
    "mtu",
    "associatedNetworks",
    "createdAt",
    "updatedAt",
];
const SUBNET: &[&str] = &[
    "uuid",
    "status",
    "cidr",
    "networkUuid",
    "routeTableUuid",
    "name",
    "interfaceAclPolicyUuid",
    "interfaceAclPolicyName",
    "secondarySubnets",
    "zone",
];
const ACL: &[&str] = &[
    "uuid",
    "id",
    "name",
    "description",
    "status",
    "networkId",
    "subnetId",
    "createdAt",
    "defaultAcl",
    "interfaceNetworkUuid",
    "aclPolicyRules",
    "subnetAssociationList",
];
const ACL_RULE: &[&str] = &[
    "uuid",
    "type",
    "seqNumber",
    "protocol",
    "port",
    "source",
    "action",
    "system",
];
const TABLE: &[&str] = &["uuid", "name", "status", "networkId", "createdAt", "routes"];
const ROUTE: &[&str] = &[
    "uuid",
    "routeTableId",
    "routingType",
    "destinationCidrBlock",
    "target",
    "status",
];
const PAGED: &[&str] = &["listData", "page", "pageSize", "totalPage", "totalItem"];
const MAX_DEPENDENT_PAGES: i64 = 50;

fn exact<'a>(raw: &'a str, keys: &[&str]) -> Result<Fields<'a>, ()> {
    let fields: Fields<'_> = serde_json::from_str(raw).map_err(|_| ())?;
    for key in keys {
        fields.raw(key)?;
    }
    Ok(fields)
}

fn exact_items(raw: &str, parse: fn(&str) -> Result<(), ()>) -> Result<(), ()> {
    for row in serde_json::from_str::<Vec<&RawValue>>(raw).map_err(|_| ())? {
        parse(row.get())?;
    }
    Ok(())
}

fn nested_items(
    fields: &Fields<'_>,
    key: &str,
    parse: fn(&str) -> Result<(), ()>,
) -> Result<(), ()> {
    if let Some(raw) = fields.raw(key)?.filter(|raw| raw.get() != "null") {
        exact_items(raw.get(), parse)?;
    }
    Ok(())
}

fn subnet_shape(raw: &str) -> Result<(), ()> {
    let fields = exact(raw, SUBNET)?;
    if let Some(zone) = fields.raw("zone")?.filter(|raw| raw.get() != "null") {
        exact(zone.get(), &["uuid"])?;
    }
    nested_items(&fields, "secondarySubnets", |raw| {
        exact(raw, &["uuid", "name", "cidr"]).map(drop)
    })
}

fn acl_list_shape(raw: &str) -> Result<(), ()> {
    nested_items(&exact(raw, PAGED)?, "listData", |raw| {
        nested_items(&exact(raw, ACL)?, "aclPolicyRules", |raw| {
            exact(raw, ACL_RULE).map(drop)
        })
    })
}

fn decode<T: WireField>(raw: &str) -> Result<T, ()> {
    serde_json::from_str::<Field<T>>(raw)
        .map(|row| row.0)
        .map_err(|_| ())
}

fn nested<'a>(raw: &'a str, required: &[&str], keys: &[&str]) -> Result<(&'a str, Fields<'a>), ()> {
    let data = exact(raw, &["data"])?.raw("data")?.ok_or(())?.get();
    let fields = exact(data, keys)?;
    for key in required {
        if fields.raw(key)?.is_none_or(|value| value.get() == "null") {
            return Err(());
        }
    }
    Ok((data, fields))
}

pub(super) fn subnet_created(raw: &str) -> Result<Subnet, ()> {
    if raw == "null" {
        return Ok(Subnet::default());
    }
    subnet_shape(raw)?;
    decode::<SubnetWire>(raw).map(Subnet::from)
}

#[expect(clippy::result_large_err, reason = "SDK errors are returned by value")]
impl<'a> Write<'a> {
    async fn guard<T: Serialize + PublicOutput>(
        &mut self,
        ctx: &RequestContext,
        op: &'static str,
        read: Read,
        ids: &[&str],
        parse: impl FnOnce(&str) -> Result<T, ()>,
    ) -> Result<T, Error> {
        let sources = self.request_sources();
        let acknowledged = self.acknowledged.as_ref();
        let attempt =
            |credentials: &SentCredentials| acknowledgement_refusal(acknowledged, credentials);
        let (value, proof) = self
            .reads
            .guard_in(
                ctx,
                read,
                (ids, &[]),
                &Options {
                    target_lock: self
                        .locked
                        .as_ref()
                        .filter(|locked| locked.target_read == op)
                        .map(|locked| &locked.lock),
                    attempt_check: Some(AttemptCheck(&attempt)),
                    ..Options::with_sources(&sources)
                },
                |raw, evidence| {
                    let row = parse(raw).map_err(|()| super::wire::invalid(op, evidence))?;
                    screen_value(&row, evidence)
                        .map_err(|()| super::wire::invalid(op, evidence))?;
                    Ok(row)
                },
            )
            .await?;
        self.keep_sources(&proof);
        self.check_proofs()?;
        Ok(value)
    }

    pub(super) async fn vpc(&mut self, ctx: &RequestContext, id: &str) -> Result<Vpc, Error> {
        GET_VPC.path("VPCID", id)?;
        self.guard(ctx, "network.GetVPC", GET_VPC, &[id], |raw| {
            vpc_output(raw, id)
        })
        .await
    }

    pub(super) async fn renamed_vpc(&mut self, id: &str) -> Result<Vpc, Error> {
        self.rename_output("network.GetVPC", GET_VPC, &[id], |raw| vpc_output(raw, id))
            .await
    }

    pub(super) async fn renamed_subnet(&mut self, vpc: &str, id: &str) -> Result<Subnet, Error> {
        self.rename_output("network.GetSubnet", GET_SUBNET, &[vpc, id], |raw| {
            identified(subnet_created(raw)?, id, |row| &row.uuid)
        })
        .await
    }

    async fn rename_output<T: WireField + Serialize + PublicOutput>(
        &mut self,
        op: &'static str,
        read: Read,
        ids: &[&str],
        parse: impl FnOnce(&str) -> Result<T, ()>,
    ) -> Result<T, Error> {
        let row = self.guard(self.ctx, op, read, ids, parse).await?;
        self.reads.sanitize(read, row)
    }

    pub(super) async fn dhcp(&mut self, id: &str) -> Result<DhcpOptions, Error> {
        GET_DHCP.path("DHCPOptionsID", id)?;
        self.guard(self.ctx, "network.GetDHCPOptions", GET_DHCP, &[id], |raw| {
            exact(raw, DHCP)?;
            decode(raw)
        })
        .await
    }

    pub(super) async fn subnet(
        &mut self,
        ctx: &RequestContext,
        vpc: &str,
        id: &str,
    ) -> Result<Subnet, Error> {
        GET_SUBNET.path("VPCID", vpc)?;
        self.guard(ctx, "network.GetSubnet", GET_SUBNET, &[vpc, id], |raw| {
            identified(subnet_created(raw)?, id, |row| &row.uuid)
        })
        .await
    }

    pub(super) async fn subnets(
        &mut self,
        ctx: &RequestContext,
        vpc: &str,
    ) -> Result<Vec<Subnet>, Error> {
        self.guard(ctx, "network.ListSubnetsByVPC", BY_VPC, &[vpc], |raw| {
            exact_items(raw, subnet_shape)?;
            let rows = decode::<Vec<SubnetWire>>(raw)?;
            let mut seen = HashSet::new();
            let rows: Vec<_> = rows.into_iter().map(Subnet::from).collect();
            if rows.iter().any(|row| {
                !PathIds::WithUnderscore.allows(&row.uuid) || !seen.insert(row.uuid.as_str())
            }) {
                return Err(());
            }
            Ok(rows)
        })
        .await
    }

    pub(super) async fn all_acls(
        &mut self,
        ctx: &RequestContext,
    ) -> Result<Vec<NetworkAcl>, Error> {
        let (rows, proof) = self.acl_inventory(ctx, &SourceSet::default()).await?;
        self.keep_sources(&proof);
        self.check_proofs()?;
        Ok(rows)
    }

    async fn acl_inventory(
        &mut self,
        ctx: &RequestContext,
        trigger: &SourceSet,
    ) -> Result<(Vec<NetworkAcl>, SourceSet), Error> {
        let mut sources = self.request_sources();
        sources.extend(trigger);
        let acknowledged = self.acknowledged.as_ref();
        let attempt =
            |credentials: &SentCredentials| acknowledgement_refusal(acknowledged, credentials);
        let (rows, proof) = self
            .reads
            .complete_in(
                ctx,
                Walk {
                    read: LIST_ACLS,
                    invalid_read: LIST_ACLS,
                    path_ids: PathIds::WithUnderscore,
                    identity: |row: &NetworkAcl| &row.uuid,
                    validate: acl_list_shape,
                },
                sources,
                Some(AttemptCheck(&attempt)),
            )
            .await?;
        self.safe("network.ListNetworkACLs", &rows)?;
        Ok((rows, proof))
    }

    pub(super) async fn acl(
        &mut self,
        ctx: &RequestContext,
        id: &str,
    ) -> Result<NetworkAcl, Error> {
        GET_ACL.path("NetworkACLID", id)?;
        let op = "network.GetNetworkACL";
        let result = self
            .guard(ctx, op, GET_ACL, &[id], |raw| {
                let required = [
                    "uuid",
                    "status",
                    "defaultAcl",
                    "interfaceNetworkUuid",
                    "subnetAssociationList",
                    "aclPolicyRules",
                ];
                let (data, fields) = nested(raw, &required, ACL)?;
                nested_items(&fields, "aclPolicyRules", |raw| {
                    exact(raw, ACL_RULE).map(drop)
                })?;
                let acl: NetworkAcl = decode(data)?;
                let mut seen = HashSet::new();
                if acl.uuid != id
                    || acl.status.is_empty()
                    || acl.vpc_id.is_empty()
                    || acl
                        .subnet_ids
                        .iter()
                        .any(|id| !PathIds::WithUnderscore.allows(id) || !seen.insert(id))
                {
                    return Err(());
                }
                Ok(acl)
            })
            .await;
        let Err(error) = result else {
            return result;
        };
        let trigger = match fallback_sources(&error) {
            Ok(trigger) => trigger.cloned(),
            Err(crate::error::terminal::Refused) => return Err(self.screen(error.into_terminal())),
        };
        if let Some(trigger) = trigger {
            let inventory = self.acl_inventory(ctx, &trigger).await;
            let mut sources = self.request_sources();
            sources.extend(&trigger);
            match inventory {
                Ok((rows, pages)) => {
                    sources.extend(&pages);
                    let absent = decide_with_sources(self.evidence(), &sources, |_| {
                        rows.iter()
                            .all(|row| row.uuid != id && row.id != id)
                            .then(|| {
                                self.local(
                                    ErrorClass::NotFound,
                                    &format!("vngcloud: resource not found: {op}: network ACL"),
                                )
                            })
                    });
                    match absent {
                        Ok(Some(absent)) => {
                            self.keep_sources(&sources);
                            return Err(absent.with_private_detail(AclAbsentAfterServerError));
                        }
                        Ok(None) => {
                            self.keep_sources(&sources);
                            return Err(self
                                .screen(error)
                                .with_private_detail(AclAbsenceUnprovenAfterServerError));
                        }
                        Err(_) => {}
                    }
                }
                Err(ref failure)
                    if !crate::wire::product::operation::TerminalGuardRedirect::is_in(failure)
                        && decide_with_sources(self.evidence(), &sources, |_| ()).is_ok() =>
                {
                    return Err(self
                        .screen(error)
                        .with_private_detail(AclAbsenceUnprovenAfterServerError));
                }
                Err(_) => {}
            }
        }
        Err(self.screen(error))
    }

    pub(super) async fn table(
        &mut self,
        ctx: &RequestContext,
        id: &str,
    ) -> Result<RouteTable, Error> {
        let sources = self.request_sources();
        let acknowledged = self.acknowledged.as_ref();
        let attempt =
            |credentials: &SentCredentials| acknowledgement_refusal(acknowledged, credentials);
        let (client, evidence) = (self.client, self.reads.evidence_mut());
        let project = client.inventory_project(ctx, &[id], evidence).await?;
        let response = client
            .route_inventory_response(
                ctx,
                client.vserver_inventory_base()?,
                ROUTE_TABLE,
                Selection {
                    path: &[&project, id],
                    query: &[],
                    options: Options {
                        target_lock: self
                            .locked
                            .as_ref()
                            .filter(|locked| locked.target_read == ROUTE_TABLE.id)
                            .map(|locked| &locked.lock),
                        attempt_check: Some(AttemptCheck(&attempt)),
                        ..Options::with_sources(&sources)
                    },
                },
                evidence,
            )
            .await?;
        let (row, proof) = bind_response(
            &response,
            ROUTE_TABLE.id,
            ReceiptClass::Ordinary,
            evidence,
            |body| {
                let text = go_json(body);
                ROUTE_TABLE.fields(&text, evidence)?;
                let parse = || {
                    let (data, fields) = nested(&text, &["routes"], TABLE)?;
                    nested_items(&fields, "routes", |raw| exact(raw, ROUTE).map(drop))?;
                    let table: RouteTable = decode(data)?;
                    if table.uuid != id || table.status.is_empty() {
                        return Err(());
                    }
                    Ok(table)
                };
                let row = crate::model::wire::decode_guarded(parse)
                    .map_err(|()| ROUTE_TABLE.incomplete(evidence))?;
                screen_value(&row, evidence).map_err(|()| ROUTE_TABLE.incomplete(evidence))?;
                Ok(row)
            },
        )?;
        self.keep_sources(&proof);
        self.check_proofs()?;
        Ok(row)
    }

    pub(super) async fn interfaces(&mut self, subnet: &str) -> Result<usize, Error> {
        self.dependents(
            INTERFACES,
            &[
                "id",
                "uuid",
                "name",
                "fixedIp",
                "ipAddress",
                "mac",
                "networkId",
                "networkUuid",
                "subnetId",
                "subnetUuid",
                "serverId",
                "serverUuid",
                "status",
                "createdAt",
            ],
            |item: &ElasticNetworkInterface| (&item.uuid, &item.id),
            |item: &ElasticNetworkInterface| item.subnet_id == subnet || item.subnet_uuid == subnet,
        )
        .await
    }

    pub(super) async fn virtual_ips(&mut self, subnet: &str) -> Result<usize, Error> {
        self.dependents(
            VIRTUAL_IPS,
            &[
                "id",
                "uuid",
                "name",
                "ipAddress",
                "networkId",
                "subnetId",
                "description",
                "subnetCIDR",
                "networkCIDR",
                "addressPairIps",
                "status",
                "createdAt",
                "networkName",
                "subnetName",
                "type",
                "mode",
                "zone",
            ],
            |item: &VirtualIpAddress| (&item.uuid, &item.id),
            |item: &VirtualIpAddress| item.subnet_id == subnet,
        )
        .await
    }

    async fn dependents<T: WireField + Serialize + PublicOutput>(
        &mut self,
        read: InventoryRead,
        keys: &[&str],
        identities: fn(&T) -> (&str, &str),
        attached: impl Fn(&T) -> bool,
    ) -> Result<usize, Error> {
        let ctx = self.scoped(super::super::wire::walk_deadline());
        let mut sources = self.request_sources();
        let mut pages_proof = SourceSet::default();
        let acknowledged = self.acknowledged.as_ref();
        let attempt =
            |credentials: &SentCredentials| acknowledgement_refusal(acknowledged, credentials);
        let (client, evidence) = (self.client, self.reads.evidence_mut());
        let project = client.inventory_project(&ctx, &[], evidence).await?;
        let base = client.vserver_inventory_base()?;
        let size = DEFAULT_PAGE_SIZE.to_string();
        let mut metadata = None;
        let mut seen = HashSet::new();
        let mut found = 0;
        for page in DEFAULT_PAGE..=MAX_DEPENDENT_PAGES {
            let page_text = page.to_string();
            let query = [
                ("name", ""),
                ("page", page_text.as_str()),
                ("size", size.as_str()),
            ];
            let response = client
                .route_inventory_response(
                    &ctx,
                    base,
                    read,
                    Selection {
                        path: &[&project],
                        query: &query,
                        options: Options {
                            receipt_class: ReceiptClass::Page,
                            attempt_check: Some(AttemptCheck(&attempt)),
                            ..Options::with_sources(&sources)
                        },
                    },
                    evidence,
                )
                .await?;
            let (out, proof) =
                bind_response(&response, read.id, ReceiptClass::Page, evidence, |body| {
                    let text = go_json(body);
                    let fields = read.fields(&text, evidence)?;
                    let incomplete = || read.incomplete(evidence);
                    let reported = |field| {
                        fields
                            .required::<Field<Option<i64>>>(field)
                            .ok()
                            .and_then(|Field(value)| value)
                            .ok_or_else(incomplete)
                    };
                    let page_size = reported("pageSize")?;
                    let pages = reported("totalPage")?;
                    let total = reported("totalItem")?;
                    let current = (page_size, pages, total);
                    if reported("page")? != page
                        || !(1..=DEFAULT_PAGE_SIZE).contains(&page_size)
                        || !(0..=MAX_DEPENDENT_PAGES).contains(&pages)
                        || !(0..=MAX_DEPENDENT_PAGES * DEFAULT_PAGE_SIZE).contains(&total)
                        || (total > 0 && pages != 1 + (total - 1) / page_size)
                        || (total == 0 && pages > 1)
                        || *metadata.get_or_insert(current) != current
                    {
                        return Err(incomplete());
                    }
                    let raw = fields
                        .raw("listData")
                        .map_err(|()| read.invalid(evidence))?
                        .ok_or_else(incomplete)?
                        .get();
                    let items: Vec<&RawValue> =
                        serde_json::from_str(raw).map_err(|_| incomplete())?;
                    let count = i64::try_from(items.len()).map_err(|_| incomplete())?;
                    let expected = (total - (page - 1) * page_size).min(page_size);
                    if count != expected {
                        return Err(incomplete());
                    }
                    for item in items {
                        exact(item.get(), keys).map_err(|()| read.invalid(evidence))?;
                    }
                    let rows: Vec<T> = decode(raw).map_err(|()| read.invalid(evidence))?;
                    super::wire::screen_value(&rows, evidence)
                        .map_err(|()| read.invalid(evidence))?;
                    Ok(PagedList {
                        items: rows,
                        page,
                        page_size,
                        total_page: pages,
                        total_item: total,
                    })
                })?;
            let rows = out.items;
            sources.extend(&proof);
            pages_proof.extend(&proof);
            for row in &rows {
                let (uuid, alternate) = identities(row);
                let distinct_alias = (alternate != uuid).then_some(alternate);
                if (uuid.is_empty() && alternate.is_empty())
                    || std::iter::once(uuid)
                        .chain(distinct_alias)
                        .filter(|id| !id.is_empty())
                        .any(|id| {
                            !PathIds::WithUnderscore.allows(id)
                                || evidence.id_reflects(id)
                                || !seen.insert(id.to_owned())
                        })
                {
                    return Err(read.incomplete(evidence));
                }
            }
            found += rows.iter().filter(|row| attached(row)).count();
            if page >= out.total_page {
                self.keep_sources(&pages_proof);
                self.check_proofs()?;
                return Ok(found);
            }
        }
        Err(read.incomplete(evidence))
    }

    pub(super) async fn servers(&mut self, id: &str) -> Result<usize, Error> {
        let sources = self.request_sources();
        let options = Options::with_sources(&sources);
        let (rows, proof) = self
            .client
            .guard_servers_by_subnet_with_sources(self.ctx, id, options, self.reads.evidence_mut())
            .await?;
        self.keep_sources(&proof);
        self.check_proofs()?;
        Ok(rows.items.len())
    }
}
