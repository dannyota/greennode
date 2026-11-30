use http::StatusCode;
use zeroize::Zeroizing;

use crate::error::SafeText;
use crate::wire::s3::{ReadFailure, Reply};
use crate::{ApiError, Error, ErrorClass};

use super::{ObjectClient, xml};

const ERROR_BYTES: usize = 64 * 1024;

#[allow(
    dead_code,
    reason = "Native object operations will classify signed replies here"
)]
impl ObjectClient {
    pub(super) async fn response_error(&self, operation: &'static str, reply: &mut Reply) -> Error {
        let status = reply.observed_status();
        let (code, cause) = match reply.read(ERROR_BYTES).await {
            Ok(raw) => {
                let raw = Zeroizing::new(raw);
                (xml::error_code(&raw).unwrap_or("S3Error"), None)
            }
            Err(ReadFailure::Context(end)) => ("S3Error", Some(Error::from(end))),
            Err(ReadFailure::Network | ReadFailure::TooLarge | ReadFailure::Closed) => {
                ("S3Error", None)
            }
        };
        let reflects = |value: &str| self.sender.reflects(value, Some(&reply.signature));
        let message = match ApiError::fallback_code(Some(status.as_u16())) {
            "Unauthorized" => "object authentication failed",
            "Forbidden" => "object permission denied",
            "NotFound" => "object bucket or key not found",
            "Throttled" => "object request rate limited",
            _ => "object request failed",
        };
        let code = if reflects(code) { "S3Error" } else { code };
        let api = ApiError::without_fallback(
            operation,
            Some(status.as_u16()),
            SafeText::screened(code, reflects),
            SafeText::screened(message, reflects),
            status == StatusCode::TOO_MANY_REQUESTS,
        );
        let class = api.http_class().unwrap_or(ErrorClass::Api);
        let error = Error::from_api(api)
            .with_http_identity(class)
            .with_service_display();
        let error = match cause {
            Some(cause) => cause.with_cause(error),
            None => error,
        };
        error.screen_public(&reflects)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        RequestContext, Secret, TestClock,
        wire::{
            s3::{Payload, Request, Sender},
            test_server::{Response, Server},
        },
    };
    use std::{sync::Arc, time::Duration};

    #[tokio::test]
    async fn s3_error_diagnostics_keep_only_known_codes_and_never_echo_credentials() {
        let access = "toy-object-access";
        let secret = "toy-object-secret";
        let body =
            format!("<Error><Code>AccessDenied</Code><Message>{access} {secret}</Message></Error>");
        let server = Server::start(vec![Response::Http {
            status: "403 Forbidden".into(),
            headers: vec![("Content-Length".into(), body.len().to_string())],
            body: body.into_bytes(),
        }]);
        let client = ObjectClient {
            sender: Sender::loopback(
                &server,
                Secret::new(access),
                Secret::new(secret),
                Duration::from_secs(300),
                Arc::new(TestClock::new(time::OffsetDateTime::UNIX_EPOCH)),
            )
            .unwrap(),
        };
        let (ctx, _) = RequestContext::new();
        let mut reply = client
            .sender
            .send(
                &ctx,
                Request {
                    method: http::Method::GET,
                    path: "/bucket/key",
                    query: &[],
                    headers: http::HeaderMap::new(),
                    payload: Payload::Empty,
                },
            )
            .await
            .unwrap();
        let error = client.response_error("storage.GetObject", &mut reply).await;
        assert!(error.has_identity(ErrorClass::PermissionDenied));
        assert_eq!(error.api_error().map(ApiError::code), Some("AccessDenied"));
        let output = format!("{error} {error:?} {error:#?}");
        assert!(
            ![access, secret, reply.signature.expose_secret()]
                .iter()
                .any(|canary| output.contains(canary))
        );
    }
}
