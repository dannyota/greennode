use super::*;

pub(super) struct Child<'a> {
    pub(super) operation: &'static str,
    pub(super) kind: &'static str,
    pub(super) read: Read,
    pub(super) ids: &'a [(&'static str, &'a str)],
    pub(super) load_balancer: &'a str,
    pub(super) id: &'a str,
}

pub(in crate::loadbalancer) fn valid_progress(progress: &str) -> bool {
    let mut bytes = progress.bytes();
    progress.len() <= 64
        && bytes.next().is_some_and(|b| b.is_ascii_uppercase())
        && bytes.all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-'))
}

pub(super) fn busy(progress: &str, parent: bool) -> bool {
    matches!(progress, "CREATING" | "UPDATING" | "DELETING")
        || (parent && progress == "CREATING-BILLING")
}

#[expect(
    clippy::disallowed_methods,
    reason = "sdk-screening.md withholds non-ASCII authenticated error messages"
)]
pub(super) fn message_has_phrase(message: &str, phrases: &[&[u8]]) -> bool {
    phrases.iter().any(|phrase| {
        message
            .as_bytes()
            .windows(phrase.len())
            .any(|part| part.eq_ignore_ascii_case(phrase))
    })
}

pub(super) fn classified_refusal(
    child: &Child<'_>,
    status: StatusCode,
    body: &[u8],
) -> Option<(bool, bool)> {
    if !matches!(child.kind, "listener" | "pool")
        || !matches!(status, StatusCode::BAD_REQUEST | StatusCode::CONFLICT)
        || body.len() > 4096
        || std::str::from_utf8(body).is_err()
    {
        return None;
    }
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Refusal {
        message: String,
    }
    let refusal: Refusal = crate::wire::product::lossy::from_slice(body).ok()?;
    let message = crate::go_text::go_lower(refusal.message.trim());
    let parent = crate::go_text::go_lower(child.load_balancer);
    let id = crate::go_text::go_lower(child.id);
    let parent_busy = ["not ready", "updating", "creating", "deleting"]
        .iter()
        .any(|state| message == format!("load balancer id {parent} is {state}"));
    let child_busy = if child.kind == "listener" {
        message == format!("listener id {id} is not ready")
    } else {
        message == format!("pool id {id} is updating")
    };
    Some((
        parent_busy || child_busy,
        message.contains("is used in listener"),
    ))
}

pub(super) fn busy_refusal(
    child: &Child<'_>,
    status: StatusCode,
    body: &[u8],
    evidence: &Evidence,
) -> bool {
    let scoped = matches!(child.kind, "listener" | "pool");
    (!scoped || classified_refusal(child, status, body).is_some_and(|value| value.0 && !value.1))
        && crate::wire::product::response::inspect_error_body_message(
            body,
            evidence.credentials(),
            |message| {
                message_has_phrase(
                    message,
                    &[
                        b"is not ready",
                        b"is updating",
                        b"is creating",
                        b"is deleting",
                    ],
                )
            },
        ) == Some(true)
}

pub(super) fn canonical_field<T: WireField>(
    fields: &Envelope<'_>,
    read: &Read,
    evidence: &Evidence,
    name: &str,
) -> Result<T, Box<Error>> {
    read.parse(fields.canonical_raw(read, evidence, name)?, evidence)
}

macro_rules! shape {
    ($($key:literal),* ; $($nested:literal => $shape:expr),* $(,)?) => {
        Shape::Object(&[
            $(ShapeField { name: $key, shape: Shape::Any },)*
            $(ShapeField { name: $nested, shape: $shape },)*
        ])
    };
}

const MONITOR: Shape<'_> = shape!("timeout", "createdAt", "updatedAt", "domainName",
    "httpVersion", "healthCheckProtocol", "interval", "healthyThreshold", "unhealthyThreshold",
    "healthCheckMethod", "healthCheckPath", "successCode", "progressStatus", "displayStatus";);
