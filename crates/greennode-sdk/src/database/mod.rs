//! Relational database inventory, catalogs, and instance writes.

mod create;
mod decision;
mod delete;
mod model;
mod read_operation;
#[cfg(test)]
mod tests;
mod wire;
mod write;

pub use create::{CreateDatabaseInstanceInput, CreateDatabaseInstanceOutput};
pub use delete::{DeleteDatabaseInstanceInput, DeleteDatabaseInstanceOutput, DeleteRefused};
pub use model::{EngineVersion, Flavor, Instance, Network, Page, StorageType, Subnet, Zone};

use crate::config::Session;
use crate::error::SafeText;
use crate::wire::product::{
    evidence::Evidence,
    guard::{Guarded, ReceiptClass, SourceSet},
    operation::{self, Output},
    options::{Options, PathIds},
    output::PublicOutput,
};
use crate::{ApiError, Config, Error, ErrorClass, Failure, List, RequestContext, WriteDispatch};
use read_operation::{ReadOperation, flavor_query, instance_page_query, read_operation};
use serde::Serialize;
use std::sync::Arc;
use wire::{Data, Envelope, InstanceData, SourcedEnvelope, StorageData, valid_id};

const ENGINE_VERSIONS: (&str, &str) = (
    "database.ListDatabaseEngineVersions",
    "vdb-relational/v1/database-instances/datastore",
);
const ZONES: (&str, &str) = (
    "database.ListDatabaseZones",
    "vdb-relational/v1/database-instances/zones",
);
const FLAVORS: (&str, &str) = (
    "database.ListDatabaseFlavors",
    "vdb-relational/v1/database-instances/flavors",
);
const STORAGE_TYPES: (&str, &str) = (
    "database.ListDatabaseStorageTypes",
    "vdb-relational/v1/database-instances/volume/types",
);
const NETWORKS: (&str, &str) = (
    "database.ListDatabaseNetworks",
    "vdb-relational/v1/database-instances/networks/subnets",
);

/// Client for token-scoped relational database operations in `hcm-3`.
#[derive(Clone)]
pub struct Client {
    session: Arc<Session>,
    supported_region: bool,
}

/// Selects the engine version catalog.
#[derive(Clone, Default)]
pub struct ListDatabaseEngineVersionsInput;

crate::error::debug_record!(ListDatabaseEngineVersionsInput unit);
/// Engine versions available to the account.
pub type ListDatabaseEngineVersionsOutput = List<EngineVersion>;
/// Selects the zone catalog.
#[derive(Clone, Default)]
pub struct ListDatabaseZonesInput;

crate::error::debug_record!(ListDatabaseZonesInput unit);
/// Database zones available to the account.
pub type ListDatabaseZonesOutput = List<Zone>;
/// Selects flavors for an engine and zone.
#[derive(Clone, Default)]
pub struct ListDatabaseFlavorsInput {
    /// Datastore engine type.
    pub engine: String,
    /// Datastore engine version.
    pub engine_version: String,
    /// Database zone ID.
    pub zone_id: String,
}

crate::error::debug_record!(ListDatabaseFlavorsInput {
    engine,
    engine_version,
    zone_id
});
/// Flavors available for the selected engine and zone.
pub type ListDatabaseFlavorsOutput = List<Flavor>;
/// Selects storage types for a zone.
#[derive(Clone, Default)]
pub struct ListDatabaseStorageTypesInput {
    /// Database zone ID.
    pub zone_id: String,
}

crate::error::debug_record!(ListDatabaseStorageTypesInput { zone_id });
/// Storage types and the project reported by the service.
#[derive(Clone, PartialEq, Serialize)]
pub struct ListDatabaseStorageTypesOutput {
    /// Project ID returned by the service.
    #[serde(rename = "ProjectID")]
    pub project_id: String,
    /// Matching storage types.
    #[serde(rename = "Items")]
    pub items: Vec<StorageType>,
}

crate::wire::product::output::public_fields!(ListDatabaseStorageTypesOutput { project_id, items });
/// Selects networks for a zone.
#[derive(Clone, Default)]
pub struct ListDatabaseNetworksInput {
    /// Database zone ID.
    pub zone_id: String,
}

crate::error::debug_record!(ListDatabaseNetworksInput { zone_id });
/// Networks available in the selected zone.
pub type ListDatabaseNetworksOutput = List<Network>;
/// Selects one page of database instances.
#[derive(Clone, Default)]
pub struct ListDatabaseInstancesInput {
    /// One-based page number; zero selects one.
    pub page_number: i32,
    /// Page size; zero selects 100.
    pub page_size: i32,
}

