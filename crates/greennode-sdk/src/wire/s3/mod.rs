mod sign;

use std::{
    future::Future,
    pin::Pin,
    sync::Arc,
    task::{Context, Poll},
    time::Duration,
};

use bytes::Bytes;
use http::{HeaderMap, HeaderValue, Method, StatusCode, Uri, header};
use http_body_util::{BodyExt, Full, combinators::UnsyncBoxBody};
use hyper::body::{Body, Incoming};
use hyper_rustls::HttpsConnector;
use hyper_util::{
    client::legacy::{Client, connect::capture_connection},
    rt::TokioExecutor,
};
use tower_service::Service;

use super::{
    connection::{DialConnector, Trust, verified_connector},
    product::response::BodyMatcher,
};
use crate::{Clock, ContextEnd, Error, ErrorClass, RequestContext, Secret, WriteDispatch};

const TCP_TIMEOUT: Duration = Duration::from_secs(30);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(40);
const HEAD_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Clone)]
struct Connector(HttpsConnector<DialConnector>);

impl Service<Uri> for Connector {
    type Response = <HttpsConnector<DialConnector> as Service<Uri>>::Response;
    type Error = Box<dyn std::error::Error + Send + Sync>;
    type Future = Pin<Box<dyn Future<Output = Result<Self::Response, Self::Error>> + Send>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.0.poll_ready(cx)
    }

    fn call(&mut self, uri: Uri) -> Self::Future {
        let connecting = self.0.call(uri);
        Box::pin(async move { tokio::time::timeout(CONNECT_TIMEOUT, connecting).await? })
    }
}

type RequestBody = UnsyncBoxBody<Bytes, std::io::Error>;

pub(crate) enum Payload {
    Empty,
    Streamed { body: RequestBody, sha256: [u8; 32] },
}

pub(crate) struct Request<'a> {
    pub(crate) method: Method,
    pub(crate) path: &'a str,
    pub(crate) query: &'a [(&'a str, &'a str)],
    pub(crate) headers: HeaderMap,
    pub(crate) payload: Payload,
}

#[derive(Clone)]
pub(crate) struct Sender {
    http: Client<Connector, RequestBody>,
    authority: http::uri::Authority,
    region: &'static str,
    access_key: Secret,
    secret_key: Secret,
    timeout: Duration,
    clock: Arc<dyn Clock>,
}

pub(crate) struct Reply {
    status: StatusCode,
    headers: HeaderMap,
    body: Option<Incoming>,
    pub(crate) signature: Secret,
    context: RequestContext,
    clock: Arc<dyn Clock>,
}

pub(crate) enum ReadFailure {
    Context(ContextEnd),
    Network,
    TooLarge,
    Closed,
}

pub(crate) struct SendFailure {
    pub(crate) error: Error,
    pub(crate) dispatch: WriteDispatch,
}

crate::error::debug_record!(SendFailure { error, dispatch });

#[expect(
    clippy::result_large_err,
    reason = "Errors retain typed SDK diagnostics"
)]
impl Sender {
    pub(crate) fn reflects(&self, text: &str, signature: Option<&Secret>) -> bool {
        self.reflects_text(text, signature, |matcher, text| {
            matcher.error_text_reflects(text)
        })
    }

    pub(crate) fn metadata_reflects(&self, text: &str, signature: &Secret) -> bool {
        self.reflects_text(text, Some(signature), |matcher, text| {
            matcher.metadata_reflects(text)
        })
    }