const MEMBER: Shape<'_> = shape!("uuid", "address", "protocolPort", "weight", "monitorPort",
    "subnetId", "name", "poolId", "typeCreate", "backup", "displayStatus", "createdAt",
    "updateAt", "createdBy", "progressStatus";);
const POOL: Shape<'_> = shape!("uuid", "name", "protocol", "description", "loadBalanceMethod",
    "displayStatus", "progressStatus", "stickiness", "tlsEncryption";
    "members" => Shape::Array(&MEMBER), "healthMonitor" => MONITOR);
const HEADER: Shape<'_> = shape!("headerName", "headerValue";);
const LISTENER: Shape<'_> = shape!("uuid", "name", "description", "protocol", "protocolPort",
    "connectionLimit", "defaultPoolId", "defaultPoolName", "timeoutClient", "timeoutMember",
    "timeoutConnection", "allowedCidrs", "certificateAuthorities", "displayStatus", "createdAt",
    "updatedAt", "defaultCertificateAuthority", "clientCertificateAuthentication", "progressStatus";
    "insertHeaders" => Shape::Array(&HEADER));
const RULE: Shape<'_> = shape!("uuid", "compareType", "ruleValue", "ruleType", "provisioningStatus", "operatingStatus";);
const POLICY: Shape<'_> = shape!("uuid", "name", "description", "redirectPoolId", "redirectPoolName",
    "action", "redirectUrl", "redirectHttpCode", "keepQueryString", "position", "displayStatus",
    "createdAt", "updatedAt", "progressStatus"; "l7Rules" => Shape::Array(&RULE));

impl Client {
    pub(super) async fn child_listed(
        &self,
        ctx: &RequestContext,
        child: &Child<'_>,
        (sources, target_lock): (
            &SourceSet,
            Option<&crate::wire::product::target_lock::TargetLock>,
        ),
        evidence: &mut Evidence,
    ) -> Result<Guarded<bool>, Box<Error>> {
        let read = if child.kind == "listener" {
            Read {
                id: "loadbalancer.ListListeners",
                route: "v2/{}/loadBalancers/{}/listeners",
            }
        } else {
            Read {
                id: "loadbalancer.ListPools",
                route: "v2/{}/loadBalancers/{}/pools",
            }
        };
        self.read_guard_locked(
            ctx,
            super::super::wire::GuardRead(&read),
            &[("LoadBalancerID", child.load_balancer)],
            &[],
            (sources, target_lock),
            evidence,
            |text, evidence| {
                if text.len() > 1 << 20 {
                    return Err(read.decode_error(evidence, DecodeError::InvalidShape));
                }
                let wrapper = Envelope::parse(text, &read, evidence)?;
                let raw = wrapper.canonical_raw(&read, evidence, "data")?;
                if raw == "null" {
                    return Err(read.decode_error(evidence, DecodeError::InvalidShape));
                }
                let rows: Vec<&RawValue> = serde_json::from_str(raw)
                    .map_err(|_| read.decode_error(evidence, DecodeError::InvalidShape))?;
                if rows.len() > 1000 {
                    return Err(read.decode_error(evidence, DecodeError::InvalidShape));
                }
                let number = |name| -> Result<Option<i64>, Box<Error>> {
                    serde_json::from_str(wrapper.canonical_raw(&read, evidence, name)?)
                        .map_err(|_| read.decode_error(evidence, DecodeError::InvalidShape))
                };
                let page = number("page")?;
                let total_page = number("totalPage")?;
                let total_item = number("totalItem")?;
                let has_more: Option<bool> =
                    serde_json::from_str(wrapper.canonical_raw(&read, evidence, "hasMore")?)
                        .map_err(|_| read.decode_error(evidence, DecodeError::InvalidShape))?;
                if page.is_some_and(|n| n != 1)
                    || total_page
                        .is_some_and(|n| !(0..=1).contains(&n) || n == 0 && !rows.is_empty())
                    || total_item.is_some_and(|n| usize::try_from(n).ok() != Some(rows.len()))
                    || has_more == Some(true)
                {
                    return Err(read.decode_error(evidence, DecodeError::InvalidShape));
                }
                let mut ids = BTreeSet::new();
                for row in rows {
                    let fields = Envelope::parse(row.get(), &read, evidence)?;
                    let id: String = canonical_field(&fields, &read, evidence, "uuid")?;
                    if !PathIds::Strict.allows(&id) || !ids.insert(id) {
                        return Err(read.decode_error(evidence, DecodeError::InvalidShape));
                    }
                }
                Ok(ids.contains(child.id))
            },
        )
        .await
        .map_err(|error| {
            if error
                .api_error()
                .and_then(crate::ApiError::observed_status)
                .is_some_and(|status| status >= 400)
            {
                Box::new(
                    (*error)
                        .with_api_diagnostic(
                            crate::error::SafeText::new("", &[]),
                            crate::error::SafeText::new("decision request failed", &[]),
                        )
                        .with_api_operation(child.operation),
                )
            } else {
                error
            }
        })
    }

