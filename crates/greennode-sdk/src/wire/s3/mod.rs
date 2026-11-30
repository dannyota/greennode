mod body;
mod screen;
mod sign;
mod upload;

pub(crate) use screen::{cli_scope, finish, reflect_configured};
pub(crate) use sign::path_and_query;

use std::{
    future::Future,
    pin::Pin,
    sync::{Arc, OnceLock},
    task::{Context, Poll},
    time::Duration,
};

use bytes::Bytes;
use http::{HeaderMap, HeaderValue, Method, StatusCode, Uri, header};
use http_body_util::BodyExt;
use hyper::body::{Body, Frame, Incoming, SizeHint};
use hyper_rustls::HttpsConnector;
use hyper_util::{
    client::legacy::{Client, connect::capture_connection},
    rt::TokioExecutor,
};
use tower_service::Service;

use super::{
    connection::{DialConnector, Trust, verified_connector},
    product::{
        evidence::HeldEvidence,
        exit,
        response::{BodyMatcher, ScanBudget},
        retry,
    },
    send,
};
use crate::{
    ApiError, Clock, ContextEnd, Error, ErrorClass, RequestContext, Secret, WriteDispatch,
    error::SafeText,
};

const TCP_TIMEOUT: Duration = Duration::from_secs(30);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(40);
const HEAD_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Clone)]
struct Connector {
    https: HttpsConnector<DialConnector>,
    clock: Arc<dyn Clock>,
}

impl Service<Uri> for Connector {
    type Response = <HttpsConnector<DialConnector> as Service<Uri>>::Response;
    type Error = Box<dyn std::error::Error + Send + Sync>;
    type Future = Pin<Box<dyn Future<Output = Result<Self::Response, Self::Error>> + Send>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.https.poll_ready(cx)
    }

    fn call(&mut self, uri: Uri) -> Self::Future {
        let connecting = self.https.call(uri);
        let clock = self.clock.clone();
        let deadline = clock.monotonic_now().checked_add(CONNECT_TIMEOUT);
        Box::pin(async move {
            let Some(deadline) = deadline else {
                return connecting.await;
            };
            let mut timeout = clock.sleep_until(deadline);
            let mut connecting = std::pin::pin!(connecting);
            std::future::poll_fn(|cx| {
                if timeout.as_mut().poll(cx).is_ready() {
                    return Poll::Ready(Err(
                        std::io::Error::from(std::io::ErrorKind::TimedOut).into()
                    ));
                }
                connecting.as_mut().poll(cx)
            })
            .await
        })
    }
}

pub(crate) enum RequestBody {
    Empty,
    Upload(upload::UploadBody),
    #[cfg(test)]
    Test(http_body_util::combinators::UnsyncBoxBody<Bytes, std::io::Error>),
}

impl Body for RequestBody {
    type Data = Bytes;
    type Error = std::io::Error;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, std::io::Error>>> {
        match self.get_mut() {
            Self::Empty => Poll::Ready(None),
            Self::Upload(body) => Pin::new(body).poll_frame(cx),
            #[cfg(test)]
            Self::Test(body) => Pin::new(body).poll_frame(cx),
        }
    }

    fn is_end_stream(&self) -> bool {
        match self {
            Self::Empty => true,
            Self::Upload(body) => body.is_end_stream(),
            #[cfg(test)]
            Self::Test(body) => body.is_end_stream(),
        }
    }

    fn size_hint(&self) -> SizeHint {
        match self {
            Self::Empty => SizeHint::with_exact(0),
            Self::Upload(body) => body.size_hint(),
            #[cfg(test)]
            Self::Test(body) => body.size_hint(),
        }
    }
}

pub(crate) enum Payload {
    Empty,
    Streamed { body: RequestBody, sha256: [u8; 32] },
}

