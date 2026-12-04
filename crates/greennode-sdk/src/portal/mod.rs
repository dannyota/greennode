//! Read account information from the GreenNode portal.

mod envelope;
mod go_value;
mod project_reads;
pub use project_reads::*;
#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use http::{Method, StatusCode};
use serde::Serialize;
use serde_json::Value;

use crate::config::Session;
use crate::wire::product::{
    evidence::Evidence,
    guard::SourceSet,
    operation::{self, Operation},
    options::Options,
    redirect::{Classification, Retry},
    retry,
};
use crate::{Config, Error, ErrorClass, Failure, RequestContext, WriteDispatch};
use envelope::{Envelope, withheld};

/// Client for portal operations.
#[derive(Clone)]
pub struct Client {
    session: Arc<Session>,
}

/// Selects the current portal user without filters.
#[derive(Clone, Default)]
pub struct GetUserInfoInput {}

crate::error::debug_record!(GetUserInfoInput {});

/// Information about the current portal user.
#[derive(Clone, PartialEq, Serialize)]
pub struct GetUserInfoOutput {
    /// Account data with the keys returned by the API.
    #[serde(rename = "UserInfo")]
    pub user_info: UserInfo,
}

crate::wire::product::output::public_fields!(GetUserInfoOutput { user_info });

/// Portal user details, including account data and API-defined fields.
#[derive(Clone, Default, PartialEq)]
pub struct UserInfo {
    /// Account fields keyed by their API names.
    pub fields: BTreeMap<String, Value>,
}

crate::wire::product::output::public_fields!(custom_debug UserInfo { fields });

impl Serialize for UserInfo {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        let mut map = serializer.serialize_map(Some(self.fields.len()))?;
        for (key, value) in &self.fields {
            if sensitive(key) {
                map.serialize_entry(key, "<redacted>")?;
            } else {
                map.serialize_entry(key, &crate::model::sorted_value::sorted(&redacted(value)))?;
            }
        }
        map.end()
    }
}

fn sensitive(key: &str) -> bool {
    let matches = |key: &str| {
        key == "auth"
            || key == "auths"
            || [
                "password",
                "passwd",
                "passphrase",
                "secret",
                "token",
                "credential",
                "privatekey",
                "apikey",
                "authorization",
                "accesskey",
                "dockerconfig",
            ]
            .iter()
            .any(|part| key.contains(part))
    };
    let (full, folded) = crate::go_text::credential_key_forms(key.as_bytes());
    matches(&full) || matches(&folded)
}

fn redacted(value: &Value) -> Value {
    match value {
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(key, value)| {
                    (
                        key.clone(),
                        if sensitive(key) {
                            Value::String("<redacted>".into())
                        } else {
                            redacted(value)
                        },
                    )
                })
                .collect(),
        ),
        Value::Array(values) => Value::Array(values.iter().map(redacted).collect()),
        value => value.clone(),
    }
}

crate::error::debug_record!(UserInfo => |self, f| {
    f.write_str("UserInfo([REDACTED])")
});

#[expect(
    clippy::result_large_err,
    reason = "The public API returns Failure by value"
)]
impl Client {
    /// Shares the configuration's authentication and connections without performing I/O.
    pub fn new(config: &Config) -> Self {
        Self {
            session: Arc::clone(config.session()),
        }
    }

    /// Reads the current user's account information from the portal endpoint.
    pub async fn get_user_info(
        &self,
        ctx: &RequestContext,
        _input: GetUserInfoInput,
    ) -> Result<GetUserInfoOutput, Failure<GetUserInfoOutput>> {
        crate::wire::product::exit::finish!("portal.GetUserInfo", async {
            #[cfg(any(test, feature = "test-support"))]
            self.session.record_origin_input(&(), Some(&()));
            self.user_info_with_evidence(ctx, &mut Evidence::new())
                .await
        })
    }

    async fn user_info_with_evidence(
        &self,
        ctx: &RequestContext,
        evidence: &mut Evidence,
    ) -> Result<GetUserInfoOutput, Failure<GetUserInfoOutput>> {
        let failure = |error| Failure::new(error, None, WriteDispatch::NotAWrite);
        let session = &self.session;
        let base = session
            .endpoints()
            .portal
            .as_ref()
            .ok_or_else(|| failure(Error::new(ErrorClass::InvalidConfig)))?;
        let operation = user_info_operation();
        let deadline = session.clock().monotonic_now() + Duration::from_secs(30);
        let ctx = ctx.child_with_deadline(deadline);
        let mut jitter = || session.retry_jitter();
        let runtime = session
            .runtime(&ctx, &mut jitter)
            .map_err(|error| failure(*error))?;
        let empty = SourceSet::default();
        let options = Options::with_sources(&empty);
        operation::execute_with_evidence::<Envelope>(
            runtime,
            base,
            &operation,
            &options,
            &[],
            &[],
            session.bearer_source(),
            bytes::Bytes::new(),
            evidence,
        )
        .await
        .map(|(_, envelope)| GetUserInfoOutput {
            user_info: envelope.0,
        })
        .map_err(|error| failure(withheld(&operation, error.into_parts().0)))
    }
}

fn user_info_operation() -> Operation {
    Operation {
        id: "portal.GetUserInfo",
        template: "v1/users/info",
        method: Method::GET,
        class: Classification::Read,
        retry: Retry::Repeatable,
        success: &[StatusCode::OK],
        cap: 8 << 20,
        allow_recovery: true,
        allow_empty: false,
        no_output: false,
        keep_status: false,
        raw_body: false,
        overflow_overrides_status: false,
        sensitive: true,
        reflection: crate::wire::product::operation::Reflection::Refuse,
        no_redirect: true,
        report_redirect: true,
        retry_config: retry::Config::default(),
    }
}
