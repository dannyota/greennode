use http::StatusCode;
use zeroize::Zeroizing;

use crate::error::SafeText;
use crate::wire::s3::{ReadFailure, Reply};
use crate::{ApiError, Error, ErrorClass};

use super::{ObjectClient, xml};

const ERROR_BYTES: usize = 64 * 1024;

use crate::wire::s3::SendFailure;
use crate::{ContextEnd, Failure, RecoveryAdvice, WriteDispatch};

/// A create-only upload was refused because the destination already exists.
pub struct ObjectExists;

crate::error::debug_record!(ObjectExists unit);

/// An accepted object operation whose output was withheld by credential screening.
///
/// A mutation with this detail completed. For GET, only the response headers
/// were accepted, and the download body was closed without being returned.
pub struct ObjectOutputWithheld;

crate::error::debug_record!(ObjectOutputWithheld unit);

/// A mutation may have reached the object store without confirmed acceptance.
#[derive(Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ObjectUnconfirmed {
    /// Inspect the destination before repeating the copy.
    Copy,
    /// Inspect the current key and version history before repeating the deletion.
    Delete,
    /// Download and compare before repeating the upload.
    Put,
}

crate::error::debug_record!(ObjectUnconfirmed; Copy, Delete, Put);

impl ObjectUnconfirmed {
    fn operation(self) -> &'static str {
        match self {
            Self::Copy => "storage.CopyObject",
            Self::Delete => "storage.DeleteObject",
            Self::Put => "storage.PutObject",
        }
    }

    fn advice(self) -> &'static str {
        match self {
            Self::Copy => {
                "storage: object copy is unconfirmed; inspect the destination before deciding whether to repeat the copy"
            }
            Self::Delete => {
                "storage: object delete is unconfirmed; inspect the current key and version history before deciding whether to delete again"
            }
            Self::Put => {
                "storage: object write is unconfirmed; download and compare before retrying"
            }
        }
    }

    pub(super) fn rejected<T>(self, failure: SendFailure) -> Failure<T> {
        let error = if failure.dispatch == WriteDispatch::MayHaveBeenSent {
            self.unconfirmed(failure.error)
        } else {
            failure.error
        };
        Failure::new(error, None, failure.dispatch)
    }

    pub(super) fn unconfirmed(self, error: Error) -> Error {
        let text = format!("{}: {error}", self.advice());
        error
            .without_retryable_api()
            .with_outer_detail(self)
            .with_joined_service_display(text)
    }

    pub(super) async fn response_failure<T>(
        self,
        client: &ObjectClient,
        reply: &mut Reply,
        create_only: bool,
    ) -> Failure<T> {
        let status = reply.observed_status();
        let mut error = client
            .response_error_with_condition(self.operation(), reply, create_only)
            .await;
        if !status.is_client_error() {
            error = self
                .unconfirmed(error)
                .screen_public(&|value| reply.reflects(value));
        }
        Failure::new(error, None, WriteDispatch::MayHaveBeenSent)
    }

    pub(super) fn confirmation_failure<T>(
        self,
        reply: &Reply,
        code: &'static str,
        end: Option<ContextEnd>,
    ) -> Failure<T> {
        let error = object_error(self.operation(), Some(reply), code, end);
        let error = self
            .unconfirmed(error)
            .screen_public(&|value| reply.reflects(value));
        Failure::new(error, None, WriteDispatch::MayHaveBeenSent)
    }
}

pub(super) fn invalid<T>(message: &str, dispatch: WriteDispatch) -> Failure<T> {
    let error = Error::new(ErrorClass::InvalidInput).with_detail(RecoveryAdvice::new(message));
    Failure::new(error, None, dispatch)
}

pub(super) fn object_error(
    operation: &'static str,
    reply: Option<&Reply>,
    code: &'static str,
    end: Option<ContextEnd>,
) -> Error {
    let status = reply.map(Reply::observed_status);
    let reflects = |value: &str| reply.is_some_and(|reply| reply.reflects(value));
    let message = match ApiError::fallback_code(status.map(|status| status.as_u16())) {
        "Unauthorized" => "object authentication failed",
        "Forbidden" => "object permission denied",
        "NotFound" => "object bucket or key not found",
        "Throttled" => "object request rate limited",
        _ => match code {
            "ObjectExists" => "object already exists",
            "IncompleteObject" => "object body ended before its declared length",
            "ObjectTooLarge" => "object exceeds the download limit",
            "ObjectBodyClosed" => "object body is closed",
            "InvalidResponse" => "invalid object response",
            _ => "object request failed",
        },
    };
    let api = ApiError::without_fallback(
        operation,
        status.map(|status| status.as_u16()),
        SafeText::screened(code, reflects),
        SafeText::screened(message, reflects),
        status == Some(StatusCode::TOO_MANY_REQUESTS),
    );
    let class = api.http_class().unwrap_or(ErrorClass::Api);
    let mut error = Error::from_api(api).with_http_identity(class);
    if let Some(end) = end {
        error = Error::from(end).with_cause(error);
    }
    if code == "ObjectExists" {
        error = error.with_outer_detail(ObjectExists);
    }
    error.with_service_display().screen_public(&reflects)
}

