use super::wire::{StorageData, field, valid_id};
use super::write::{
    Settlement, local_error, not_sent, preflight, rejection, unsettled, write_operation,
};
use super::{
    Client, ENGINE_VERSIONS, EngineVersion, FLAVORS, Flavor, Instance, NETWORKS, Network,
    STORAGE_TYPES, ZONES, Zone,
};
use crate::wire::product::{
    evidence::Evidence,
    guard::{Guarded, SourceSet},
    operation::{self, Operation, Output},
    options::{Options, PathIds},
    sender::Response,
};
use crate::wire::strict_json::Shape;
use crate::{Error, ErrorClass, Failure, RequestContext, Secret, WriteDispatch};
use bytes::Bytes;
use http::StatusCode;
use serde::{Deserialize, Serialize};
use std::task::Poll;
use zeroize::Zeroizing;

const CREATE: &str = "database.CreateDatabaseInstance";
const VERSION: &str = "8.0";
const INTERRUPTED: Settlement = Settlement::NotSettled(
    "vngcloud: write outcome not confirmed: create confirmation interrupted",
);

/// Selects a private, single-node MySQL 8.0 instance with automatic backup off.
#[derive(Clone)]
#[cfg_attr(any(test, feature = "test-support"), derive(serde::Serialize))]
pub struct CreateDatabaseInstanceInput {
    /// Instance name, starting with an ASCII letter or digit.
    pub name: String,
    /// Database zone ID from the zone catalog.
    pub zone_id: String,
    /// Package ID from the flavor catalog for MySQL 8.0 in this zone.
    pub flavor_id: i64,
    /// Storage type token from the zone catalog.
    pub storage_type_id: String,
    /// Storage size in GB within the storage type's bounds.
    pub storage_size: i64,
    /// Eligible VPC ID from the zone's network catalog.
    pub vpc_id: String,
    /// Subnet ID within the selected VPC.
    pub subnet_id: String,
    /// Name of the initial logical database.
    pub database_name: String,
    /// Name of the initial master user.
    #[cfg_attr(any(test, feature = "test-support"), serde(skip_serializing))]
    pub username: String,
    /// Master password sent only with the create request.
    #[cfg_attr(any(test, feature = "test-support"), serde(skip_serializing))]
    pub password: Secret,
}

crate::error::debug_record!(CreateDatabaseInstanceInput {
    name,
    zone_id,
    flavor_id,
    storage_type_id,
    storage_size,
    vpc_id,
    subnet_id,
    database_name,
    username,
    password
});

impl CreateDatabaseInstanceInput {
    /// Sets the instance, catalog selections, and initial database credentials.
    #[expect(
        clippy::too_many_arguments,
        reason = "The baseline requires these ten fields"
    )]
    pub fn new(
        name: impl Into<String>,
        zone_id: impl Into<String>,
        flavor_id: i64,
        storage_type_id: impl Into<String>,
        storage_size: i64,
        vpc_id: impl Into<String>,
        subnet_id: impl Into<String>,
        database_name: impl Into<String>,
        username: impl Into<String>,
        password: Secret,
    ) -> Self {
        Self {
            name: name.into(),
            zone_id: zone_id.into(),
            flavor_id,
            storage_type_id: storage_type_id.into(),
            storage_size,
            vpc_id: vpc_id.into(),
            subnet_id: subnet_id.into(),
            database_name: database_name.into(),
            username: username.into(),
            password,
        }
    }
}

/// Instance details after confirmation, or an instance with only its ID set on failure.
#[derive(Clone, PartialEq, Serialize)]
pub struct CreateDatabaseInstanceOutput {
    /// Confirmed instance or ID-only partial.
    #[serde(rename = "Instance")]
    pub instance: Instance,
}

crate::wire::product::output::public_fields!(CreateDatabaseInstanceOutput { instance });

