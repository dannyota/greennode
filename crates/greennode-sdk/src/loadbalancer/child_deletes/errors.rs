use super::*;

impl Child<'_> {
    pub(super) fn in_use_refusal(&self, error: Error, evidence: &Evidence) -> Error {
        let Some(PoolInUseRefusal(_private_message)) = error
            .detail::<PoolInUseRefusal>()
            .filter(|_| self.kind == "pool")
        else {
            return error;
        };
        let Some(PoolInUseSource(sources)) = error.receipt_detail::<PoolInUseSource>().cloned()
        else {
            return error;
        };
        let id = safe_text(self.id, evidence);
        let reason = error
            .api_error()
            .map_or_else(String::new, |api| format!(": {}", api.go_text()));
        let message = format!(
            "loadbalancer: resource in use: {}: pool {id}{reason}",
            self.operation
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