    fn reflects_text(
        &self,
        text: &str,
        signature: Option<&Secret>,
        matches: impl Fn(&BodyMatcher<'_>, &str) -> bool,
    ) -> bool {
        use super::product::{evidence::SentCredentials, response::ScanBudget};
        let mut credentials = SentCredentials::isolated();
        credentials.record(&self.access_key);
        credentials.record(&self.secret_key);
        if let Some(signature) = signature {
            credentials.record_wire(signature);
        }
        [Some(&self.access_key), Some(&self.secret_key), signature]
            .into_iter()
            .flatten()
            .any(|secret| text.contains(secret.expose_secret()))
            || matches(
                &BodyMatcher::shared(&credentials, &ScanBudget::new(text.len())),
                text,
            )
    }

    pub(crate) fn new(
        region: &'static str,
        access_key: Secret,
        secret_key: Secret,
        timeout: Duration,
        clock: Arc<dyn Clock>,
    ) -> Result<Self, Error> {
        let authority = match region {
            "HCM04" => http::uri::Authority::from_static("hcm04.vstorage.vngcloud.vn"),
            "HAN02" => http::uri::Authority::from_static("han02.vstorage.vngcloud.vn"),
            _ => return Err(Error::new(ErrorClass::InvalidConfig)),
        };
        Self::build(
            region,
            authority,
            access_key,
            secret_key,
            timeout,
            clock,
            Trust::webpki(),
        )
    }

    fn build(
        region: &'static str,
        authority: http::uri::Authority,
        access_key: Secret,
        secret_key: Secret,
        timeout: Duration,
        clock: Arc<dyn Clock>,
        trust: Trust,
    ) -> Result<Self, Error> {
        let connector = verified_connector(trust, Some(TCP_TIMEOUT))
            .map_err(|_| Error::new(ErrorClass::InvalidConfig))?;
        let http = Client::builder(TokioExecutor::new())
            .retry_canceled_requests(false)
            .http1_max_buf_size(32 * 1024)
            .pool_max_idle_per_host(0)
            .build(Connector(connector));
        Ok(Self {
            http,
            authority,
            region,
            access_key,
            secret_key,
            timeout,
            clock,
        })
    }

    #[cfg(test)]
    pub(crate) fn loopback(
        server: &crate::wire::test_server::Server,
        access: Secret,
        secret: Secret,
        timeout: Duration,
        clock: Arc<dyn Clock>,
    ) -> Result<Self, Error> {
        let authority = server
            .address
            .to_string()
            .parse()
            .map_err(|_| Error::new(ErrorClass::InvalidConfig))?;
        Self::build(
            "HCM04",
            authority,
            access,
            secret,
            timeout,
            clock,
            Trust::test(server.root_der.clone()),
        )
    }

    pub(crate) fn operation_context(
        &self,
        parent: &RequestContext,
    ) -> Result<RequestContext, Error> {
        let deadline = self
            .clock
            .monotonic_now()
            .checked_add(self.timeout)
            .ok_or_else(|| Error::new(ErrorClass::InvalidConfig))?;
        Ok(parent.child_with_deadline(deadline))
    }

    pub(crate) async fn send(
        &self,
        parent: &RequestContext,
        request: Request<'_>,
    ) -> Result<Reply, SendFailure> {
        use sha2::{Digest, Sha256};
        let Request {
            method,
            path,
            query,
            mut headers,
            payload,
        } = request;
        let read = matches!(method, Method::GET | Method::HEAD);
        let failure = |error, handed_off| SendFailure {
            error,
            dispatch: if read {
                WriteDispatch::NotAWrite
            } else if handed_off {
                WriteDispatch::MayHaveBeenSent
            } else {
                WriteDispatch::NotSent
            },
        };
        let invalid = || failure(Error::new(ErrorClass::InvalidInput), false);
        let context = self
            .operation_context(parent)
            .map_err(|error| failure(error, false))?;
        let now = self.clock.monotonic_now();
        let (head, body, hash) = match payload {
            Payload::Empty => (
                now.checked_add(HEAD_TIMEOUT).map_or_else(
                    || context.clone(),
                    |deadline| context.child_with_deadline(deadline),
                ),
                Full::new(Bytes::new())
                    .map_err(|never| match never {})
                    .boxed_unsync(),
                Sha256::digest([]).into(),
            ),
            Payload::Streamed { body, sha256 } => (context.clone(), body, sha256),
        };
        if let Some(end) = head.check(self.clock.as_ref()) {
            return Err(failure(end.into(), false));
        }
        if !path.starts_with('/')
            || method == Method::CONNECT
            || headers.contains_key(header::UPGRADE)
            || headers.contains_key(header::CONNECTION)
        {
            return Err(invalid());
        }
        let uri = Uri::builder()
            .scheme(http::uri::Scheme::HTTPS)
            .authority(self.authority.clone())
            .path_and_query(sign::path_and_query(path, query))
            .build()
            .map_err(|_| invalid())?;
        headers.remove(header::HOST);
        let signing = sign::Signing {
            region: self.region,
            access_key: &self.access_key,
            secret_key: &self.secret_key,
            now: self.clock.utc_now(),
        };
        let signature = signing
            .apply(&method, &uri, &mut headers, &hash)
            .map_err(|_| invalid())?;
        let mut request = http::Request::new(body);
        *request.method_mut() = method;
        *request.uri_mut() = uri;
        *request.headers_mut() = headers;
        request
            .headers_mut()
            .insert(header::CONNECTION, HeaderValue::from_static("close"));
        let connection = capture_connection(&mut request);
        let response = bounded(&head, self.clock.as_ref(), self.http.request(request))
            .await
            .map_err(|end| failure(end.into(), connection.connection_metadata().is_some()))?
            .map_err(|_| {
                failure(
                    Error::new(ErrorClass::Api),
                    connection.connection_metadata().is_some(),
                )
            })?;
        let (parts, body) = response.into_parts();
        if parts.status == StatusCode::SWITCHING_PROTOCOLS {
            return Err(failure(Error::new(ErrorClass::Api), true));
        }
        Ok(Reply {
            status: parts.status,
            headers: parts.headers,
            body: Some(body),
            signature,
            context,
            clock: self.clock.clone(),
        })
    }
}

impl Reply {
    pub(crate) fn observed_status(&self) -> StatusCode {
        self.status
    }

    pub(crate) fn headers(&self) -> &HeaderMap {
        &self.headers
    }

    pub(crate) async fn read(&mut self, max: usize) -> Result<Vec<u8>, ReadFailure> {
        let mut body = self.body.take().ok_or(ReadFailure::Closed)?;
        if body.size_hint().lower() > max as u64 {
            return Err(ReadFailure::TooLarge);
        }
        let mut bytes = Vec::new();
        loop {
            let next = bounded(&self.context, self.clock.as_ref(), body.frame())
                .await
                .map_err(ReadFailure::Context)?;
            let Some(frame) = next else {
                return Ok(bytes);
            };
            let frame = frame.map_err(|_| ReadFailure::Network)?;
            if let Ok(chunk) = frame.into_data() {
                if chunk.len() > max.saturating_sub(bytes.len()) {
                    return Err(ReadFailure::TooLarge);
                }
                bytes.extend_from_slice(&chunk);
            }
        }
    }
}

async fn bounded<T>(
    context: &RequestContext,
    clock: &dyn Clock,
    future: impl Future<Output = T>,
) -> Result<T, ContextEnd> {
    let mut wait = std::pin::pin!(context.wait(clock));
    let mut future = std::pin::pin!(future);
    std::future::poll_fn(|cx| {
        if let Poll::Ready(end) = wait.as_mut().poll(cx) {
            return Poll::Ready(Err(end));
        }
        future
            .as_mut()
            .poll(cx)
            .map(|value| context.check(clock).map_or(Ok(value), Err))
    })
    .await
}

#[cfg(test)]
mod tests;