pub(crate) struct Request<'a> {
    pub(crate) operation: &'static str,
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
    parked: Option<body::Parked>,
    #[cfg(test)]
    pub(crate) signature: Secret,
    screening: ReplyScreening,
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
    pub(crate) fn new(
        region: &'static str,
        access_key: Secret,
        secret_key: Secret,
        timeout: Duration,
        clock: Arc<dyn Clock>,
    ) -> Result<Self, Error> {
        #[cfg(any(test, feature = "test-support"))]
        {
            let _ = (region, access_key, secret_key, timeout, clock);
            Err(test_origin_required())
        }
        #[cfg(not(any(test, feature = "test-support")))]
        {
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
            .build(Connector {
                https: connector,
                clock: clock.clone(),
            });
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
        Self::loopback_region(
            &Fixture::new(server),
            "HCM04",
            access,
            secret,
            timeout,
            clock,
        )
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn loopback_region(
        fixture: &Fixture,
        region: &'static str,
        access: Secret,
        secret: Secret,
        timeout: Duration,
        clock: Arc<dyn Clock>,
    ) -> Result<Self, Error> {
        let authority = fixture
            .address
            .to_string()
            .parse()
            .map_err(|_| test_origin_required())?;
        let trust = super::connection::FixtureTrust::trust(std::iter::once(&fixture.trust))
            .map_err(|_| test_origin_required())?;
        Self::build(region, authority, access, secret, timeout, clock, trust)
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

    pub(crate) fn region(&self) -> &'static str {
        self.region
    }

    pub(crate) fn check(&self, context: &RequestContext) -> Option<ContextEnd> {
        context.check(self.clock.as_ref())
    }

    pub(crate) async fn within<T>(
        &self,
        context: &RequestContext,
        future: impl Future<Output = T>,
    ) -> Result<T, ContextEnd> {
        bounded(context, self.clock.as_ref(), future).await
    }

    pub(crate) async fn send(
        &self,
        parent: &RequestContext,
        request: Request<'_>,
    ) -> Result<Reply, SendFailure> {
        use sha2::{Digest, Sha256};
        let Request {
            operation,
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
                RequestBody::Empty,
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
        #[cfg(any(test, feature = "test-support"))]
        if !self
            .authority
            .host()
            .trim_matches(['[', ']'])
            .parse::<std::net::IpAddr>()
            .is_ok_and(|host| host.is_loopback())
        {
            return Err(failure(test_origin_required(), false));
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
        let mut observed = self.credentials();
        observed.record_wire(&signature);
        if !screen::admit(&observed) {
            return Err(invalid());
        }
        let screening = ReplyScreening::new(self, signature.clone());
        let request_failed = |end: Option<ContextEnd>, cause: Option<&str>| {
            let reflects = |value: &str| screening.reflects(value);
            let mut api = ApiError::without_fallback(
                operation,
                None,
                SafeText::screened("RequestFailed", reflects),
                SafeText::screened("object request failed", reflects),
                false,
            );
            if let Some(cause) = cause {
                api = api.with_request_cause(SafeText::screened(cause, reflects));
            }
            let mut error = Error::from_api(api).with_service_display();
            if let Some(end) = end {
                error = Error::from(end).with_cause(error).with_service_display();
            }
            error.screen_public(&reflects)
        };
        let head_request = method == Method::HEAD;
        let mut request = http::Request::new(body);
        *request.method_mut() = method;
        *request.uri_mut() = uri;
        *request.headers_mut() = headers;
        request
            .headers_mut()
            .insert(header::CONNECTION, HeaderValue::from_static("close"));
        let connection = capture_connection(&mut request);
        if let Some(end) = head.check(self.clock.as_ref()) {
            return Err(failure(request_failed(Some(end), None), false));
        }
        let response = receive_head(&head, self.clock.as_ref(), self.http.request(request))
            .await
            .map_err(|end| {
                failure(
                    request_failed(Some(end), None),
                    connection.connection_metadata().is_some(),
                )
            })?
            .map_err(|cause| {
                let send::Error::Transport(kind, cause) = send::transport_failure(&cause) else {
                    unreachable!();
                };
                let failed_dial = kind == retry::SendFailure::FailedDial;
                let end = head.check(self.clock.as_ref());
                let error = request_failed(end, end.is_none().then(|| cause.message()));
                failure(
                    error,
                    !failed_dial && connection.connection_metadata().is_some(),
                )
            })?;
        let (parts, body) = response.into_parts();
        if parts.status == StatusCode::SWITCHING_PROTOCOLS
            || !valid_transfer_encoding(&parts.headers)
            || ((head_request || parts.status == StatusCode::NO_CONTENT)
                && !valid_content_length(&parts.headers))
        {
            return Err(failure(request_failed(None, None), true));
        }
        if !read && screen::scoped() {
            exit::observe_signed(&observed, WriteDispatch::MayHaveBeenSent);
        }
        Ok(Reply {
            status: parts.status,
            headers: parts.headers,
            body: Some(body),
            parked: None,
            screening,
            #[cfg(test)]
            signature,
            context,
            clock: self.clock.clone(),
        })
    }
}

#[expect(
    clippy::disallowed_methods,
    reason = "HTTP transfer codings are ASCII case insensitive"
)]
fn valid_transfer_encoding(headers: &HeaderMap) -> bool {
    let mut values = headers.get_all(header::TRANSFER_ENCODING).iter();
    values.next().is_none_or(|value| {
        values.next().is_none()
            && value
                .as_bytes()
                .iter()
                .map(u8::to_ascii_lowercase)
                .eq(*b"chunked")
    })
}

fn valid_content_length(headers: &HeaderMap) -> bool {
    let mut values = headers.get_all(header::CONTENT_LENGTH).iter();
    values.next().is_none_or(|first| {
        first.to_str().is_ok_and(|value| {
            value.bytes().all(|byte| byte.is_ascii_digit()) && value.parse::<i64>().is_ok()
        }) && values.all(|value| value == first)
    })
}

struct ReplyScreening {
    keys: [Secret; 3],
    prepared: OnceLock<(HeldEvidence, ScanBudget)>,
}

impl ReplyScreening {
    fn new(sender: &Sender, signature: Secret) -> Self {
        Self {
            keys: [
                sender.access_key.clone(),
                sender.secret_key.clone(),
                signature,
            ],
            prepared: OnceLock::new(),
        }
    }

    fn reflects(&self, text: &str) -> bool {
        self.check(text, |matcher| matcher.error_text_reflects(text))
    }

    fn check(&self, text: &str, matches: impl FnOnce(&BodyMatcher<'_>) -> bool) -> bool {
        if self
            .keys
            .iter()
            .any(|key| text.contains(key.expose_secret()))
        {
            return true;
        }
        let (held, budget) = self.prepared.get_or_init(|| {
            let held = HeldEvidence::isolated(|credentials| {
                credentials.record(&self.keys[0]);
                credentials.record(&self.keys[1]);
                credentials.record_wire(&self.keys[2]);
            });
            (held, ScanBudget::new(0))
        });
        let Some(credentials) = held.complete_credentials() else {
            return true;
        };
        !budget.credit(text.len()) || matches(&BodyMatcher::shared(credentials, budget))
    }
}

impl Reply {
    pub(crate) fn reflects(&self, text: &str) -> bool {
        self.screening.reflects(text)
    }

    pub(crate) fn metadata_reflects(&self, text: &str) -> bool {
        self.screening
            .check(text, |matcher| matcher.metadata_reflects(text))
    }

    pub(crate) fn observed_status(&self) -> StatusCode {
        self.status
    }

    pub(crate) fn headers(&self) -> &HeaderMap {
        &self.headers
    }

    pub(crate) fn check(&self) -> Option<ContextEnd> {
        self.context.check(self.clock.as_ref())
    }

    pub(crate) fn close(&mut self) {
        self.body = None;
        self.parked = None;
    }

    pub(crate) fn park(&mut self) {
        if let Some(body) = self.body.take() {
            self.parked = Some(body::Parked::new(
                body,
                self.context.clone(),
                self.clock.clone(),
            ));
        }
    }

    pub(crate) async fn chunk(&mut self) -> Result<Option<Bytes>, ReadFailure> {
        let body = self.parked.as_mut().ok_or(ReadFailure::Closed)?;
        while let Some(frame) = bounded(&self.context, self.clock.as_ref(), body.frame())
            .await
            .map_err(ReadFailure::Context)?
        {
            if let Ok(chunk) = frame.map_err(|_| ReadFailure::Network)?.into_data()
                && !chunk.is_empty()
            {
                return Ok(Some(chunk));
            }
        }
        Ok(None)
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

#[cfg(any(test, feature = "test-support"))]
#[derive(Clone)]
pub(crate) struct Fixture {
    address: std::net::SocketAddr,
    trust: super::connection::FixtureTrust,
}

#[cfg(any(test, feature = "test-support"))]
impl Fixture {
    pub(crate) fn new(server: &crate::wire::test_server::Server) -> Self {
        Self {
            address: server.fixture().0,
            trust: super::connection::FixtureTrust::new(server),
        }
    }
}

#[cfg(any(test, feature = "test-support"))]
fn test_origin_required() -> Error {
    Error::new(ErrorClass::InvalidConfig).with_detail(crate::RecoveryAdvice::new(
        "S3 test builds require a loopback TLS fixture",
    ))
}

async fn receive_head<T>(
    context: &RequestContext,
    clock: &dyn Clock,
    future: impl Future<Output = T>,
) -> Result<T, ContextEnd> {
    let mut wait = std::pin::pin!(context.wait(clock));
    let mut future = std::pin::pin!(future);
    std::future::poll_fn(|cx| {
        if let Poll::Ready(value) = future.as_mut().poll(cx) {
            Poll::Ready(Ok(value))
        } else {
            wait.as_mut().poll(cx).map(Err)
        }
    })
    .await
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
