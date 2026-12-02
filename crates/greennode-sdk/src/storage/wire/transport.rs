use bytes::Bytes;
use http::Method;
use serde_json::Value;

use super::*;
use crate::RequestContext;
use crate::storage::{Client, write_wire::Target};
use crate::wire::product::{
    guard::{Guarded, SourceSet},
    lossy,
    operation::{Operation, Reflection, RouteAuth, execute_raw},
    options::{Options, Sources},
    output::PublicOutput,
    redirect::{Classification, Retry},
    retry,
    sender::Response,
};
use crate::wire::strict_json::Field;

struct ReadRoute<'a> {
    sources: &'a SourceSet,
    scope: Option<&'a str>,
    path: &'a [&'a str],
    query: &'a [(&'a str, &'a str)],
    no_redirect: bool,
    probe_empty: bool,
}

impl Read {
    pub(in crate::storage) async fn send<T>(
        self,
        client: &Client,
        ctx: &RequestContext,
        scope: Option<(&str, &SourceSet)>,
        query: &[(&str, &str)],
        evidence: &mut Evidence,
        project: impl FnOnce(Envelope, &mut Evidence) -> Result<T, Box<Error>>,
    ) -> Result<T, Box<Error>> {
        self.exchange(
            client,
            ctx,
            ReadRoute {
                scope: scope.map(|(id, _)| id),
                sources: scope.map_or(&SourceSet::default(), |(_, sources)| sources),
                path: &[],
                query,
                no_redirect: false,
                probe_empty: false,
            },
            Bytes::new(),
            evidence,
            project,
        )
        .await
    }

    pub(in crate::storage) async fn source<T: PublicOutput + Serialize>(
        self,
        client: &Client,
        ctx: &RequestContext,
        target: Option<Target<'_>>,
        report_redirect: bool,
        evidence: &mut Evidence,
        project: impl FnOnce(Envelope, &Evidence) -> Result<T, Box<Error>>,
    ) -> Result<Guarded<T>, Box<Error>> {
        let empty = SourceSet::default();
        let route = ReadRoute {
            scope: target.as_ref().map(|target| target.region),
            sources: target.as_ref().map_or(&empty, |target| target.sources),
            path: target.as_ref().map_or(&[], |target| target.path),
            query: target.as_ref().map_or(&[], |target| target.query),
            no_redirect: report_redirect,
            probe_empty: false,
        };
        self.exchange_source(client, ctx, route, Bytes::new(), evidence, project)
            .await
    }

    pub(in crate::storage) async fn bucket<T>(
        self,
        client: &Client,
        ctx: &RequestContext,
        target: Target<'_>,
        evidence: &mut Evidence,
        mode: BucketRead,
        project: impl FnOnce(Envelope, &mut Evidence) -> Result<T, Box<Error>>,
    ) -> Result<T, Box<Error>> {
        self.exchange(
            client,
            ctx,
            ReadRoute {
                scope: Some(target.region),
                sources: target.sources,
                path: target.path,
                query: target.query,
                no_redirect: false,
                probe_empty: mode == BucketRead::Setting,
            },
            Bytes::new(),
            evidence,
            project,
        )
        .await
    }

    pub(in crate::storage) async fn bucket_source<T: PublicOutput + Serialize>(
        self,
        client: &Client,
        ctx: &RequestContext,
        target: Target<'_>,
        evidence: &mut Evidence,
        mode: BucketRead,
        project: impl FnOnce(Envelope, &Evidence) -> Result<T, Box<Error>>,
    ) -> Result<Guarded<T>, Box<Error>> {
        self.exchange_source(
            client,
            ctx,
            ReadRoute {
                scope: Some(target.region),
                sources: target.sources,
                path: target.path,
                query: target.query,
                no_redirect: true,
                probe_empty: mode == BucketRead::Setting,
            },
            Bytes::new(),
            evidence,
            project,
        )
        .await
    }

    pub(in crate::storage) async fn price<T: PublicOutput + Serialize>(
        self,
        client: &Client,
        ctx: &RequestContext,
        (region, sources): (&str, &SourceSet),
        body: &Value,
        evidence: &mut Evidence,
        project: impl FnOnce(Envelope, &Evidence) -> Result<T, Box<Error>>,
    ) -> Result<Guarded<T>, Box<Error>> {
        let body = crate::model::sorted_value::to_vec(body).map_err(|_| invalid_input(self.id))?;
        self.exchange_source(
            client,
            ctx,
            ReadRoute {
                scope: Some(region),
                sources,
                path: &[],
                query: &[("region_id", region)],
                no_redirect: true,
                probe_empty: false,
            },
            Bytes::from(body),
            evidence,
            project,
        )
        .await
    }

    async fn exchange_source<T: PublicOutput + Serialize>(
        self,
        client: &Client,
        ctx: &RequestContext,
        target: ReadRoute<'_>,
        body: Bytes,
        evidence: &mut Evidence,
        project: impl FnOnce(Envelope, &Evidence) -> Result<T, Box<Error>>,
    ) -> Result<Guarded<T>, Box<Error>> {
        let response = self
            .receive(client, ctx, &target, body, true, evidence)
            .await?;
        let result = response.decode_source(evidence, |body| {
            let envelope = self.decode_envelope(body, &response, &target, true, evidence)?;
            crate::model::wire::decode_guarded(|| project(envelope, evidence))
        });
        match bucket_proofs::observe(self.id, result, &response, evidence) {
            Err(error) if target.probe_empty && is_empty_response(&error) => Err(
                bucket_proofs::with_empty_source(error, &response, evidence)?,
            ),
            result => result,
        }
    }