impl ObjectClient {
    #[cfg(test)]
    pub(super) async fn response_error(&self, operation: &'static str, reply: &mut Reply) -> Error {
        self.response_error_with_condition(operation, reply, false)
            .await
    }

    pub(super) async fn response_error_with_condition(
        &self,
        operation: &'static str,
        reply: &mut Reply,
        create_only: bool,
    ) -> Error {
        let (mut code, end) = match reply.read(ERROR_BYTES).await {
            Ok(raw) => {
                let raw = Zeroizing::new(raw);
                let code = xml::error_code(&raw)
                    .filter(|code| self.metadata_value(reply, code, 64))
                    .unwrap_or("S3Error");
                (code, None)
            }
            Err(ReadFailure::Context(end)) => ("S3Error", Some(end)),
            Err(ReadFailure::Network | ReadFailure::TooLarge | ReadFailure::Closed) => {
                ("S3Error", None)
            }
        };
        if create_only && reply.observed_status() == StatusCode::PRECONDITION_FAILED {
            code = "ObjectExists";
        }
        object_error(operation, Some(reply), code, end.or_else(|| reply.check()))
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
                    operation: "storage.GetObject",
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

    #[tokio::test]
    async fn interrupted_error_body_retains_service_display_and_status() {
        let (sent, ready) = tokio::sync::oneshot::channel();
        let (eof, _) = tokio::sync::oneshot::channel();
        let server = Server::start(vec![Response::ObserveStall {
            head: b"HTTP/1.1 403 Forbidden\r\nContent-Length: 128\r\n\r\n".to_vec(),
            sent,
            eof,
        }]);
        let client = error_client(&server);
        let (ctx, cancel) = RequestContext::new();
        let mut reply = client.sender.send(&ctx, error_request()).await.unwrap();
        ready.await.unwrap();
        cancel.cancel();
        let error = client.response_error("storage.GetObject", &mut reply).await;
        assert!(error.has_identity(ErrorClass::Cancelled));
        assert!(error.has_identity(ErrorClass::PermissionDenied));
        assert_eq!(error.api_error().and_then(ApiError::status), Some(403));
        assert_eq!(
            error.to_string(),
            "storage.GetObject: object permission denied (status 403)"
        );
    }

    #[tokio::test]
    async fn response_error_preserves_all_allowlisted_s3_codes() {
        let codes = [
            "AccessDenied",
            "InvalidAccessKeyId",
            "SignatureDoesNotMatch",
            "RequestTimeTooSkewed",
            "NoSuchBucket",
            "NoSuchKey",
            "PreconditionFailed",
            "SlowDown",
            "InternalError",
            "ServiceUnavailable",
            "NotImplemented",
        ];
        let server = Server::start(
            codes
                .iter()
                .map(|code| {
                    let body = format!("<Error><Code>{code}</Code></Error>").into_bytes();
                    Response::Http {
                        status: "400 Bad Request".into(),
                        headers: vec![("Content-Length".into(), body.len().to_string())],
                        body,
                    }
                })
                .collect(),
        );
        let client = error_client(&server);
        let (ctx, _) = RequestContext::new();
        for code in codes {
            let mut reply = client.sender.send(&ctx, error_request()).await.unwrap();
            let error = client.response_error("storage.GetObject", &mut reply).await;
            assert_eq!(error.api_error().map(ApiError::code), Some(code));
        }
    }

    fn error_client(server: &Server) -> ObjectClient {
        ObjectClient {
            sender: Sender::loopback(
                server,
                Secret::new("toy-object-access"),
                Secret::new("toy-object-secret"),
                Duration::from_secs(300),
                Arc::new(TestClock::new(time::OffsetDateTime::UNIX_EPOCH)),
            )
            .unwrap(),
        }
    }

    fn error_request() -> Request<'static> {
        Request {
            operation: "storage.GetObject",
            method: http::Method::GET,
            path: "/bucket/key",
            query: &[],
            headers: http::HeaderMap::new(),
            payload: Payload::Empty,
        }
    }
}
