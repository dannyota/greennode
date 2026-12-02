use super::{Cache, GuardCache, OP, QuoteRequest, Run, Shared, invalid_input};
use crate::Error;
use crate::pricing::{EstimateCoverage, EstimateServer, EstimateStorage, EstimateVolume};
use crate::quote::{
    catalog::{ENCRYPTIONS, StorageRegion, VolumeType, ZONES, storage_region, storage_region_name},
    input,
};
use crate::wire::product::guard::{Guarded, SourceSet};
use std::{future::Future, sync::Arc};

async fn cached<T: Clone>(
    slot: &mut Cache<T>,
    load: impl Future<Output = Result<T, Box<Error>>>,
) -> Shared<T> {
    if let Some(value) = slot {
        return value.clone();
    }
    let value = load.await.map_err(Arc::from);
    *slot = Some(value.clone());
    value
}

async fn guarded_cache<T>(
    slot: &mut GuardCache<T>,
    load: impl Future<Output = Result<Guarded<T>, Box<Error>>>,
) -> Shared<Arc<Guarded<T>>> {
    cached(slot, async { load.await.map(Arc::new) }).await
}

fn invalid(field: &'static str) -> Arc<Error> {
    Arc::new(invalid_input(field))
}

impl Run<'_> {
    async fn project(&mut self) -> Shared<String> {
        cached(&mut self.memo.project, self.catalog.project()).await
    }

    async fn disks(&mut self, zone: &str) -> Shared<(Arc<Guarded<Vec<VolumeType>>>, SourceSet)> {
        let project = self.project().await?;
        let zones = guarded_cache(
            &mut self.memo.zones,
            self.catalog.zones_source(&project, ZONES),
        )
        .await?;
        let rows = zones.recheck(&self.catalog.evidence).map_err(Arc::from)?;
        if !rows.iter().any(|row| row.id == zone) {
            return Err(invalid("ZoneID"));
        }
        let sources = zones.sources().map_err(Arc::from)?.clone();
        let volumes = guarded_cache(
            &mut self.memo.volumes,
            self.catalog.volume_catalog_source(&project, &sources),
        )
        .await?;
        Ok((volumes, sources))
    }

    async fn encryption(&mut self, ids: &[&str], sources: &mut SourceSet) -> Shared<()> {
        if ids.iter().all(|id| id.is_empty()) {
            return Ok(());
        }
        let project = self.project().await?;
        let keys = guarded_cache(
            &mut self.memo.encryption,
            self.catalog
                .encryptions_source(&project, ENCRYPTIONS, sources),
        )
        .await?;
        let rows = keys.recheck(&self.catalog.evidence).map_err(Arc::from)?;
        if ids
            .iter()
            .any(|id| !id.is_empty() && !rows.iter().any(|entry| entry.key == *id))
        {
            return Err(invalid("encryption type"));
        }
        sources.extend(keys.sources().map_err(Arc::from)?);
        Ok(())
    }

    async fn server(&mut self, row: &EstimateServer) -> Shared<Option<QuoteRequest>> {
        let (disks, mut sources) = self.disks(&row.zone_id).await?;
        let disk_rows = disks.recheck(&self.catalog.evidence).map_err(Arc::from)?;
        disk(disk_rows, &row.root_disk_type_id, row.root_disk_size)?;
        if row.data_disk_size > 0 {
            disk(disk_rows, &row.data_disk_type_id, row.data_disk_size)?;
        }
        sources.extend(disks.sources().map_err(Arc::from)?);
        self.encryption(
            &[
                &row.root_disk_encryption_type_id,
                &row.data_disk_encryption_type_id,
            ],
            &mut sources,
        )
        .await?;
        let project = self.project().await?;
        let images = guarded_cache(
            self.memo.images.entry(row.zone_id.clone()).or_default(),
            self.catalog.images_source(&project, &row.zone_id, &sources),
        )
        .await?;
        let image = images
            .recheck(&self.catalog.evidence)
            .map_err(Arc::from)?
            .iter()
            .find(|image| image.id == row.image_id)
            .ok_or_else(|| invalid("ImageID"))?;
        let Some(minimum) = image.root_minimum().filter(|_| image.unlicensed_ubuntu()) else {
            return Ok(None);
        };
        if row.root_disk_size < minimum {
            return Err(invalid("image root minimum"));
        }
        sources.extend(images.sources().map_err(Arc::from)?);
        Ok(Some(QuoteRequest::regional(
            input::server(input::Server {
                zone: &row.zone_id,
                flavor: &row.flavor_id,
                image: &row.image_id,
                root_size: row.root_disk_size,
                root_type: &row.root_disk_type_id,
                data_size: row.data_disk_size,
                data_type: &row.data_disk_type_id,
                encrypted: !row.root_disk_encryption_type_id.is_empty()
                    || !row.data_disk_encryption_type_id.is_empty(),
            }),
            sources,
        )))
    }

    async fn volume(&mut self, row: &EstimateVolume) -> Shared<QuoteRequest> {
        let (disks, mut sources) = self.disks(&row.zone_id).await?;
        disk(
            disks.recheck(&self.catalog.evidence).map_err(Arc::from)?,
            &row.volume_type_id,
            row.size,
        )?;
        sources.extend(disks.sources().map_err(Arc::from)?);
        self.encryption(&[&row.encryption_type_id], &mut sources)
            .await?;
        Ok(QuoteRequest::regional(
            input::volume(
                &row.zone_id,
                &row.volume_type_id,
                row.size,
                &row.encryption_type_id,
            ),
            sources,
        ))
    }

    async fn storage(&mut self, index: usize, row: &EstimateStorage) -> Shared<QuoteRequest> {
        let name = storage_region_name(self.region, &row.region)
            .ok_or_else(|| invalid("storage region"))?;
        let regions = guarded_cache(
            &mut self.memo.regions,
            self.catalog.storage_regions_source(),
        )
        .await?;
        let mut sources = regions.sources().map_err(Arc::from)?.clone();
        let rows = regions.recheck(&self.catalog.evidence).map_err(Arc::from)?;
        let StorageRegion {
            region_id,
            region_name,
        } = storage_region(rows, &name).ok_or_else(|| invalid("storage region"))?;
        if let Some(item) = self.output.items.get_mut(index) {
            item.region = crate::go_text::go_upper(region_name);
        }
        if self.memo.storage.len() >= 32 && !self.memo.storage.contains_key(region_id) {
            return Err(invalid("storage region count"));
        }
        let catalog = guarded_cache(
            self.memo.storage.entry(region_id.clone()).or_default(),
            self.catalog
                .storage_catalog_source(OP, region_id, &sources, true),
        )
        .await?;
        sources.extend(catalog.sources().map_err(Arc::from)?);
        let (purchase, project) = catalog
            .recheck(&self.catalog.evidence)
            .map_err(Arc::from)?
            .resolve(&row.r#type, row.quota_gb)
            .ok_or_else(|| invalid("storage type or quota"))?;
        Ok(QuoteRequest {
            storage: Some(region_id.clone()),
            body: input::storage(row.quota_gb, purchase, project),
            sources,
        })
    }

    fn unknown(&mut self, index: usize, reason: &str) {
        if let Some(item) = self.output.items.get_mut(index) {
            item.price.status = "unknown".into();
            self.output.coverage.push(EstimateCoverage {
                topic: item.kind.clone(),
                scope: item.key.clone(),
                status: "unknown".into(),
                reason: reason.into(),
            });
        }
    }

    pub(super) async fn prepare(&mut self) -> Shared<Vec<Option<QuoteRequest>>> {
        enum Row<'a> {
            Server(&'a EstimateServer),
            Volume(&'a EstimateVolume),
            Ip(&'a crate::pricing::EstimatePublicIp),
            Storage(&'a EstimateStorage),
        }
        let rows = self
            .input
            .servers
            .iter()
            .map(Row::Server)
            .chain(self.input.volumes.iter().map(Row::Volume))
            .chain(self.input.public_ips.iter().map(Row::Ip))
            .chain(self.input.storage.iter().map(Row::Storage));
        let mut requests = Vec::with_capacity(self.output.items.len());
        for (index, row) in rows.enumerate() {
            if self.stopped {
                break;
            }
            let (key, result) = match row {
                Row::Server(row) => {
                    let result = self.server(row).await;
                    if matches!(result, Ok(None)) {
                        self.unknown(index, "image-price-unverified");
                    }
                    (&row.key, result)
                }
                Row::Volume(row) => (&row.key, self.volume(row).await.map(Some)),
                Row::Ip(row) if row.kind == "public-vip" => (
                    &row.key,
                    self.project().await.map(|_| {
                        Some(QuoteRequest::regional(
                            input::public_ip(&row.r#type),
                            SourceSet::default(),
                        ))
                    }),
                ),
                Row::Ip(row) => {
                    self.unknown(index, "ip-price-unverified");
                    (&row.key, Ok(None))
                }
                Row::Storage(row) => (&row.key, self.storage(index, row).await.map(Some)),
            };
            match result {
                Ok(request) => requests.push(request),
                Err(error) => {
                    if error.has_class(crate::ErrorClass::InvalidInput) {
                        return Err(error);
                    }
                    self.handle(key, error)?;
                    requests.push(None);
                }
            }
        }
        Ok(requests)
    }
}

fn disk(types: &[VolumeType], id: &str, size: i64) -> Shared<()> {
    let typ = types
        .iter()
        .find(|typ| typ.quote_id() == id)
        .ok_or_else(|| invalid("disk type"))?;
    if !(typ.min_size..=typ.max_size).contains(&size) {
        return Err(invalid("disk size"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pricing::EstimateInput;
    use crate::quote::catalog::Catalog;
    use crate::wire::test_server::{Response, Server};
    use crate::{Config, ConfigOptions, EndpointOverrides, RequestContext, Secret};

    #[tokio::test]
    async fn estimate_rechecks_cached_zone_before_using_it_again() {
        let json = |body: &str| Response::Http {
            status: "200 OK".into(),
            headers: vec![("Content-Length".into(), body.len().to_string())],
            body: body.as_bytes().to_vec(),
        };
        let server = Server::start(vec![
            json(r#"{"data":[{"uuid":"zone-1","name":"pre6A6B6Cpost","isEnabled":true}]}"#),
            json(r#"{"volumeTypeZones":[]}"#),
        ]);
        let config = Config::new(
            ConfigOptions::default()
                .with_region("hcm-3".into())
                .with_clock(crate::testing::retry_clock())
                .with_static_token(Secret::new("toy-setup"))
                .with_endpoint_overrides(EndpointOverrides {
                    vserver: Some(server.origin.clone()),
                    ..Default::default()
                }),
        )
        .unwrap();
        config
            .session()
            .set_test_product_root(server.root_der.clone());
        let input = EstimateInput::default();
        let (ctx, _) = RequestContext::new();
        crate::wire::product::exit::scope(async {
            let mut run = Run {
                input: &input,
                catalog: Catalog::new(config.session(), &ctx, 10),
                region: "hcm-3",
                memo: super::super::Memo {
                    project: Some(Ok("project-1".into())),
                    ..Default::default()
                },
                output: super::super::accounting::initialize(
                    &input,
                    "hcm-3",
                    time::OffsetDateTime::UNIX_EPOCH,
                ),
                errors: Vec::new(),
                stopped: false,
            };
            assert!(run.disks("zone-1").await.is_ok());
            run.catalog
                .evidence
                .add_bearer(&Secret::new("pre6A6B6Cpost"));
            let Err(error) = run.disks("zone-1").await else {
                panic!("retained zone was reused after a later credential");
            };
            assert_eq!(error.api_error().unwrap().code(), "InvalidResponse");
            assert_eq!(run.catalog.requests(), 2);
            assert_eq!(server.requests(), 2);
        })
        .await;
    }
}
