mod alias;
mod catalog;
mod cidr;
mod create;
mod delete;
mod fold_table;
mod model;
mod request;
mod types;

#[cfg(test)]
#[path = "../tests/child/retained_guards.rs"]
mod retained_guards;

pub use types::*;

use http::Method;
use serde::Serialize;
use serde_json::Value;
use std::time::Duration;

use super::load_balancer_writes::decode_with;
use super::wire::{DecodeError, WireField};
use super::write::{
    PROVENANCE, Settlement, Write, guard_operation, local, not_sent, rejected_response,
    write_operation,
};
use super::{Client, invalid_input};
use crate::endpoint::Base;
use crate::quote::catalog::unique;
use crate::quote::request as quote_request;
use crate::wire::product::{
    evidence::Evidence,
    guard::{AcknowledgedId, Guarded, SourceSet, decide_with_sources},
    operation::Operation,
    options::PathIds,
    sender::Response,
};
use crate::wire::strict_json::{self, Shape};
use crate::{Error, ErrorClass, Failure, RequestContext, WriteDispatch};
use model::{Group, ListenerWire, Member, Parent, PoolWire};
use request::GuardModel;

const POOLS: &str = "v1/global-load-balancers/{}/global-pools";
const POOL: &str = "v1/global-load-balancers/{}/global-pools/{}";
const LISTENERS: &str = "v1/global-load-balancers/{}/global-listeners";
const LISTENER: &str = "v1/global-load-balancers/{}/global-listeners/{}";
const GROUPS: &str = "v1/global-load-balancers/{}/global-pools/{}/pool-members";
const GROUP: &str = "v1/global-load-balancers/{}/global-pools/{}/pool-members/{}";
const PACKAGES: &str = "v1/packages";
const PARENT: &str = "v1/global-load-balancers/{}";
const CREATE_WAIT: Duration = Duration::from_secs(900);
const DELETE_WAIT: Duration = Duration::from_secs(600);
const PROVIDER_TEXT: &str = "request rejected by the API";
const TCP: &str = "TCP";
const ALGORITHM: &str = "ROUND_ROBIN";
const PRIVATE: &str = "PRIVATE";
const HEALTHY: i64 = 3;
const UNHEALTHY: i64 = 3;
const INTERVAL: i64 = 30;
const HEALTH_TIMEOUT: i64 = 5;
const TRAFFIC: i64 = 100;
const WEIGHT: i64 = 1;

struct Child<'a>(Write<'a>);

impl Client {
    #[allow(clippy::result_large_err)]
    fn start_child<O>(&self, id: &'static str) -> Result<Child<'_>, Failure<O>> {
        let write = self.start_write(id)?;
        let vserver = quote_request::Product::Regional
            .endpoint(&self.session)
            .map(Base::configured_url);
        let trusted = vserver
            == self
                .session
                .default_endpoints()
                .vserver
                .as_ref()
                .map(Base::configured_url);
        #[cfg(any(test, feature = "test-support"))]
        let trusted = trusted
            || self
                .session
                .is_write_fixture(crate::testing::Product::GlobalLoadBalancer);
        if trusted {
            Ok(Child(write))
        } else {
            Err(not_sent(local(
                ErrorClass::InvalidConfig,
                "InvalidConfig",
                PROVENANCE,
            )))
        }
    }
}

impl Child<'_> {
    fn screen_input(&mut self, ctx: &RequestContext, values: &Value) -> Result<(), Box<Error>> {
        let session = &self.0.client.session;
        let mut jitter = || session.retry_jitter();
        if let Some(credentials) = session.runtime(ctx, &mut jitter)?.configured_credentials {
            self.0.evidence.absorb(credentials);
        }
        if self.0.evidence.output_reflects(values) {
            Err(refuse("a request value contains a credential"))
        } else {
            Ok(())
        }
    }