    async fn exchange<T>(
        self,
        client: &Client,
        ctx: &RequestContext,
        target: ReadRoute<'_>,
        body: Bytes,
        evidence: &mut Evidence,
        project: impl FnOnce(Envelope, &mut Evidence) -> Result<T, Box<Error>>,
    ) -> Result<T, Box<Error>> {
        let guard = self.list_guard.is_some() || target.no_redirect || evidence.guards_reads();
        let response = self
            .receive(client, ctx, &target, body, guard, evidence)
            .await?;
        let result = response.decode_projection(|body| {
            let envelope = self.decode_envelope(body, &response, &target, guard, evidence)?;
            if guard {
                crate::model::wire::decode_guarded(|| project(envelope, evidence))
            } else {
                project(envelope, evidence)
            }
        });
        let result = bucket_proofs::observe(self.id, result, &response, evidence);
        match result {
            Err(error) if target.probe_empty && is_empty_response(&error) => Err(
                bucket_proofs::with_empty_source(error, &response, evidence)?,
            ),
            result => result,
        }
    }

    async fn receive(
        self,
        client: &Client,
        ctx: &RequestContext,
        target: &ReadRoute<'_>,
        body: Bytes,
        guard: bool,
        evidence: &mut Evidence,
    ) -> Result<Response, Box<Error>> {
        let ReadRoute {
            scope,
            sources,
            path,
            query,
            no_redirect,
            ..
        } = *target;
        let is_quote = !body.is_empty();
        let session = &client.session;
        let base = session
            .endpoints()
            .storage
            .as_ref()
            .ok_or_else(|| Box::new(Error::new(ErrorClass::InvalidConfig)))?;
        let mut jitter = || session.retry_jitter();
        let runtime = session.runtime(ctx, &mut jitter)?;
        let operation = Operation {
            id: self.id,
            template: self.route,
            method: if is_quote { Method::POST } else { Method::GET },
            class: Classification::Read,
            retry: Retry::Repeatable,
            success: OK,
            cap: CAP,
            allow_recovery: true,
            allow_empty: false,
            no_output: false,
            keep_status: false,
            overflow_overrides_status: false,
            sensitive: self.sensitive,
            raw_body: false,
            reflection: if guard {
                Reflection::Guard
            } else {
                Reflection::Redact
            },
            no_redirect,
            report_redirect: no_redirect,
            retry_config: retry::Config::default(),
        };
        let headers = scope.map(|id| [("region", id), ("region_id", id)]);
        let options = Options {
            headers: headers.as_ref().map_or(&[], |headers| headers.as_slice()),
            storage_bucket_segment: (path.len() == 2
                && self.route.starts_with("internal/v1/ceph/projects/"))
            .then_some(1),
            identifier_query_keys: &["projectId", "region_id"],
            identifier_paths: if is_quote {
                crate::quote::input::STORAGE_IDENTIFIERS
            } else {
                &[]
            },
            sources: Sources::Declared(sources),
            ..Options::DEFAULT
        };
        let answer = execute_raw(
            runtime,
            base,
            &operation,
            &options,
            path,
            query,
            RouteAuth::Bearer(session.bearer_source()),
            body,
            evidence,
        )
        .await
        .map_err(|failure| {
            let (error, _, _) = failure.into_parts();
            self.http_error(error, evidence)
        })?;
        let fields = [
            Field {
                name: "code",
                children: &[],
            },
            Field {
                name: "message",
                children: &[],
            },
        ];
        answer
            .classify_strict_json(self.id, OK, (true, false, Retry::Repeatable), &fields)
            .map_err(|error| self.http_error(*error, evidence))
            .or_else(|error| bucket_proofs::observe(self.id, Err(error), &answer, evidence))?;
        Ok(answer)
    }

    fn decode_envelope(
        self,
        body: &[u8],
        answer: &Response,
        target: &ReadRoute<'_>,
        guard: bool,
        evidence: &Evidence,
    ) -> Result<Envelope, Box<Error>> {
        if body.len() > CAP
            || active_budget().is_some_and(|work| !work.charge(body.len().saturating_mul(4)))
        {
            return Err(self.empty(evidence));
        }
        lossy::with_normalized(body, |text| self.decode(text, evidence)).and_then(|mut envelope| {
            envelope.clean_request = answer.clean_request();
            envelope.absence = bucket_proofs::envelope_absence(
                self.id,
                envelope.success,
                envelope.code.as_deref().and_then(parse_code),
                (target.scope, target.path),
                answer,
                evidence,
            )?;
            if guard && has_alias(&envelope.fields, ENVELOPE.iter().map(|field| field.name)) {
                return Err(error(
                    self.id,
                    "InvalidResponse",
                    "invalid storage response; body withheld",
                    evidence,
                ));
            }
            Ok(envelope)
        })
    }
}
