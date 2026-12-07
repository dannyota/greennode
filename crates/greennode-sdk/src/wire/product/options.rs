use crate::{Clock, RequestContext, Secret};
use std::time::Duration;
use tokio::{sync::Mutex, time::Instant};

#[derive(Clone, Copy, Debug)]
pub(crate) enum PasswordSlot<'a> {
    DatabaseUser(&'a Secret),
    IamUser(&'a Secret),
}

#[derive(Debug)]
pub(crate) struct Pacing {
    interval: Duration,
    last: Mutex<Option<Instant>>,
}

impl Pacing {
    pub(crate) fn new(interval: Duration) -> Self {
        Self {
            interval,
            last: Mutex::new(None),
        }
    }

    pub(super) async fn before_send(
        &self,
        ctx: &RequestContext,
        clock: &dyn Clock,
    ) -> Result<(), crate::ContextEnd> {
        let mut last = self.last.lock().await;
        if let Some(previous) = *last {
            let pause = ctx.child_with_deadline(previous + self.interval);
            let _ = pause.wait(clock).await;
        }
        if let Some(end) = ctx.check(clock) {
            return Err(end);
        }
        *last = Some(clock.monotonic_now());
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum PathIds {
    #[default]
    Strict,
    WithUnderscore,
}

impl PathIds {
    pub(crate) fn allows(self, id: &str) -> bool {
        !id.is_empty()
            && id.bytes().all(|byte| {
                byte.is_ascii_alphanumeric()
                    || byte == b'-'
                    || (byte == b'_' && self == Self::WithUnderscore)
            })
    }
}

pub(crate) fn allows_bucket(name: &str) -> bool {
    name.len() <= 255
        && name
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
}

pub(crate) type AttemptCheckFn<'a> =
    &'a (dyn Fn(&super::evidence::SentCredentials) -> Option<Box<crate::Error>> + Sync);

#[derive(Clone, Copy)]
pub(crate) struct AttemptCheck<'a>(pub(crate) AttemptCheckFn<'a>);

impl std::fmt::Debug for AttemptCheck<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("AttemptCheck")
    }
}

pub(crate) type DispatchObserver<'a> =
    &'a (dyn Fn(&super::evidence::SentCredentials, Option<http::StatusCode>) + Sync);

#[derive(Clone, Copy)]
pub(crate) struct DispatchObservation<'a>(pub(crate) DispatchObserver<'a>);

impl std::fmt::Debug for DispatchObservation<'_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("DispatchObservation")
    }
}

#[derive(Clone, Copy, Debug)]
enum FailureStatuses {
    Set(&'static [http::StatusCode]),
    Range(http::StatusCode, http::StatusCode),
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct FailureRule {
    statuses: FailureStatuses,
    no_response: bool,
    preserve_response_error: bool,
    transport_screening: bool,
}

impl FailureRule {
    pub(crate) fn statuses(
        statuses: &'static [http::StatusCode],
        no_response: bool,
    ) -> Option<Self> {
        statuses
            .iter()
            .all(|status| status.is_client_error() || status.is_server_error())
            .then_some(Self {
                statuses: FailureStatuses::Set(statuses),
                no_response,
                preserve_response_error: false,
                transport_screening: false,
            })
    }

    pub(crate) fn range(
        first: http::StatusCode,
        last: http::StatusCode,
        no_response: bool,
    ) -> Option<Self> {
        (first.as_u16() >= 400 && last.as_u16() <= 599 && first <= last).then_some(Self {
            statuses: FailureStatuses::Range(first, last),
            no_response,
            preserve_response_error: false,
            transport_screening: false,
        })
    }

    pub(crate) fn preserve_response_error(mut self) -> Self {
        self.preserve_response_error = true;
        self
    }

    pub(super) fn preserves_response_error(self) -> bool {
        self.preserve_response_error
    }

    pub(crate) fn transport_screening(mut self) -> Self {
        self.transport_screening = true;
        self
    }

    pub(super) fn screens_transport_only(self) -> bool {
        self.transport_screening
    }

    pub(crate) fn permits(self, status: http::StatusCode) -> bool {
        match self.statuses {
            FailureStatuses::Set(statuses) => statuses.contains(&status),
            FailureStatuses::Range(first, last) => (first..=last).contains(&status),
        }
    }

    pub(crate) fn permits_no_response(self) -> bool {
        self.no_response
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Options<'a> {
    pub(crate) path_ids: PathIds,
    pub(crate) storage_bucket_segment: Option<usize>,
    pub(crate) identifier_query_keys: &'a [&'a str],
    pub(crate) identifier_values: &'a [&'a str],
    pub(crate) identifier_paths: &'a [super::request_roles::IdentifierPath],
    pub(crate) pacing: Option<&'a Pacing>,
    pub(crate) project_discovery: bool,
    pub(crate) catalogue_stream: bool,
    pub(crate) keep_catalogue_receipt: bool,
    pub(crate) response_guard: Option<super::sender::ResponseGuard>,
    pub(crate) password_slot: Option<PasswordSlot<'a>>,
    pub(crate) headers: &'a [(&'static str, &'a str)],
    pub(crate) attempt_check: Option<AttemptCheck<'a>>,
    pub(crate) sources: &'a super::guard::SourceSet,
    pub(crate) target_lock: Option<&'a super::target_lock::TargetLock>,
    pub(crate) decision: Option<&'a super::decision::Pass>,
    pub(crate) terminal_redirect: bool,
    pub(crate) subordinate_write: bool,
    pub(crate) dispatch_observer: Option<DispatchObservation<'a>>,
    pub(crate) receipt_policy: super::guard::ReceiptPolicy,
    pub(crate) receipt_class: super::guard::ReceiptClass,
    pub(crate) failure_rule: Option<FailureRule>,
}

impl<'a> Options<'a> {
    pub(crate) const fn with_sources(sources: &'a super::guard::SourceSet) -> Self {
        Self {
            path_ids: PathIds::Strict,
            storage_bucket_segment: None,
            identifier_query_keys: &[],
            identifier_values: &[],
            identifier_paths: &[],
            pacing: None,
            project_discovery: false,
            catalogue_stream: false,
            keep_catalogue_receipt: false,
            response_guard: None,
            password_slot: None,
            headers: &[],
            attempt_check: None,
            sources,
            target_lock: None,
            decision: None,
            terminal_redirect: false,
            subordinate_write: false,
            dispatch_observer: None,
            receipt_policy: super::guard::ReceiptPolicy::All,
            receipt_class: super::guard::ReceiptClass::Ordinary,
            failure_rule: None,
        }
    }