    fn invalid(&self, detail: DecodeError) -> Box<Error> {
        Box::new(
            quote_request::api(
                self.0.id,
                (!self.0.evidence.text_reflects("200")).then_some(200),
                "InvalidResponse",
                "response failed validation; body withheld",
                false,
            )
            .with_detail(detail),
        )
    }

    fn acceptance(
        &mut self,
        reply: &Response,
        template: &'static str,
        valid: impl FnOnce(&model::Acceptance) -> bool,
    ) -> Result<Option<(Guarded<model::Acceptance>, AcknowledgedId)>, Box<Error>> {
        let op = guard_operation(self.0.id, template);
        let Ok(value) = reply.decode_accepted_projection(|body| {
            let value = decode_canonical(&op, body, &model::Acceptance::SHAPE)?;
            valid(&value)
                .then_some(value)
                .ok_or_else(|| self.invalid(DecodeError::InvalidShape))
        }) else {
            return Ok(None);
        };
        let Some(receipt) = reply.clean_receipt() else {
            return Ok(None);
        };
        let guarded = receipt.guard(value)?;
        let id = guarded
            .acknowledged_id(|value| Some(&value.id))?
            .ok_or_else(|| {
                Box::new(crate::wire::product::operation::unsafe_guard_response(
                    self.0.id,
                ))
            })?;
        Ok(Some((guarded, id)))
    }

    fn fail<O: Serialize>(&self, reason: &'static str, partial: O) -> Failure<O> {
        self.0.finish(Settlement::Unknown(reason), Some(partial))
    }

    async fn parent(
        &mut self,
        ctx: &RequestContext,
        glb: &str,
        sources: &SourceSet,
    ) -> Result<Guarded<Parent>, Box<Error>> {
        let guarded = self
            .read_guard::<Parent>(ctx, PARENT, &[glb], false, sources)
            .await?;
        let parent = guarded.recheck(&self.0.evidence)?;
        if parent.id != glb
            || parent.kind != "Layer 4"
            || !active(&parent.status)
            || parent.package.is_empty()
        {
            return Err(refuse(
                "the load balancer is not an eligible Layer 4 load balancer",
            ));
        }
        Ok(guarded)
    }

    async fn pools(
        &mut self,
        ctx: &RequestContext,
        glb: &str,
        sources: &SourceSet,
    ) -> Result<Guarded<Vec<PoolWire>>, Box<Error>> {
        self.list(ctx, POOLS, &[glb], sources, |row: &PoolWire| &row.id)
            .await
    }

    async fn listeners(
        &mut self,
        ctx: &RequestContext,
        glb: &str,
        sources: &SourceSet,
    ) -> Result<Guarded<Vec<ListenerWire>>, Box<Error>> {
        self.list(ctx, LISTENERS, &[glb], sources, |row: &ListenerWire| {
            &row.id
        })
        .await
    }

    async fn groups(
        &mut self,
        ctx: &RequestContext,
        glb: &str,
        sources: &SourceSet,
        pool: &str,
    ) -> Result<Guarded<Vec<Group>>, Box<Error>> {
        self.list(ctx, GROUPS, &[glb, pool], sources, |row: &Group| &row.id)
            .await
    }

    async fn list<T: GuardModel>(
        &mut self,
        ctx: &RequestContext,
        template: &'static str,
        path: &[&str],
        sources: &SourceSet,
        id: impl Fn(&T) -> &str,
    ) -> Result<Guarded<Vec<T>>, Box<Error>> {
        let rows = self
            .read_guard::<Vec<T>>(ctx, template, path, false, sources)
            .await?;
        self.unique(
            rows.recheck(&self.0.evidence)?.iter().map(id),
            PathIds::Strict,
        )?;
        Ok(rows)
    }