    pub(super) async fn check_pool_in_use(
        &self,
        ctx: &RequestContext,
        child: &Child<'_>,
        (sources, target_lock): (
            &SourceSet,
            Option<&crate::wire::product::target_lock::TargetLock>,
        ),
        evidence: &mut Evidence,
    ) -> Result<SourceSet, Box<Error>> {
        let guarded = self
            .read_guard_locked(
                ctx,
                super::super::wire::GuardRead(&LISTENERS),
                &[("LoadBalancerID", child.load_balancer)],
                &[],
                (sources, target_lock),
                evidence,
                |text, evidence| {
                    let wrapper = Envelope::parse(text, &LISTENERS, evidence)?;
                    let raw = wrapper.canonical_raw(&LISTENERS, evidence, "data")?;
                    if raw == "null" {
                        return Err(Box::new(LISTENERS.api(
                            "",
                            "list response had no data",
                            evidence,
                        )));
                    }
                    let rows: Vec<&RawValue> = serde_json::from_str(raw)
                        .map_err(|_| LISTENERS.decode_error(evidence, DecodeError::InvalidShape))?;
                    let mut seen = BTreeSet::new();
                    let mut in_use = false;
                    for row in rows {
                        let fields = Envelope::parse(row.get(), &LISTENERS, evidence)?;
                        let id: String = canonical_field(&fields, &LISTENERS, evidence, "uuid")?;
                        let default: String =
                            canonical_field(&fields, &LISTENERS, evidence, "defaultPoolId")?;
                        if (!evidence.text_reflects(&id) && !PathIds::WithUnderscore.allows(&id))
                            || (!default.is_empty() && !PathIds::WithUnderscore.allows(&default))
                            || !seen.insert(id)
                        {
                            return Err(LISTENERS.decode_error(evidence, DecodeError::InvalidShape));
                        }
                        screen_input(evidence, [default.as_str()])?;
                        in_use |= default == child.id;
                    }
                    Ok(in_use)
                },
            )
            .await?;
        let sources = guarded.sources()?.clone();
        if guarded.into_checked(evidence)? {
            let message = format!(
                "loadbalancer: resource in use: {}: pool is used as a listener's default pool",
                child.operation
            );
            return Err(Box::new(decide_with_sources(
                evidence,
                &sources,
                |decision| resource_in_use(decision, local(ErrorClass::Api, &message, evidence)),
            )?));
        }
        Ok(sources)
    }