crate::error::debug_record!(ListDatabaseInstancesInput {
    page_number,
    page_size
});
/// One page of database instances and its metadata.
#[derive(Clone, PartialEq, Serialize)]
pub struct ListDatabaseInstancesOutput {
    /// Project ID returned by the service.
    #[serde(rename = "ProjectID")]
    pub project_id: String,
    /// Instances on the requested page.
    #[serde(rename = "Items")]
    pub items: Vec<Instance>,
    /// Page metadata reported by the service.
    #[serde(rename = "Page")]
    pub page: Page,
}

crate::wire::product::output::public_fields!(ListDatabaseInstancesOutput {
    project_id,
    items,
    page
});

/// Selects one relational instance by ID.
#[derive(Clone, Default)]
pub struct GetDatabaseInstanceInput {
    /// Exact instance ID, using ASCII letters, digits, hyphens, or underscores.
    pub id: String,
}

crate::error::debug_record!(GetDatabaseInstanceInput { id });

/// The requested relational database instance.
#[derive(Clone, PartialEq, Serialize)]
pub struct GetDatabaseInstanceOutput {
    /// Instance details returned by the service.
    #[serde(rename = "Instance")]
    pub instance: Instance,
}

crate::wire::product::output::public_fields!(GetDatabaseInstanceOutput { instance });

#[expect(
    clippy::result_large_err,
    reason = "The public API returns Failure by value"
)]
impl Client {
    /// Shares the configuration's authentication and connections without performing I/O.
    pub fn new(config: &Config) -> Self {
        Self {
            session: Arc::clone(config.session()),
            supported_region: config.region() == "hcm-3",
        }
    }
    /// Reads the datastore catalog.
    pub async fn list_database_engine_versions(
        &self,
        ctx: &RequestContext,
        _: ListDatabaseEngineVersionsInput,
    ) -> Result<ListDatabaseEngineVersionsOutput, Failure<ListDatabaseEngineVersionsOutput>> {
        crate::wire::product::exit::finish!("database.ListDatabaseEngineVersions", async {
            #[cfg(any(test, feature = "test-support"))]
            self.session.record_origin_input(&(), Some(&()));
            self.engine_versions(ctx, &mut Evidence::new()).await
        })
    }

    async fn engine_versions(
        &self,
        ctx: &RequestContext,
        evidence: &mut Evidence,
    ) -> Result<ListDatabaseEngineVersionsOutput, Failure<ListDatabaseEngineVersionsOutput>> {
        Ok(List {
            items: self
                .read_path(
                    ctx,
                    &read_operation(ENGINE_VERSIONS.0, ENGINE_VERSIONS.1),
                    &[],
                    &[],
                    evidence,
                )
                .await?,
        })
    }
    /// Reads the database zone catalog.
    pub async fn list_database_zones(
        &self,
        ctx: &RequestContext,
        _: ListDatabaseZonesInput,
    ) -> Result<ListDatabaseZonesOutput, Failure<ListDatabaseZonesOutput>> {
        crate::wire::product::exit::finish!("database.ListDatabaseZones", async {
            #[cfg(any(test, feature = "test-support"))]
            self.session.record_origin_input(&(), Some(&()));
            self.zones(ctx, &mut Evidence::new()).await
        })
    }

    async fn zones(
        &self,
        ctx: &RequestContext,
        evidence: &mut Evidence,
    ) -> Result<ListDatabaseZonesOutput, Failure<ListDatabaseZonesOutput>> {
        Ok(List {
            items: self
                .read_path(ctx, &read_operation(ZONES.0, ZONES.1), &[], &[], evidence)
                .await?,
        })
    }

    async fn zones_source(
        &self,
        ctx: &RequestContext,
        sources: &SourceSet,
        evidence: &mut Evidence,
    ) -> Result<Guarded<ListDatabaseZonesOutput>, Failure<ListDatabaseZonesOutput>> {
        let guarded = self
            .read_source::<Vec<Zone>, _>(
                ctx,
                &read_operation(ZONES.0, ZONES.1),
                &[],
                &[],
                ReceiptClass::Ordinary,
                evidence,
                sources,
            )
            .await?;
        guarded
            .try_map(evidence, |items| Ok(List { items }))
            .map_err(|error| failure(*error))
    }
    /// Reads the flavor catalog for an engine and zone.
    pub async fn list_database_flavors(
        &self,
        ctx: &RequestContext,
        input: ListDatabaseFlavorsInput,
    ) -> Result<ListDatabaseFlavorsOutput, Failure<ListDatabaseFlavorsOutput>> {
        crate::wire::product::exit::finish!("database.ListDatabaseFlavors", async {
            crate::wire::product::exit::record_origins!(self.session, input, ListDatabaseFlavorsInput; engine, engine_version, zone_id);
            self.flavors(ctx, input, &mut Evidence::new()).await
        })
    }