    fn unique<'a>(
        &self,
        ids: impl IntoIterator<Item = &'a str>,
        rule: PathIds,
    ) -> Result<(), Box<Error>> {
        unique(self.0.id, ids, rule).map_err(|_| self.invalid(DecodeError::InvalidShape))
    }

    async fn no_listeners(
        &mut self,
        ctx: &RequestContext,
        glb: &str,
        sources: &SourceSet,
    ) -> Result<Guarded<Vec<ListenerWire>>, Box<Error>> {
        let rows = self.listeners(ctx, glb, sources).await?;
        if rows.recheck(&self.0.evidence)?.is_empty() {
            Ok(rows)
        } else {
            Err(refuse("the load balancer has a listener"))
        }
    }

    async fn exact_pool(
        &mut self,
        ctx: &RequestContext,
        glb: &str,
        sources: &SourceSet,
        id: &str,
        name: &str,
    ) -> Result<Guarded<PoolWire>, Box<Error>> {
        let guarded = self
            .read_guard::<PoolWire>(ctx, POOL, &[glb, id], false, sources)
            .await?;
        let pool = guarded.recheck(&self.0.evidence)?;
        if pool.id != id
            || pool.glb != glb
            || (!name.is_empty() && pool.name != name)
            || pool.protocol != TCP
            || pool.algorithm != ALGORITHM
            || pool.health.as_ref().is_none_or(|h| {
                h.pool != id
                    || h.glb != glb
                    || h.protocol != TCP
                    || h.healthy_threshold != HEALTHY
                    || h.unhealthy_threshold != UNHEALTHY
                    || h.interval != INTERVAL
                    || h.timeout != HEALTH_TIMEOUT
            })
        {
            return Err(refuse(
                "the pool does not match the supported TCP configuration",
            ));
        }
        Ok(guarded)
    }

    async fn exact_group(
        &mut self,
        ctx: &RequestContext,
        glb: &str,
        sources: &SourceSet,
        pool: &str,
        group: &str,
    ) -> Result<Guarded<Group>, Box<Error>> {
        if !PathIds::Strict.allows(group) {
            return Err(self.invalid(DecodeError::InvalidShape));
        }
        let guarded = self
            .read_guard::<Group>(ctx, GROUP, &[glb, pool, group], false, sources)
            .await?;
        let row = guarded.recheck(&self.0.evidence)?;
        if row.id != group
            || row.pool != pool
            || row.glb != glb
            || row.kind != PRIVATE
            || row.traffic_dial != TRAFFIC
            || member(row).is_none_or(|m| {
                !PathIds::WithUnderscore.allows(&m.id)
                    || m.group != group
                    || m.glb != glb
                    || m.backup_role != Some(false)
                    || m.weight != WEIGHT
                    || !valid_port(m.port)
                    || m.monitor_port != m.port
                    || m.subnet.is_empty()
                    || m.address.is_empty()
            })
        {
            return Err(refuse(
                "the member group does not match the supported private backend",
            ));
        }
        Ok(guarded)
    }

    async fn chain(
        &mut self,
        ctx: &RequestContext,
        glb: &str,
        sources: &SourceSet,
        pool: &str,
        group: Option<&str>,
        name: &str,
    ) -> Result<Guarded<Chain>, Box<Error>> {
        let pools = self.pools(ctx, glb, sources).await?;
        if !matches!(pools.recheck(&self.0.evidence)?.as_slice(), [row] if row.id == pool) {
            return Err(refuse(
                "the load balancer must hold exactly the expected pool",
            ));
        }
        let mut sources = sources.clone();
        sources.extend(pools.sources()?);
        let pool_detail = self.exact_pool(ctx, glb, &sources, pool, name).await?;
        sources.extend(pool_detail.sources()?);
        let rows = self.groups(ctx, glb, &sources, pool).await?;
        let [row] = rows.recheck(&self.0.evidence)?.as_slice() else {
            return Err(refuse(
                "the pool must hold exactly the expected member group",
            ));
        };
        if group.is_some_and(|id| row.id != id) {
            return Err(refuse(
                "the pool must hold exactly the expected member group",
            ));
        }
        sources.extend(rows.sources()?);
        let group = self.exact_group(ctx, glb, &sources, pool, &row.id).await?;
        let evidence = &self.0.evidence;
        let (pool, pool_proof) = pool_detail.into_checked_parts(evidence)?;
        group
            .with_proofs_of(&pools)
            .with_proofs_of(&pool_proof)
            .with_proofs_of(&rows)
            .try_map(evidence, |group| Ok(Chain { pool, group }))
    }
}