#[expect(
    clippy::result_large_err,
    reason = "The public API returns Failure by value"
)]
impl Client {
    /// Sends one chargeable create and waits for the matching instance to become active.
    pub async fn create_database_instance(
        &self,
        ctx: &RequestContext,
        input: CreateDatabaseInstanceInput,
    ) -> Result<CreateDatabaseInstanceOutput, Failure<CreateDatabaseInstanceOutput>> {
        crate::wire::product::exit::finish!("database.CreateDatabaseInstance", async {
            #[cfg(any(test, feature = "test-support"))]
            self.session.record_origin_input(&input, None);
            validate(&input).map_err(|error| not_sent(*error))?;
            self.write_provenance()?;
            if !self.session.decision_endpoints_allowed("database", false) {
                return Err(not_sent(Error::new(ErrorClass::InvalidConfig)));
            }
            let mut evidence = Evidence::for_write();
            evidence.add_operation_password(&input.password);
            let plan = self.plan_create(ctx, &input, &mut evidence).await?;
            let engine = plan
                .recheck(&evidence)
                .map_err(|error| not_sent(*error))?
                .clone();
            let package = input.flavor_id.to_string();
            let body = create_body(&input, &engine, &package)
                .map_err(|_| not_sent(Error::new(ErrorClass::InvalidInput)))?;
            let operation = write_operation(
                CREATE,
                "vdb-relational/v1/payment/database-instances",
                &[StatusCode::OK],
                false,
            );
            let sources = plan.sources().map_err(|error| not_sent(*error))?;
            let options = Options {
                headers: &[("user-type", "IAM_USER")],
                identifier_paths: <CreateBody<'_> as crate::wire::product::request_roles::RequestModel>::IDENTIFIER_PATHS,
                password_slot: Some(crate::wire::product::options::PasswordSlot::DatabaseUser(
                    &input.password,
                )),
                ..Options::with_sources(sources)
            };
            let reply = match self
                .send_write::<crate::wire::product::guard::Acknowledgement<CreateReply>>(
                    ctx,
                    &operation,
                    &options,
                    &[],
                    body,
                    &mut evidence,
                )
                .await
            {
                Ok(reply) => reply,
                Err(failure)
                    if failure.write_dispatch() == WriteDispatch::NotSent
                        && failure.error().has_class(ErrorClass::InvalidInput) =>
                {
                    return Err(not_sent(failure.into_parts().0));
                }
                Err(failure) => {
                    return Err(rejection(failure, CREATE).unwrap_or_else(|| {
                        create_unsettled(
                            "vngcloud: write outcome not confirmed: create request unconfirmed",
                            &evidence,
                        )
                    }));
                }
            };
            drop(plan);
            let Some((_, acknowledged)) = reply
                .into_id(|row| row.instance_id(&evidence))
                .map_err(|error| Failure::new(*error, None, WriteDispatch::MayHaveBeenSent))?
            else {
                return Err(create_unsettled(
                    "vngcloud: write outcome not confirmed: create response lacks a valid instance ID",
                    &evidence,
                ));
            };
            let id = acknowledged.recheck(&evidence).map_err(|_| create_unsettled("vngcloud: write outcome not confirmed: create response lacks a valid instance ID", &evidence))?;
            let result = self.poll_instance(ctx, crate::wire::product::guard::ConfirmationTarget::Acknowledged(&acknowledged), SourceSet::default(), &mut evidence, INTERRUPTED, |instance| {
                match instance {
                    None => Poll::Pending,
                    Some(instance) => match crate::go_text::go_upper(&instance.status).as_str() {
                        "ACTIVE" if crate::go_text::go_equal_fold(&instance.datastore_type, &engine)
                            && instance.datastore_version == VERSION
                            && instance.quota_package_id == package
                            && instance.backup_auto == Some(false)
                            && instance.public_access == Some(false) => Poll::Ready(Ok(instance)),
                        "ACTIVE" => Poll::Ready(Err(Settlement::NotSettled("vngcloud: write outcome not confirmed: create detail does not match the request"))),
                        "BUILD" | "BUILDING" => Poll::Pending,
                        "ERROR" | "FAILED" => Poll::Ready(Err(Settlement::Failed)),
                        _ => Poll::Ready(Err(Settlement::NotSettled("vngcloud: write outcome not confirmed: create status unrecognized"))),
                    },
                }
            }).await;
            if acknowledged.recheck(&evidence).is_err() {
                return Err(create_unsettled(
                    "vngcloud: write outcome not confirmed: create acknowledgement withheld",
                    &evidence,
                ));
            }
            match result {
                Ok(instance)
                    if serde_json::to_value(&instance)
                        .is_ok_and(|value| !evidence.output_reflects(&value)) =>
                {
                    Ok(CreateDatabaseInstanceOutput { instance })
                }
                Ok(_) => Err(unsettled(
                    CREATE,
                    INTERRUPTED,
                    Some(id.to_owned()),
                    &evidence,
                    id_only,
                )),
                Err(settlement) => Err(unsettled(
                    CREATE,
                    settlement,
                    Some(id.to_owned()),
                    &evidence,
                    id_only,
                )),
            }
        })
    }

