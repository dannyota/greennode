#[cfg(test)]
mod absence_tests;
mod models;
mod policy;
mod settings;
mod writes;

pub use models::*;
pub use policy::policy_has_public_principal;

use serde_json::value::RawValue;

use super::{
    Client,
    reads::{ResolvedRegion, decode_list, read_failure},
    wire::{
        BUCKET_READ, BucketAbsent, BucketObservation, BucketRead, EmptyRead, Envelope, Read, error,
        invalid_input, invalid_input_with_evidence, still_deleting,
    },
    write_wire::{Target, field_id},
};
use crate::model::wire::{Field, WireField};
use crate::wire::{
    product::{
        absence::AbsenceRoute,
        evidence::Evidence,
        guard::{Guarded, SourceSet, decide_with_sources},
        options::allows_bucket,
    },
    strict_json::{FieldNames, response_shape},
};
use crate::{Error, Failure, RequestContext};

const LIST: Read = Read::get("storage.ListBuckets", "internal/v1/ceph/projects/{}");
const GET_ROUTE: &str = "internal/v1/ceph/projects/{}/{}/details";
const GET: Read = Read::get(BUCKET_READ, GET_ROUTE);
const BUCKET_ROUTE: &str = "internal/v1/ceph/projects/{}/buckets/{}";
const BUCKET_ABSENCE: AbsenceRoute = AbsenceRoute::global(BUCKET_READ, "GET", GET_ROUTE);

fn bucket_absence(
    error: &Error,
    target: &BucketTarget<'_>,
) -> Result<Option<SourceSet>, crate::error::terminal::LookupFailure> {
    if let Some(source) = error.absence_sources(BUCKET_ABSENCE, &target.path())? {
        return Ok(Some(source));
    }
    Ok(error
        .receipt_detail::<BucketAbsent>()?
        .and_then(|receipt| receipt.sources(target.region, target.project, target.bucket))
        .cloned())
}

#[derive(Clone, Copy)]
struct BucketTarget<'a> {
    region: &'a str,
    sources: &'a SourceSet,
    project: &'a str,
    bucket: &'a str,
}

impl<'a> BucketTarget<'a> {
    fn path(&self) -> [&'a str; 2] {
        [self.project, self.bucket]
    }

    fn wire<'b>(&'b self, path: &'b [&'a str]) -> Target<'b> {
        Target {
            region: self.region,
            sources: self.sources,
            path,
            query: &[],
        }
    }
}

#[expect(
    clippy::result_large_err,
    reason = "Errors retain typed SDK diagnostics"
)]
impl Client {
    /// Lists the complete collection of buckets in a vStorage project.
    pub async fn list_buckets(
        &self,
        ctx: &RequestContext,
        input: ListBucketsInput,
    ) -> Result<ListBucketsOutput, Failure<ListBucketsOutput>> {
        crate::wire::product::exit::finish!("storage.ListBuckets", async {
            crate::wire::product::exit::record_origins!(self.session, input, ListBucketsInput; region, project_id);
            self.read_buckets(ctx, &input)
                .await
                .map_err(|error| read_failure(*error))
        })
    }

    async fn read_buckets(
        &self,
        ctx: &RequestContext,
        input: &ListBucketsInput,
    ) -> Result<ListBucketsOutput, Box<Error>> {
        let mut evidence = self.bucket_evidence();
        field_id(LIST.id, "ProjectID", &input.project_id, &evidence)?;
        let region = self
            .resolve_region(ctx, LIST.id, &input.region, &mut evidence)
            .await?;
        let target = Target {
            region: &region.region_id,
            sources: &region.sources,
            path: &[&input.project_id],
            query: &[("limit", "1000")],
        };
        LIST.bucket(
            self,
            ctx,
            target,
            &mut evidence,
            BucketRead::Output,
            |reply, evidence| {
                reply.require_success(LIST.id, evidence)?;
                if reply.has_next() {
                    return Err(error(
                        LIST.id,
                        "",
                        "response has more buckets than one call returns (isNext)",
                        evidence,
                    ));
                }
                let Some(raw) = reply.list() else {
                    return Ok(ListBucketsOutput { items: Vec::new() });
                };
                let mut items = decode_list::<Bucket>(
                    raw,
                    &<Vec<Bucket>>::SCHEMA,
                    FieldNames::Compatible,
                    LIST.id,
                    evidence,
                )?;
                if !items.iter_mut().all(|row| row.redact(evidence)) {
                    return Err(invalid_response(
                        LIST.id,
                        "invalid list response; body withheld",
                        evidence,
                    ));
                }
                Ok(ListBucketsOutput { items })
            },
        )
        .await
    }

    /// Reads one bucket in a vStorage project.
    pub async fn get_bucket(
        &self,
        ctx: &RequestContext,
        input: GetBucketInput,
    ) -> Result<GetBucketOutput, Failure<GetBucketOutput>> {
        crate::wire::product::exit::finish!("storage.GetBucket", async {
            crate::wire::product::exit::record_origins!(self.session, input, GetBucketInput; region, project_id, bucket);
            self.get_bucket_in_region(ctx, &input)
                .await
                .map_err(|error| read_failure(*error))
        })
    }

    async fn get_bucket_in_region(
        &self,
        ctx: &RequestContext,
        input: &GetBucketInput,
    ) -> Result<GetBucketOutput, Box<Error>> {
        let mut evidence = self.bucket_evidence();
        let region = self
            .bucket_region(
                ctx,
                GET.id,
                &input.region,
                &input.project_id,
                &input.bucket,
                &mut evidence,
            )
            .await?;
        let target = BucketTarget {
            region: &region.region_id,
            sources: &region.sources,
            project: &input.project_id,
            bucket: &input.bucket,
        };
        self.read_bucket(ctx, &target, &mut evidence)
            .await
            .map(|bucket| GetBucketOutput { bucket })
    }