fn decode_canonical<T: serde::de::DeserializeOwned + Default>(
    op: &Operation,
    body: &[u8],
    shape: &Shape<'_>,
) -> Result<T, Box<Error>> {
    decode_with(op, body, shape, strict_json::validate_canonical_shape)
}

#[expect(
    clippy::boxed_local,
    reason = "Converts internal boxed errors at the public Failure boundary"
)]
fn preflight<O>(error: Box<Error>) -> Failure<O> {
    not_sent(*error)
}

fn refuse(message: &str) -> Box<Error> {
    Box::new(invalid_input(message.into()))
}

fn valid_port(port: i64) -> bool {
    (1..=65_535).contains(&port)
}

fn ids(op: &'static str, fields: &[(&str, &str)]) -> Result<(), Box<Error>> {
    let operation = guard_operation(op, "");
    super::path_ids(&operation, fields)
        .map(|_| ())
        .map_err(|message| refuse(&message))
}

fn required(op: &'static str, fields: &[(&str, bool)]) -> Result<(), Box<Error>> {
    if let Some((field, _)) = fields.iter().find(|(_, present)| !present) {
        Err(refuse(&format!("{op} requires {field}")))
    } else {
        Ok(())
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum State {
    Active,
    Transitioning,
    Failed,
    Unknown,
}

fn active(status: &str) -> bool {
    crate::go_text::go_equal_fold(status, "ACTIVE")
}

fn state(status: &str) -> State {
    match crate::go_text::go_upper(status).as_str() {
        "ACTIVE" => State::Active,
        "CREATING" | "PENDING" | "PROVISIONING" | "UPDATING" => State::Transitioning,
        "ERROR" => State::Failed,
        _ => State::Unknown,
    }
}

fn healthy(status: &str) -> bool {
    matches!(
        crate::go_text::go_upper(status).as_str(),
        "ONLINE" | "OFFLINE" | "HEALTHY" | "UNHEALTHY"
    )
}

fn member_state(status: &str) -> State {
    if healthy(status) {
        State::Active
    } else if state(status) == State::Active {
        State::Unknown
    } else {
        state(status)
    }
}

fn member(group: &Group) -> Option<&Member> {
    match group.members.as_slice() {
        [member] => Some(member),
        _ => None,
    }
}

struct Chain {
    pool: PoolWire,
    group: Group,
}

impl Chain {
    fn state(&self) -> State {
        [
            state(&self.pool.status),
            self.pool
                .health
                .as_ref()
                .map_or(State::Unknown, |h| state(&h.status)),
            member_state(&self.group.status),
            member(&self.group).map_or(State::Unknown, |m| member_state(&m.status)),
        ]
        .into_iter()
        .max()
        .unwrap_or(State::Unknown)
    }
}

fn safe_id(id: &str, evidence: &Evidence) -> String {
    if evidence.id_reflects(id) {
        "<redacted>".into()
    } else {
        id.into()
    }
}

#[cfg(test)]
mod case_tests {
    use super::*;

    #[test]
    fn child_state_uses_go_uppercase() {
        assert!(matches!(state("creatıng"), State::Transitioning));
        assert!(matches!(state("creatßng"), State::Unknown));
    }

    #[test]
    fn child_health_uses_go_uppercase() {
        assert!(healthy("onlıne"));
        assert!(!healthy("onlßne"));
    }
}
