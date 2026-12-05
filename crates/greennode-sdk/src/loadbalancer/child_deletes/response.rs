use super::*;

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