    async fn plan_create(
        &self,
        ctx: &RequestContext,
        input: &CreateDatabaseInstanceInput,
        evidence: &mut Evidence,
    ) -> Result<Guarded<String>, Failure<CreateDatabaseInstanceOutput>> {
        let empty = SourceSet::default();
        let refused = |error: Box<Error>| not_sent(*error);
        let versions = self
            .read_catalogue_source::<Vec<EngineVersion>>(
                ctx,
                ENGINE_VERSIONS,
                &[],
                evidence,
                &empty,
            )
            .await
            .map_err(|failure| preflight(failure, "ListDatabaseEngineVersions"))?;
        let engine = versions
            .try_map(evidence, |versions| {
                let mut engines = versions.into_iter().filter(|version| {
                    crate::go_text::go_equal_fold(&version.r#type, "mysql")
                        && version.version == VERSION
                });
                let engine = engines.next().ok_or_else(|| {
                    Box::new(bad_field(
                        "engine",
                        "MySQL 8.0 is not offered by the catalog",
                    ))
                })?;
                if engines.any(|other| other.r#type != engine.r#type) {
                    return Err(Box::new(bad_field("engine", "is ambiguous in the catalog")));
                }
                Ok(engine.r#type)
            })
            .map_err(refused)?;
        let zones = self
            .read_catalogue_source::<Vec<Zone>>(
                ctx,
                ZONES,
                &[],
                evidence,
                engine.sources().map_err(refused)?,
            )
            .await
            .map_err(|failure| preflight(failure, "ListDatabaseZones"))?;
        let eligibility = zones
            .with_proofs_of(&engine)
            .try_map(evidence, |zones| {
                if zones.iter().any(|zone| zone.uuid == input.zone_id) {
                    return Ok(());
                }
                Err(Box::new(bad_field("ZoneID", "is not a database zone")))
            })
            .map_err(refused)?;
        let engine = engine.with_proofs_of(&eligibility);
        let spelling = engine.recheck(evidence).map_err(refused)?;
        let flavor_query =
            super::flavor_query(spelling, VERSION, &input.zone_id).ok_or_else(|| {
                preflight::<(), _>(
                    super::failure(super::invalid_input()),
                    "ListDatabaseFlavors",
                )
            })?;
        let flavors = self
            .read_catalogue_source::<Vec<Flavor>>(
                ctx,
                FLAVORS,
                &flavor_query,
                evidence,
                engine.sources().map_err(refused)?,
            )
            .await
            .map_err(|failure| preflight(failure, "ListDatabaseFlavors"))?;
        let flavors = flavors
            .with_proofs_of(&engine)
            .try_map(evidence, |flavors| {
                if flavors
                    .iter()
                    .any(|flavor| i64::from(flavor.id) == input.flavor_id)
                {
                    return Ok(());
                }
                Err(Box::new(bad_field(
                    "FlavorID",
                    "is not offered for MySQL 8.0 in the zone",
                )))
            })
            .map_err(refused)?;
        let query = [("zoneId", input.zone_id.as_str())];
        let types = self
            .read_catalogue_source::<StorageData>(
                ctx,
                STORAGE_TYPES,
                &query,
                evidence,
                flavors.sources().map_err(refused)?,
            )
            .await
            .map_err(|failure| preflight(failure, "ListDatabaseStorageTypes"))?;
        let storage = types
            .with_proofs_of(&flavors)
            .try_map(evidence, |types| {
                let mut storage = types
                    .data
                    .iter()
                    .filter(|row| row.r#type == input.storage_type_id);
                let chosen = storage.next().ok_or_else(|| {
                    Box::new(bad_field("StorageTypeID", "is not offered in the zone"))
                })?;
                if storage.next().is_some() {
                    return Err(Box::new(bad_field(
                        "StorageTypeID",
                        "is ambiguous in the zone",
                    )));
                }
                if !(i64::from(chosen.min_volume_size)..=i64::from(chosen.max_volume_size))
                    .contains(&input.storage_size)
                {
                    return Err(Box::new(bad_field(
                        "StorageSize",
                        "is outside the storage type bounds",
                    )));
                }
                Ok(())
            })
            .map_err(refused)?;
        let networks = self
            .read_catalogue_source::<Vec<Network>>(
                ctx,
                NETWORKS,
                &query,
                evidence,
                storage.sources().map_err(refused)?,
            )
            .await
            .map_err(|failure| preflight(failure, "ListDatabaseNetworks"))?;
        let network = networks
            .with_proofs_of(&storage)
            .try_map(evidence, |networks| {
                if networks.iter().any(|network| {
                    network.uuid == input.vpc_id
                        && network
                            .subnets
                            .iter()
                            .any(|subnet| subnet.uuid == input.subnet_id)
                }) {
                    return Ok(());
                }
                Err(Box::new(bad_field(
                    "SubnetID",
                    "is not a subnet of VPCID in the zone",
                )))
            })
            .map_err(refused)?;
        Ok(engine.with_proofs_of(&network))
    }
}

fn id_only(id: String) -> CreateDatabaseInstanceOutput {
    CreateDatabaseInstanceOutput {
        instance: Instance {
            id,
            ..Instance::default()
        },
    }
}

fn create_unsettled(
    reason: &'static str,
    evidence: &Evidence,
) -> Failure<CreateDatabaseInstanceOutput> {
    unsettled(
        CREATE,
        Settlement::NotSettled(reason),
        None,
        evidence,
        id_only,
    )
}

fn bad_field(field: &str, reason: &str) -> Error {
    local_error(
        ErrorClass::InvalidInput,
        "InvalidUsage",
        &format!("vngcloud: invalid input: {CREATE}: {field} {reason}"),
    )
}

fn validate(input: &CreateDatabaseInstanceInput) -> Result<(), Box<Error>> {
    let bad_field = |field, reason| Box::new(bad_field(field, reason));
    for (field, empty) in [
        ("Name", input.name.is_empty()),
        ("ZoneID", input.zone_id.is_empty()),
        ("FlavorID", input.flavor_id == 0),
        ("StorageTypeID", input.storage_type_id.is_empty()),
        ("StorageSize", input.storage_size == 0),
        ("VPCID", input.vpc_id.is_empty()),
        ("SubnetID", input.subnet_id.is_empty()),
        ("DatabaseName", input.database_name.is_empty()),
        ("Username", input.username.is_empty()),
    ] {
        if empty {
            return Err(Box::new(local_error(
                ErrorClass::InvalidInput,
                "InvalidUsage",
                &format!("vngcloud: invalid input: {CREATE} requires {field}"),
            )));
        }
    }
    if input.name.len() > 20
        || !valid_id(&input.name)
        || !input
            .name
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
    {
        return Err(bad_field(
            "Name",
            "must be 1 to 20 letters, digits, hyphens, or underscores, starting with a letter or digit",
        ));
    }
    let positive = 1..=i64::from(i32::MAX);
    let id_message = "must contain only letters, digits, hyphens, and underscores";
    let ident_message = "must be 1 to 64 letters, digits, or underscores, starting with a letter";
    if !valid_id(&input.zone_id) {
        return Err(bad_field("ZoneID", id_message));
    }
    if !positive.contains(&input.flavor_id) {
        return Err(bad_field("FlavorID", "must be positive"));
    }
    if input.storage_type_id.len() > 128 || input.storage_type_id.chars().any(char::is_control) {
        return Err(bad_field(
            "StorageTypeID",
            "must be a storage type token from the catalog",
        ));
    }
    if !positive.contains(&input.storage_size) {
        return Err(bad_field("StorageSize", "must be positive"));
    }
    for (field, value) in [("VPCID", &input.vpc_id), ("SubnetID", &input.subnet_id)] {
        if !valid_id(value) {
            return Err(bad_field(field, id_message));
        }
    }
    for (field, value) in [
        ("DatabaseName", &input.database_name),
        ("Username", &input.username),
    ] {
        if value.len() > 64
            || !value
                .as_bytes()
                .first()
                .is_some_and(u8::is_ascii_alphabetic)
            || !value
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
        {
            return Err(bad_field(field, ident_message));
        }
    }
    let password = input.password.expose_secret().as_bytes();
    if !(8..=32).contains(&password.len())
        || !password.first().is_some_and(u8::is_ascii_alphabetic)
        || !password.last().is_some_and(u8::is_ascii_alphanumeric)
        || !password
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || b"$^_<>".contains(byte))
    {
        return Err(bad_field(
            "Password",
            "must be 8 to 32 characters of letters, digits, and $ ^ _ < >, starting with a letter and ending with a letter or digit",
        ));
    }
    Ok(())
}

#[derive(Serialize)]
struct User<'a> {
    name: &'a str,
    password: &'a str,
    databases: [DatabaseName<'a>; 1],
}

#[derive(Serialize)]
struct DatabaseName<'a> {
    name: &'a str,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct CreateDatabase<'a> {
    name: &'a str,
    character_set: &'static str,
    collate: &'static str,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct CreateBody<'a> {
    user: User<'a>,
    databases: [CreateDatabase<'a>; 1],
    name: &'a str,
    volume_type: &'a str,
    volume_size: i64,
    datastore_type: &'a str,
    datastore_version: &'static str,
    net_ids: [&'a str; 1],
    public_access: bool,
    backup_auto: bool,
    package_id: &'a str,
    poc: bool,
    locate_zone_id: &'a str,
}

impl crate::wire::product::request_roles::RequestModel for CreateBody<'_> {
    const IDENTIFIER_PATHS: &'static [crate::wire::product::request_roles::IdentifierPath] =
        &[&["volumeType"]];
}

fn create_body(
    input: &CreateDatabaseInstanceInput,
    engine: &str,
    package: &str,
) -> Result<Bytes, serde_json::Error> {
    let body = CreateBody {
        user: User {
            name: &input.username,
            password: input.password.expose_secret(),
            databases: [DatabaseName {
                name: &input.database_name,
            }],
        },
        databases: [CreateDatabase {
            name: &input.database_name,
            character_set: "utf8mb4",
            collate: "utf8mb4_general_ci",
        }],
        name: &input.name,
        volume_type: &input.storage_type_id,
        volume_size: input.storage_size,
        datastore_type: engine,
        datastore_version: VERSION,
        net_ids: [&input.subnet_id],
        public_access: false,
        backup_auto: false,
        package_id: package,
        poc: false,
        locate_zone_id: &input.zone_id,
    };
    let mut bytes = Zeroizing::new(Vec::new());
    serde_json::to_writer(&mut *bytes, &body)?;
    Ok(Bytes::from_owner(bytes))
}

#[derive(Default, Deserialize)]
#[cfg_attr(any(test, feature = "test-support"), derive(serde::Serialize))]
struct CreateReply {
    code: Option<i64>,
    data: Option<Vec<CreateResource>>,
}

#[derive(Deserialize)]
#[cfg_attr(any(test, feature = "test-support"), derive(serde::Serialize))]
struct CreateResource {
    #[serde(rename = "resourceId")]
    id: Option<String>,
}

impl CreateReply {
    fn instance_id(&self, evidence: &Evidence) -> Option<&str> {
        if self.code != Some(200) {
            return None;
        }
        let [item] = self.data.as_deref()? else {
            return None;
        };
        let id = item.id.as_deref()?;
        (PathIds::Strict.allows(id) && !evidence.credentials().reflects(id.as_bytes()))
            .then_some(id)
    }
}

impl Output for CreateReply {
    const SCHEMA: Shape<'static> = Shape::Object(&[
        field("code", Shape::Any),
        field(
            "data",
            Shape::Array(&Shape::Object(&[field("resourceId", Shape::Any)])),
        ),
    ]);

    fn decode_response(operation: &Operation, response: &Response) -> Result<Self, Box<Error>> {
        if response.status == StatusCode::OK {
            response.decode_projection(|body| {
                let text = crate::model::wire::go_json(body);
                if !super::wire::canonical_json(&text) {
                    return Err(Box::new(super::wire::invalid_response(operation)));
                }
                Ok(())
            })?;
        }
        operation::decode_response(operation, response).map_err(|error| {
            if response.status.is_client_error() {
                Box::new(error.with_detail(RejectedFields(response.database_rejected_fields())))
            } else {
                error
            }
        })
    }
}

#[derive(Debug)]
pub(super) struct RejectedFields(pub(super) Vec<&'static str>);

impl crate::error::DetailValue for RejectedFields {}