    pub(crate) fn apply_headers(&self, headers: &mut http::HeaderMap) -> Result<(), ()> {
        for (name, value) in self.headers {
            let valid = match *name {
                "portal-user-id" => {
                    !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit())
                }
                "user-type" => PathIds::WithUnderscore.allows(value),
                "region" | "region_id" => PathIds::Strict.allows(value),
                _ => false,
            };
            if value.len() > 128 || !valid {
                return Err(());
            }
            let name = http::HeaderName::from_bytes(name.as_bytes()).map_err(|_| ())?;
            let value = http::HeaderValue::from_str(value).map_err(|_| ())?;
            if headers.contains_key(&name) {
                return Err(());
            }
            headers.insert(name, value);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::Options;
    use crate::wire::product::guard::SourceSet;

    #[test]
    fn failure_rules_admit_only_declared_error_statuses() {
        use super::FailureRule;
        use http::StatusCode;

        let set = FailureRule::statuses(&[StatusCode::FORBIDDEN], true).unwrap();
        assert!(set.permits(StatusCode::FORBIDDEN));
        assert!(!set.permits(StatusCode::NOT_FOUND));
        assert!(set.permits_no_response());
        let range = FailureRule::range(
            StatusCode::BAD_REQUEST,
            StatusCode::INTERNAL_SERVER_ERROR,
            false,
        )
        .unwrap();
        assert!(range.permits(StatusCode::NOT_FOUND));
        assert!(!range.permits(StatusCode::SERVICE_UNAVAILABLE));
        assert!(!range.permits_no_response());
        assert!(FailureRule::statuses(&[StatusCode::OK], false).is_none());
        assert!(FailureRule::statuses(&[StatusCode::FOUND], false).is_none());
        assert!(FailureRule::range(StatusCode::FOUND, StatusCode::BAD_REQUEST, false).is_none());
        assert!(
            FailureRule::range(
                StatusCode::INTERNAL_SERVER_ERROR,
                StatusCode::BAD_REQUEST,
                false
            )
            .is_none()
        );
    }

    #[test]
    fn portal_user_id_requires_ascii_digits() {
        let mut headers = http::HeaderMap::new();
        let empty = SourceSet::default();
        for rejected in ["", "-7", "7a", " 7", "７"] {
            let options = Options {
                headers: &[("portal-user-id", rejected)],
                ..Options::with_sources(&empty)
            };
            assert!(options.apply_headers(&mut headers).is_err());
            assert!(headers.is_empty());
        }
        let options = Options {
            headers: &[("portal-user-id", "123")],
            ..Options::with_sources(&empty)
        };
        assert!(options.apply_headers(&mut headers).is_ok());
        assert_eq!(headers["portal-user-id"], "123");
    }
}