    async fn read_bucket(
        &self,
        ctx: &RequestContext,
        target: &BucketTarget<'_>,
        evidence: &mut Evidence,
    ) -> Result<Bucket, Box<Error>> {
        GET.bucket(
            self,
            ctx,
            target.wire(&target.path()),
            evidence,
            BucketRead::Output,
            |reply, evidence| decode_bucket(reply, FieldNames::Compatible, evidence),
        )
        .await
    }

    async fn read_bucket_source(
        &self,
        ctx: &RequestContext,
        target: &BucketTarget<'_>,
        evidence: &mut Evidence,
    ) -> Result<Guarded<Bucket>, Box<Error>> {
        GET.bucket_source(
            self,
            ctx,
            target.wire(&target.path()),
            evidence,
            BucketRead::Output,
            |reply, evidence| decode_bucket(reply, FieldNames::Canonical, evidence),
        )
        .await
    }

    fn bucket_evidence(&self) -> Evidence {
        let mut evidence = Evidence::new();
        evidence.absorb(self.session.configured_credentials());
        evidence
    }

    async fn bucket_region(
        &self,
        ctx: &RequestContext,
        op: &'static str,
        region: &str,
        project: &str,
        bucket: &str,
        evidence: &mut Evidence,
    ) -> Result<ResolvedRegion, Box<Error>> {
        field_id(op, "ProjectID", project, evidence)?;
        if bucket.is_empty() || evidence.id_reflects(bucket) {
            return Err(invalid_input_with_evidence(
                &format!("{op} requires Bucket"),
                evidence,
            ));
        }
        if !allows_bucket(bucket) {
            return Err(invalid_input(&format!(
                "{op} requires Bucket to match ^[A-Za-z0-9][A-Za-z0-9._-]{{0,254}}$"
            )));
        }
        self.resolve_region(ctx, op, region, evidence).await
    }

    async fn probe_missing_bucket(
        &self,
        ctx: &RequestContext,
        target: &BucketTarget<'_>,
        op: &'static str,
        evidence: &mut Evidence,
    ) -> Result<Option<Error>, Box<Error>> {
        let Err(absence) = self.read_bucket_source(ctx, target, evidence).await else {
            return Ok(None);
        };
        let proof = match bucket_absence(&absence, target) {
            Ok(proof) => proof,
            Err(refusal) => return Err(refusal.into_error(*absence)),
        };
        let Some(proof) = proof else { return Ok(None) };
        let mut sources = target.sources.clone();
        sources.extend(&proof);
        decide_with_sources(evidence, &sources, |_| (*absence).with_api_operation(op)).map(Some)
    }

    async fn read_bucket_setting<T: serde::Serialize>(
        &self,
        ctx: &RequestContext,
        request: Read,
        target: &BucketTarget<'_>,
        evidence: &mut Evidence,
        project: impl FnOnce(Envelope, &Evidence) -> Result<T, Box<Error>>,
    ) -> Result<T, Box<Error>> {
        let result = request
            .bucket(
                self,
                ctx,
                target.wire(&target.path()),
                evidence,
                BucketRead::Setting,
                |reply, evidence| {
                    reply.require_success(request.id, evidence)?;
                    project(reply, evidence)
                },
            )
            .await;
        match result {
            Ok(output) => Ok(output),
            Err(error) => Err(self
                .setting_read_error(ctx, request, target, evidence, error)
                .await),
        }
    }

    async fn setting_read_error(
        &self,
        ctx: &RequestContext,
        request: Read,
        target: &BucketTarget<'_>,
        evidence: &mut Evidence,
        error: Box<Error>,
    ) -> Box<Error> {
        let empty = match error.receipt_detail::<EmptyRead>() {
            Ok(empty) => empty,
            Err(crate::error::terminal::Refused) => return Box::new((*error).into_terminal()),
        };
        if let Some(empty) = empty {
            let mut sources = target.sources.clone();
            sources.extend(&empty.0);
            let probe = BucketTarget {
                sources: &sources,
                ..*target
            };
            match self
                .probe_missing_bucket(ctx, &probe, request.id, evidence)
                .await
            {
                Ok(Some(absence)) => return Box::new(absence),
                Ok(None) => {}
                Err(refusal) => return Box::new((*error).into_terminal().with_cause(*refusal)),
            }
        }
        error
    }
}

fn decode_bucket(
    reply: Envelope,
    names: FieldNames,
    evidence: &Evidence,
) -> Result<Bucket, Box<Error>> {
    reply.require_success(GET.id, evidence)?;
    let raw = reply
        .data()
        .ok_or_else(|| error(GET.id, "", "response had no bucket", evidence))?;
    let mut bucket = decode_field::<Bucket>(raw, names).ok_or_else(|| {
        invalid_response(GET.id, "invalid bucket response; body withheld", evidence)
    })?;
    if !bucket.redact(evidence) {
        return Err(invalid_response(
            GET.id,
            "invalid bucket response; body withheld",
            evidence,
        ));
    }
    Ok(bucket)
}

fn decode_field<T: WireField>(raw: &RawValue, names: FieldNames) -> Option<T> {
    response_shape(raw, &T::SCHEMA, names).ok()?;
    serde_json::from_str::<Field<T>>(raw.get())
        .ok()
        .map(|field| field.0)
}

fn invalid_response(op: &'static str, message: &str, evidence: &Evidence) -> Box<Error> {
    error(op, "InvalidResponse", message, evidence)
}