    pub(super) async fn read_progress(
        &self,
        ctx: &RequestContext,
        read: &Read,
        ids: &[(&str, &str)],
        id: &str,
        (sources, target_lock): (
            &SourceSet,
            Option<&crate::wire::product::target_lock::TargetLock>,
        ),
        evidence: &mut Evidence,
    ) -> Result<Guarded<String>, Box<Error>> {
        macro_rules! read_typed {
            ($wire:ty, $shape:expr, $unwrap:expr) => {{
                let row = self
                    .read_guard_locked(
                        ctx,
                        super::super::wire::GuardRead(read),
                        ids,
                        &[],
                        (sources, target_lock),
                        evidence,
                        |text, evidence| {
                            let wrapper = Envelope::parse(text, read, evidence)?;
                            let data = wrapper.canonical_raw(read, evidence, "data")?;
                            let wire: $wire = guard::parse(read, data, &$shape, evidence)?;
                            let row = ($unwrap)(wire);
                            if row.uuid != id || row.progress_status.is_empty() {
                                return Err(read.decode_error(evidence, DecodeError::InvalidShape));
                            }
                            screen_input(
                                evidence,
                                [row.uuid.as_str(), row.progress_status.as_str()],
                            )?;
                            Ok(guard::ProgressState {
                                uuid: row.uuid,
                                progress_status: row.progress_status,
                            })
                        },
                    )
                    .await?;
                row.try_map(evidence, |row| Ok(row.progress_status))
            }};
        }
        match read.id {
            "loadbalancer.GetPool" => read_typed!(Pool, POOL, |row: Pool| row),
            "loadbalancer.GetListener" => read_typed!(Listener, LISTENER, |row: Listener| row),
            "loadbalancer.GetPolicy" => read_typed!(Policy, POLICY, |row: Policy| row),
            _ => read_typed!(
                ZonedLoadBalancer,
                guard::LOAD_BALANCER,
                |row: ZonedLoadBalancer| row.0
            ),
        }
    }
}

impl Client {
    pub(super) async fn confirm_listed_step(
        &self,
        wait: &RequestContext,
        child: &Child<'_>,
        evidence: &mut Evidence,
        gate: &SourceSet,
        continuation: &mut SourceSet,
        target_lock: Option<&crate::wire::product::target_lock::TargetLock>,
    ) -> Result<bool, Box<Error>> {
        let lb_ids = [("LoadBalancerID", child.load_balancer)];
        let list = if child.kind == "listener" {
            (
                "loadbalancer.ListListeners",
                "v2/{}/loadBalancers/{}/listeners",
            )
        } else {
            ("loadbalancer.ListPools", "v2/{}/loadBalancers/{}/pools")
        };
        if let Some(lock) = target_lock {
            *continuation = crate::wire::product::target_lock::verify_route_after(
                &self.session,
                wait,
                lock,
                evidence,
                (list.0, Method::GET, list.1),
                continuation,
            )
            .await
            .map_err(|error| child.unconfirmed(evidence, *error))?;
        }
        let listed = self
            .child_listed(wait, child, (&*continuation, target_lock), evidence)
            .await
            .map_err(|error| child.unconfirmed(evidence, *error))?;
        let mut sources = gate.clone();
        if let Some(lock) = target_lock {
            sources.extend(
                &lock
                    .sources()
                    .map_err(|error| child.unconfirmed(evidence, *error))?,
            );
        }
        sources.extend(
            listed
                .sources()
                .map_err(|error| child.unconfirmed(evidence, *error))?,
        );
        let present = listed
            .into_checked(evidence)
            .map_err(|error| child.unconfirmed(evidence, *error))?;
        let (read, ids, id) = if present {
            (&child.read, child.ids, child.id)
        } else {
            (&LOAD_BALANCER, &lb_ids[..], child.load_balancer)
        };
        if let Some(lock) = target_lock {
            sources = crate::wire::product::target_lock::verify_route_after(
                &self.session,
                wait,
                lock,
                evidence,
                (read.id, Method::GET, read.route),
                &sources,
            )
            .await
            .map_err(|error| child.unconfirmed(evidence, *error))?;
        }
        let state = self
            .read_progress(wait, read, ids, id, (&sources, target_lock), evidence)
            .await
            .map_err(|error| child.unconfirmed(evidence, *error))?;
        sources.extend(
            state
                .sources()
                .map_err(|error| child.unconfirmed(evidence, *error))?,
        );
        let status = state
            .into_checked(evidence)
            .map_err(|error| child.unconfirmed(evidence, *error))?;
        decide_with_sources(evidence, &sources, |_| ())
            .map_err(|error| child.unconfirmed(evidence, *error))?;
        if !valid_progress(&status) {
            return Err(
                child.unconfirmed(evidence, operation::unsafe_guard_response(child.operation))
            );
        }
        if status == "ERROR" {
            return Err(if present {
                child.failed(child.kind, child.id, evidence)
            } else {
                child.failed("load balancer", child.load_balancer, evidence)
            });
        }
        *continuation = sources;
        Ok(!present && status == "CREATED")
    }
}