    async fn flavors(
        &self,
        ctx: &RequestContext,
        input: ListDatabaseFlavorsInput,
        evidence: &mut Evidence,
    ) -> Result<ListDatabaseFlavorsOutput, Failure<ListDatabaseFlavorsOutput>> {
        let query = flavor_query(&input.engine, &input.engine_version, &input.zone_id)
            .ok_or_else(|| failure(invalid_input()))?;
        Ok(List {
            items: self
                .read_path(
                    ctx,
                    &read_operation(FLAVORS.0, FLAVORS.1),
                    &[],
                    &query,
                    evidence,
                )
                .await?,
        })
    }
    /// Reads the storage type catalog for a zone.
    pub async fn list_database_storage_types(
        &self,
        ctx: &RequestContext,
        input: ListDatabaseStorageTypesInput,
    ) -> Result<ListDatabaseStorageTypesOutput, Failure<ListDatabaseStorageTypesOutput>> {
        crate::wire::product::exit::finish!("database.ListDatabaseStorageTypes", async {
            crate::wire::product::exit::record_origins!(self.session, input, ListDatabaseStorageTypesInput; zone_id);
            self.storage_types(ctx, input, &mut Evidence::new()).await
        })
    }

    async fn storage_types(
        &self,
        ctx: &RequestContext,
        input: ListDatabaseStorageTypesInput,
        evidence: &mut Evidence,
    ) -> Result<ListDatabaseStorageTypesOutput, Failure<ListDatabaseStorageTypesOutput>> {
        if !valid_id(&input.zone_id) {
            return Err(failure(invalid_input()));
        }
        let data: StorageData = self
            .read_path(
                ctx,
                &read_operation(STORAGE_TYPES.0, STORAGE_TYPES.1),
                &[],
                &[("zoneId", &input.zone_id)],
                evidence,
            )
            .await?;
        Ok(ListDatabaseStorageTypesOutput {
            project_id: data.project_id,
            items: data.data,
        })
    }
    /// Reads the eligible networks and their subnets for a zone.
    pub async fn list_database_networks(
        &self,
        ctx: &RequestContext,
        input: ListDatabaseNetworksInput,
    ) -> Result<ListDatabaseNetworksOutput, Failure<ListDatabaseNetworksOutput>> {
        crate::wire::product::exit::finish!("database.ListDatabaseNetworks", async {
            crate::wire::product::exit::record_origins!(self.session, input, ListDatabaseNetworksInput; zone_id);
            self.networks(ctx, input, &mut Evidence::new()).await
        })
    }

    async fn networks(
        &self,
        ctx: &RequestContext,
        input: ListDatabaseNetworksInput,
        evidence: &mut Evidence,
    ) -> Result<ListDatabaseNetworksOutput, Failure<ListDatabaseNetworksOutput>> {
        if !valid_id(&input.zone_id) {
            return Err(failure(invalid_input()));
        }
        Ok(List {
            items: self
                .read_path(
                    ctx,
                    &read_operation(NETWORKS.0, NETWORKS.1),
                    &[],
                    &[("zoneId", &input.zone_id)],
                    evidence,
                )
                .await?,
        })
    }
    /// Reads one page of relational database instances.
    pub async fn list_database_instances(
        &self,
        ctx: &RequestContext,
        input: ListDatabaseInstancesInput,
    ) -> Result<ListDatabaseInstancesOutput, Failure<ListDatabaseInstancesOutput>> {
        crate::wire::product::exit::finish!("database.ListDatabaseInstances", async {
            crate::wire::product::exit::record_origins!(self.session, input, ListDatabaseInstancesInput; page_number, page_size);
            self.instances(ctx, input, &mut Evidence::new()).await
        })
    }

