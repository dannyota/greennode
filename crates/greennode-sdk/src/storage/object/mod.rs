use std::{sync::Arc, time::Duration};

use crate::{Clock, Error, ErrorClass, RecoveryAdvice, Secret, SystemClock, wire::s3::Sender};

mod body;
mod error;
mod list;
mod models;
mod reads;
mod writes;

pub use body::ObjectBody;
pub use error::{ObjectExists, ObjectOutputWithheld, ObjectUnconfirmed};
pub use models::*;
mod metadata;
mod xml;

/// Explicit signing credentials for the regional S3 API.
#[derive(Clone)]
pub struct ObjectCredentials {
    /// S3 access key ID.
    pub access_key_id: Secret,
    /// S3 secret access key.
    pub secret_access_key: Secret,
}

crate::error::debug_record!(ObjectCredentials unit);

/// Configuration for an S3 object client.
#[derive(Clone)]
pub struct ObjectConfig {
    /// Regional S3 endpoint name, either `HCM04` or `HAN02`.
    pub region: String,
    /// Credentials used for SigV4 signing.
    pub credentials: ObjectCredentials,
    /// Operation timeout. Zero uses five minutes. The maximum is one hour.
    pub timeout: Duration,
    /// Optional wall and monotonic clock override.
    pub clock: Option<Arc<dyn Clock>>,
}

crate::error::debug_record!(ObjectConfig unit);

/// A client for native S3 requests to one vStorage region.
#[derive(Clone)]
pub struct ObjectClient {
    sender: Sender,
}

crate::error::debug_record!(ObjectClient => |self, f| {
    let text = "ObjectClient";
    if self.sender.configured_reflects(text) { Ok(()) } else { f.write_str(text) }
});

#[expect(
    clippy::result_large_err,
    reason = "Errors retain typed SDK diagnostics"
)]
impl ObjectClient {
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn loopback(
        config: ObjectConfig,
        fixture: &crate::wire::s3::Fixture,
    ) -> Result<Self, Error> {
        Self::build(config, |region, access, secret, timeout, clock| {
            Sender::loopback_region(fixture, region, access, secret, timeout, clock)
        })
    }

    /// Validates the supplied configuration and builds a regional S3 client without sending a request.
    pub fn new(config: ObjectConfig) -> Result<Self, Error> {
        Self::build(config, Sender::new)
    }

    fn build(
        config: ObjectConfig,
        sender: impl FnOnce(
            &'static str,
            Secret,
            Secret,
            Duration,
            Arc<dyn Clock>,
        ) -> Result<Sender, Error>,
    ) -> Result<Self, Error> {
        let credentials = config.credentials.clone();
        let reflects = |text: &str| {
            crate::wire::s3::reflect_configured(
                &credentials.access_key_id,
                &credentials.secret_access_key,
                text,
            )
        };
        Self::build_validated(config, sender).map_err(|error| error.screen_public(&reflects))
    }

    fn build_validated(
        config: ObjectConfig,
        sender: impl FnOnce(
            &'static str,
            Secret,
            Secret,
            Duration,
            Arc<dyn Clock>,
        ) -> Result<Sender, Error>,
    ) -> Result<Self, Error> {
        let ObjectConfig {
            region,
            credentials,
            timeout,
            clock,
        } = config;
        let invalid = |message| {
            Error::new(ErrorClass::InvalidConfig).with_detail(RecoveryAdvice::new(message))
        };
        let values = [
            credentials.access_key_id.expose_secret(),
            credentials.secret_access_key.expose_secret(),
        ];
        if values.iter().any(|value| value.is_empty()) {
            return Err(Error::new(ErrorClass::NoCredentials)
                .with_detail(RecoveryAdvice::new("S3 access ID and secret are required")));
        }
        if values
            .iter()
            .any(|value| value.bytes().any(|byte| byte.is_ascii_control()))
        {
            return Err(invalid("S3 credentials contain control bytes"));
        }
        let region = match region.as_str() {
            "HCM04" => "HCM04",
            "HAN02" => "HAN02",
            _ => return Err(invalid("S3 region must be HCM04 or HAN02")),
        };
        if timeout > Duration::from_secs(3600) {
            return Err(invalid(
                "S3 timeout must be zero or positive and at most one hour",
            ));
        }
        let timeout = if timeout.is_zero() {
            Duration::from_secs(300)
        } else {
            timeout
        };
        let sender = sender(
            region,
            credentials.access_key_id,
            credentials.secret_access_key,
            timeout,
            clock.unwrap_or_else(|| Arc::new(SystemClock)),
        )?;
        Ok(Self { sender })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn object_configuration_is_explicit_and_redacts_credentials() {
        let access = "toy-object-cfg-access";
        let secret = "toy-object-cfg-secret";
        let valid = ObjectConfig {
            region: "HAN02".into(),
            credentials: ObjectCredentials {
                access_key_id: Secret::new(access),
                secret_access_key: Secret::new(secret),
            },
            timeout: Duration::ZERO,
            clock: None,
        };
        let configuration = format!("{valid:#?} {:#?}", valid.credentials);
        assert!(
            ![access, secret]
                .iter()
                .any(|canary| configuration.contains(canary))
        );
        let error = ObjectClient::new(valid.clone()).unwrap_err();
        assert_eq!(
            error
                .detail::<RecoveryAdvice>()
                .map(RecoveryAdvice::message),
            Some("S3 test builds require a loopback TLS fixture")
        );
        let server = crate::wire::test_server::Server::start(vec![]);
        assert!(
            ObjectClient::loopback(valid.clone(), &crate::wire::s3::Fixture::new(&server)).is_ok()
        );
        assert_eq!(server.connections(), 0);
        let invalid_region = ObjectConfig {
            region: "han02".into(),
            ..valid.clone()
        };
        let invalid_timeout = ObjectConfig {
            timeout: Duration::from_secs(3601),
            ..valid.clone()
        };
        for invalid in [invalid_region, invalid_timeout] {
            assert!(
                ObjectClient::new(invalid)
                    .is_err_and(|error| error.has_identity(ErrorClass::InvalidConfig))
            );
        }
        let invalid_pair = ObjectConfig {
            credentials: ObjectCredentials {
                access_key_id: Secret::new(""),
                secret_access_key: Secret::new(secret),
            },
            ..valid
        };
        assert!(
            ObjectClient::new(invalid_pair)
                .is_err_and(|error| error.has_identity(ErrorClass::NoCredentials))
        );
    }
}

#[cfg(test)]
mod operation_tests;
