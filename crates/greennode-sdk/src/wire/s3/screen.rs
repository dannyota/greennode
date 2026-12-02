use std::future::Future;

use serde::Serialize;

use crate::{
    Error, ErrorClass, Failure, Secret, WriteDispatch,
    wire::product::{evidence::SentCredentials, exit, output::PublicOutput, response::BodyMatcher},
};

use super::Sender;

tokio::task_local! { static ACTIVE: (); }

pub(crate) async fn cli_scope<T>(future: impl Future<Output = T>) -> T {
    exit::isolated_scope(ACTIVE.scope((), future)).await
}

pub(super) fn scoped() -> bool {
    ACTIVE.try_with(|_| ()).is_ok()
}

pub(super) fn admit(values: &SentCredentials) -> bool {
    if !scoped() {
        return true;
    }
    if !exit::admit_registered(values, false) {
        exit::observe_refused(values);
        return false;
    }
    exit::observe_sent(values);
    true
}

impl Sender {
    pub(crate) fn configured_reflects(&self, text: &str) -> bool {
        reflect_configured(&self.access_key, &self.secret_key, text)
    }

    pub(super) fn credentials(&self) -> SentCredentials {
        let mut credentials = SentCredentials::default();
        credentials.record(&self.access_key);
        credentials.record(&self.secret_key);
        credentials
    }
}

pub(crate) fn reflect_configured(access: &Secret, secret: &Secret, text: &str) -> bool {
    if text.is_empty() {
        return false;
    }
    if [access, secret]
        .iter()
        .any(|value| !value.expose_secret().is_empty() && text.contains(value.expose_secret()))
    {
        return true;
    }
    let mut values = SentCredentials::isolated();
    values.record(access);
    values.record(secret);
    BodyMatcher::new(&values, text.len()).reflects(text.as_bytes(), false)
}

#[expect(
    clippy::result_large_err,
    reason = "Retains typed S3 diagnostics and dispatch"
)]
pub(crate) async fn finish<T: Serialize + PublicOutput>(
    operation: &'static str,
    sender: &Sender,
    dispatch: WriteDispatch,
    work: impl Future<Output = Result<T, Failure<T>>>,
) -> Result<T, Failure<T>> {
    let run = async {
        let result = async {
            if !admit(&sender.credentials()) {
                return Err(Failure::new(
                    Error::new(ErrorClass::InvalidInput),
                    None,
                    dispatch,
                ));
            }
            work.await.map_err(|failure| {
                failure.screen_exit(
                    |error| error.screen_public(&|value| sender.configured_reflects(value)),
                    |_| false,
                    |_| false,
                    |value| sender.configured_reflects(value),
                )
            })
        };
        exit::verify_with_completed_error(operation, result, Error::completed_output_withheld)
            .await
            .map_err(|failure| *failure)
    };
    if scoped() {
        run.await
    } else {
        cli_scope(run).await
    }
}