    async fn instances(
        &self,
        ctx: &RequestContext,
        input: ListDatabaseInstancesInput,
        evidence: &mut Evidence,
    ) -> Result<ListDatabaseInstancesOutput, Failure<ListDatabaseInstancesOutput>> {
        let (page, size) = instance_page_query(&input).ok_or_else(|| failure(invalid_input()))?;
        let data: InstanceData = self
            .read_path(
                ctx,
                &read_operation(
                    "database.ListDatabaseInstances",
                    "vdb-relational/v1/database-instances",
                ),
                &[],
                &[("pageNumber", &page), ("pageSize", &size)],
                evidence,
            )
            .await?;
        Ok(ListDatabaseInstancesOutput {
            project_id: data.project_id,
            items: data.data,
            page: data.page_object,
        })
    }

    async fn instances_source(
        &self,
        ctx: &RequestContext,
        input: ListDatabaseInstancesInput,
        sources: &SourceSet,
        evidence: &mut Evidence,
    ) -> Result<Guarded<ListDatabaseInstancesOutput>, Failure<ListDatabaseInstancesOutput>> {
        let (page, size) = instance_page_query(&input).ok_or_else(|| failure(invalid_input()))?;
        let guarded = self
            .read_source::<InstanceData, _>(
                ctx,
                &read_operation(
                    "database.ListDatabaseInstances",
                    "vdb-relational/v1/database-instances",
                ),
                &[],
                &[("pageNumber", &page), ("pageSize", &size)],
                ReceiptClass::Page,
                evidence,
                sources,
            )
            .await?;
        guarded
            .try_map(evidence, |data| {
                Ok(ListDatabaseInstancesOutput {
                    project_id: data.project_id,
                    items: data.data,
                    page: data.page_object,
                })
            })
            .map_err(|error| failure(*error))
    }
    /// Reads an instance by exact ID and checks the returned ID.
    pub async fn get_database_instance(
        &self,
        ctx: &RequestContext,
        input: GetDatabaseInstanceInput,
    ) -> Result<GetDatabaseInstanceOutput, Failure<GetDatabaseInstanceOutput>> {
        crate::wire::product::exit::finish!("database.GetDatabaseInstance", async {
            crate::wire::product::exit::record_origins!(self.session, input, GetDatabaseInstanceInput; id);
            let instance = self
                .get_instance(ctx, &input.id, &mut Evidence::new())
                .await?;
            Ok(GetDatabaseInstanceOutput { instance })
        })
    }

    async fn get_instance<O>(
        &self,
        ctx: &RequestContext,
        id: &str,
        evidence: &mut Evidence,
    ) -> Result<Instance, Failure<O>> {
        if !valid_id(id) {
            return Err(failure(invalid_input()));
        }
        let operation = read_operation(
            "database.GetDatabaseInstance",
            "vdb-relational/v1/database-instances/id/{}",
        );
        let instance: Instance = self
            .read_path(ctx, &operation, &[id], &[], evidence)
            .await?;
        if instance.id != id {
            return Err(failure(wire::invalid_response(&operation)));
        }
        Ok(instance)
    }

    async fn get_instance_source_locked<O>(
        &self,
        ctx: &RequestContext,
        id: &str,
        sources: &SourceSet,
        evidence: &mut Evidence,
        target_lock: Option<&crate::wire::product::target_lock::TargetLock>,
    ) -> Result<Guarded<Instance>, Failure<O>> {
        if !valid_id(id) {
            return Err(failure(invalid_input()));
        }
        let operation = read_operation(
            "database.GetDatabaseInstance",
            "vdb-relational/v1/database-instances/id/{}",
        );
        let guarded = self
            .read_source_locked::<Instance, O>(
                ctx,
                &operation,
                &[id],
                &[],
                ReceiptClass::Ordinary,
                evidence,
                (sources, target_lock),
            )
            .await?;
        guarded
            .try_map(evidence, |instance| {
                if instance.id != id {
                    return Err(Box::new(wire::invalid_response(&operation)));
                }
                Ok(instance)
            })
            .map_err(|error| failure(*error))
    }

    async fn read_path<T: Data, O>(
        &self,
        ctx: &RequestContext,
        operation: &ReadOperation,
        path: &[&str],
        query: &[(&str, &str)],
        evidence: &mut Evidence,
    ) -> Result<T, Failure<O>> {
        let empty = SourceSet::default();
        self.read_envelope::<Envelope<T>, O>(
            ctx,
            operation,
            path,
            query,
            ReceiptClass::Ordinary,
            evidence,
            &empty,
        )
        .await
        .map(|envelope| envelope.data)
    }