impl Child<'_> {
    pub(super) fn in_use_refusal(&self, error: Error, evidence: &Evidence) -> Error {
        let Some(PoolInUseRefusal(_private_message)) = error.detail::<PoolInUseRefusal>() else {
            return error;
        };
        let sources = match error.receipt_detail::<PoolInUseSource>() {
            Ok(Some(PoolInUseSource(sources))) => sources.clone(),
            Ok(None) => return error,
            Err(crate::error::terminal::Refused) => return error.into_terminal(),
        };
        let id = safe_text(self.id, evidence);
        let reason = error
            .api_error()
            .map_or_else(String::new, |api| format!(": {}", api.go_text()));
        let message = format!(
            "loadbalancer: resource in use: {}: {} {id}{reason}",
            self.operation, self.kind
        );
        decide_with_sources(evidence, &sources, |decision| {
            resource_in_use(
                decision,
                local(ErrorClass::Api, &message, evidence).with_cause(error),
            )
        })
        .unwrap_or_else(|error| *error)
    }

    pub(super) fn failed(&self, kind: &str, id: &str, evidence: &Evidence) -> Box<Error> {
        let id = safe_text(id, evidence);
        let message = format!(
            "vngcloud: write failed: {}: {kind} {id} is ERROR",
            self.operation
        );
        Box::new(local(ErrorClass::Failed, &message, evidence))
    }

    pub(super) fn unconfirmed(&self, evidence: &Evidence, cause: Error) -> Box<Error> {
        let id = safe_text(self.id, evidence);
        let reason = match cause.api_error() {
            Some(api) if cause.detail::<DecodeError>().is_some() && !api.message().is_empty() => {
                api.message().to_owned()
            }
            Some(api) => api.go_text(),
            None => "confirmation read failed".into(),
        };
        let message = format!(
            "vngcloud: write outcome not confirmed: {}: {} {id}: {reason}",
            self.operation, self.kind
        );
        Box::new(local(ErrorClass::NotSettled, &message, evidence).with_cause(cause))
    }
}

#[cfg(test)]
mod refusal_tests {
    use super::*;

    #[test]
    fn in_use_refusal_retains_terminal_original() {
        let child = Child {
            operation: "loadbalancer.DeletePool",
            kind: "pool",
            read: Read {
                id: "loadbalancer.GetPool",
                route: "v2/{}/pools/{}",
            },
            ids: &[],
            load_balancer: "lb-1",
            id: "pool-1",
        };
        let error = Error::from_api(crate::ApiError::without_fallback(
            "loadbalancer.DeletePool",
            Some(409),
            crate::error::SafeText::new("Conflict", &[]),
            crate::error::SafeText::new("withheld", &[]),
            false,
        ))
        .with_outer_detail(PoolInUseRefusal(crate::error::SafeText::new(
            "pool in use",
            &[],
        )))
        .with_cause(operation::unsafe_guard_response("loadbalancer.DeletePool"));
        let result = child.in_use_refusal(error, &Evidence::new());
        assert_eq!(result.class(), ErrorClass::Api);
        assert_eq!(result.api_error().unwrap().code(), "Conflict");
        assert!(result.receipt_refused());
    }
}