    async fn read_catalogue_source<T: Data + PublicOutput>(
        &self,
        ctx: &RequestContext,
        (id, route): (&'static str, &'static str),
        query: &[(&str, &str)],
        evidence: &mut Evidence,
        sources: &SourceSet,
    ) -> Result<Guarded<T>, Failure<()>> {
        self.read_source::<T, ()>(
            ctx,
            &read_operation(id, route),
            &[],
            query,
            ReceiptClass::Ordinary,
            evidence,
            sources,
        )
        .await
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "Shared guarded read helper for database sources"
    )]
    async fn read_source<T: Data + PublicOutput, O>(
        &self,
        ctx: &RequestContext,
        operation: &ReadOperation,
        path: &[&str],
        query: &[(&str, &str)],
        receipt_class: ReceiptClass,
        evidence: &mut Evidence,
        sources: &SourceSet,
    ) -> Result<Guarded<T>, Failure<O>> {
        self.read_source_locked(
            ctx,
            operation,
            path,
            query,
            receipt_class,
            evidence,
            (sources, None),
        )
        .await
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "Guarded database reads carry target lock and source receipts"
    )]
    async fn read_source_locked<T: Data + PublicOutput, O>(
        &self,
        ctx: &RequestContext,
        operation: &ReadOperation,
        path: &[&str],
        query: &[(&str, &str)],
        receipt_class: ReceiptClass,
        evidence: &mut Evidence,
        (sources, target_lock): (
            &SourceSet,
            Option<&crate::wire::product::target_lock::TargetLock>,
        ),
    ) -> Result<Guarded<T>, Failure<O>> {
        self.read_envelope_locked::<SourcedEnvelope<T>, O>(
            ctx,
            operation,
            path,
            query,
            receipt_class,
            evidence,
            (sources, target_lock),
        )
        .await?
        .guarded
        .ok_or_else(|| failure(operation::unsafe_guard_response(operation.id)))
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "Shared envelope transport helper for database reads"
    )]
    async fn read_envelope<T: Output, O>(
        &self,
        ctx: &RequestContext,
        operation: &ReadOperation,
        path: &[&str],
        query: &[(&str, &str)],
        receipt_class: ReceiptClass,
        evidence: &mut Evidence,
        sources: &SourceSet,
    ) -> Result<T, Failure<O>> {
        self.read_envelope_locked(
            ctx,
            operation,
            path,
            query,
            receipt_class,
            evidence,
            (sources, None),
        )
        .await
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "Database envelope reads carry target lock and source receipts"
    )]
    async fn read_envelope_locked<T: Output, O>(
        &self,
        ctx: &RequestContext,
        operation: &ReadOperation,
        path: &[&str],
        query: &[(&str, &str)],
        receipt_class: ReceiptClass,
        evidence: &mut Evidence,
        (sources, target_lock): (
            &SourceSet,
            Option<&crate::wire::product::target_lock::TargetLock>,
        ),
    ) -> Result<T, Failure<O>> {
        let base = self
            .session
            .endpoints()
            .database
            .as_ref()
            .filter(|_| self.supported_region)
            .ok_or_else(|| failure(Error::new(ErrorClass::InvalidConfig)))?;
        let mut jitter = || self.session.retry_jitter();
        let runtime = self
            .session
            .runtime(ctx, &mut jitter)
            .map_err(|error| failure(*error))?;
        operation::execute_with_evidence::<T>(
            runtime,
            base,
            operation,
            &Options {
                path_ids: PathIds::WithUnderscore,
                receipt_class,
                target_lock,
                ..Options::with_sources(sources)
            },
            path,
            query,
            self.session.bearer_source(),
            bytes::Bytes::new(),
            evidence,
        )
        .await
        .map(|(_, envelope)| envelope)
        .map_err(|error| {
            let (error, _, dispatch) = error.into_parts();
            let error =
                wire::safe_error(operation, error).screen_api(&|text| evidence.text_reflects(text));
            Failure::new(error, None, dispatch)
        })
    }
}
fn invalid_input() -> Error {
    Error::new(ErrorClass::InvalidInput).with_cause(Error::from_api(ApiError::without_fallback(
        "",
        None,
        SafeText::new("InvalidUsage", &[]),
        SafeText::new("vngcloud: invalid input: invalid database selection", &[]),
        false,
    )))
}
fn failure<T>(error: Error) -> Failure<T> {
    Failure::new(error, None, WriteDispatch::NotAWrite)
}
