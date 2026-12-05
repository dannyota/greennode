use crate::{ApiError, Error, ErrorClass, LoginError, error::SafeText};

pub fn identity(class: ErrorClass) -> Error {
    Error::new(class)
}

pub fn api(operation: &'static str, status: Option<u16>, code: &str, message: &str) -> Error {
    Error::from_api(ApiError::new(
        operation,
        status,
        SafeText::new(code, &[]),
        SafeText::new(message, &[]),
        false,
    ))
}

pub fn login(reason: &'static str, status: Option<u16>) -> Error {
    Error::new(ErrorClass::Auth).with_login(LoginError::new(reason, status, false))
}

pub fn cause(error: Error, child: Error) -> Error {
    error.with_cause(child)
}

#[cfg(feature = "test-support")]
pub use crate::wire::product::response::index::measurement::{
    MatcherValues, matcher_and_manifest_allocation_bound, matcher_index_allocation_bound,
    measure_identifier_serialization, measure_trimmed_issuance,
};
pub use crate::wire::test_server::{Response, Server};

#[cfg(feature = "test-support")]
#[expect(
    clippy::result_large_err,
    reason = "Matches the production constructor"
)]
pub fn object_client(
    config: crate::storage::ObjectConfig,
    server: &Server,
) -> Result<crate::storage::ObjectClient, Error> {
    ObjectFixture::new(server).client(config)
}

#[cfg(feature = "test-support")]
#[derive(Clone)]
pub struct ObjectFixture(crate::wire::s3::Fixture);

#[cfg(feature = "test-support")]
impl ObjectFixture {
    pub fn new(server: &Server) -> Self {
        Self(crate::wire::s3::Fixture::new(server))
    }

    #[expect(
        clippy::result_large_err,
        reason = "Matches the production constructor"
    )]
    pub fn client(
        &self,
        config: crate::storage::ObjectConfig,
    ) -> Result<crate::storage::ObjectClient, Error> {
        crate::storage::ObjectClient::loopback(config, &self.0)
    }
}

macro_rules! products {
    ($( $variant:ident => $field:ident ),+ $(,)?) => {
        #[derive(Clone, Copy, PartialEq, Eq)]
        pub enum Product { $( $variant ),+ }
        impl Product {
            pub(crate) fn override_slot(self, options: &mut crate::EndpointOverrides) -> &mut Option<String> {
                match self { $( Self::$variant => &mut options.$field ),+ }
            }
            pub(crate) fn endpoint(self, endpoints: &crate::endpoint::EndpointSet) -> Option<&str> {
                match self { $( Self::$variant => endpoints.$field.as_deref() ),+ }
            }
        }
    };
}
products! {
    Vserver => vserver, Vlb => vlb, Vnetwork => vnetwork,
    GlobalLoadBalancer => global_load_balancer, Dns => dns,
    ContainerRegistry => container_registry, Portal => portal, Billing => billing,
    Monitor => monitor, Iam => iam, Dashboard => dashboard, Storage => storage, Cdn => cdn, CdnDocs => cdn_docs, Vks => vks,
    VserverBackup => vserver_backup, BackupCenter => backup_center, Database => database,
}

#[derive(Clone)]
pub(crate) struct ServiceAccountFixture {
    pub(crate) origin: String,
    pub(crate) trust: crate::wire::connection::FixtureTrust,
}

#[derive(Clone)]
pub(crate) struct IamUserFixture {
    pub(crate) origin: String,
    pub(crate) trust: crate::wire::connection::FixtureTrust,
}

pub fn with_iam_user_loopback(
    options: crate::ConfigOptions,
    server: &Server,
) -> crate::ConfigOptions {
    options.with_iam_user_fixture(IamUserFixture {
        origin: server.origin.clone(),
        trust: crate::wire::connection::FixtureTrust::new(server),
    })
}

pub fn with_service_account_loopback(
    options: crate::ConfigOptions,
    server: &Server,
) -> crate::ConfigOptions {
    options.with_service_account_fixture(ServiceAccountFixture {
        origin: server.origin.clone(),
        trust: crate::wire::connection::FixtureTrust::new(server),
    })
}

pub fn with_product_loopback(
    product: Product,
    options: crate::ConfigOptions,
    server: &Server,
) -> crate::ConfigOptions {
    options.with_product_loopback(product, server, false)
}

pub fn with_clock(
    options: crate::ConfigOptions,
    clock: std::sync::Arc<dyn crate::Clock>,
) -> crate::ConfigOptions {
    options.with_clock(clock)
}

#[cfg(any(test, feature = "test-support"))]
type VolumeConfirmationHook = Box<dyn Fn(&ResponseBodyClock) + Send + Sync>;

#[cfg(any(test, feature = "test-support"))]
pub struct ResponseBodyClock {
    clock: crate::TestClock,
    volume_confirmation: Option<VolumeConfirmationHook>,
    reading: tokio::sync::watch::Sender<usize>,
    sleep_started: tokio::sync::watch::Sender<std::collections::BTreeSet<std::time::Duration>>,
}

#[cfg(any(test, feature = "test-support"))]
impl crate::Clock for ResponseBodyClock {
    fn utc_now(&self) -> time::OffsetDateTime {
        self.clock.utc_now()
    }

    fn monotonic_now(&self) -> tokio::time::Instant {
        self.clock.monotonic_now()
    }

    fn sleep_until(
        &self,
        deadline: tokio::time::Instant,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + '_>> {
        let delay = deadline.saturating_duration_since(self.clock.monotonic_now());
        self.sleep_started
            .send_if_modified(|started| started.insert(delay));
        self.clock.sleep_until(deadline)
    }
    fn response_body_started(&self) {
        self.reading.send_modify(|started| *started += 1);
    }

    fn volume_confirmation_read_completed(&self) {
        if let Some(hook) = &self.volume_confirmation {
            hook(self);
        }
    }
}

#[cfg(any(test, feature = "test-support"))]
impl ResponseBodyClock {
    pub fn new() -> Self {
        Self {
            clock: crate::TestClock::new(time::OffsetDateTime::UNIX_EPOCH),
            reading: tokio::sync::watch::channel(0).0,
            volume_confirmation: None,
            sleep_started: tokio::sync::watch::channel(std::collections::BTreeSet::new()).0,
        }
    }

    pub fn on_volume_confirmation(mut self, hook: impl Fn(&Self) + Send + Sync + 'static) -> Self {
        self.volume_confirmation = Some(Box::new(hook));
        self
    }

    pub async fn started(&self) {
        self.wait_for_body(1).await;
    }

    pub async fn wait_for_body(&self, count: usize) {
        self.reading
            .subscribe()
            .wait_for(|&started| started >= count)
            .await
            .unwrap();
    }

    pub async fn wait_for_one_second_retry(&self) {
        self.wait_for_sleep(std::time::Duration::from_secs(1)).await;
    }

    pub async fn wait_for_sleep(&self, duration: std::time::Duration) {
        self.sleep_started
            .subscribe()
            .wait_for(|started| started.contains(&duration))
            .await
            .unwrap();
    }

    pub fn advance(&self, duration: std::time::Duration) {
        self.clock.advance(duration);
    }
}

#[cfg(any(test, feature = "test-support"))]
impl Default for ResponseBodyClock {
    fn default() -> Self {
        Self::new()
    }
}

pub fn clock_advancing_on_sleep(
    clock: crate::TestClock,
    delay: std::time::Duration,
) -> impl crate::Clock {
    advancing_clock(clock, move |remaining| remaining == delay)
}

pub fn retry_clock() -> std::sync::Arc<dyn crate::Clock> {
    std::sync::Arc::new(advancing_clock(
        crate::TestClock::new(time::OffsetDateTime::UNIX_EPOCH),
        |remaining| !remaining.is_zero() && remaining <= std::time::Duration::from_secs(4),
    ))
}

fn advancing_clock(
    clock: crate::TestClock,
    should_advance: impl Fn(std::time::Duration) -> bool + Send + Sync,
) -> impl crate::Clock {
    struct Clock<F> {
        inner: crate::TestClock,
        should_advance: F,
    }

    impl<F: Fn(std::time::Duration) -> bool + Send + Sync> crate::Clock for Clock<F> {
        fn utc_now(&self) -> time::OffsetDateTime {
            self.inner.utc_now()
        }

        fn monotonic_now(&self) -> tokio::time::Instant {
            self.inner.monotonic_now()
        }

        fn sleep_until(
            &self,
            deadline: tokio::time::Instant,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + '_>> {
            let remaining = deadline.saturating_duration_since(self.monotonic_now());
            if (self.should_advance)(remaining) {
                Box::pin(async move { self.inner.advance(remaining) })
            } else {
                self.inner.sleep_until(deadline)
            }
        }
    }

    Clock {
        inner: clock,
        should_advance,
    }
}

pub fn with_write_loopback(
    product: Product,
    options: crate::ConfigOptions,
    server: &Server,
) -> crate::ConfigOptions {
    options.with_product_loopback(product, server, true)
}

#[derive(Clone)]
pub(crate) struct ProductFixture {
    pub(crate) product: Product,
    pub(crate) trust: crate::wire::connection::FixtureTrust,
    pub(crate) write: bool,
}

pub fn with_billing_loopback(
    options: crate::ConfigOptions,
    server: &Server,
) -> crate::ConfigOptions {
    with_product_loopback(Product::Billing, options, server)
}

#[cfg(feature = "test-support")]
pub use crate::wire::product::exit::{
    credential_limit_fixture, exhausted_not_found_fixture, matcher_fixture_scope,
    received_refusal_fixture,
};

pub fn incomplete_monitor_quota_evidence() -> crate::Error {
    crate::Error::new(crate::ErrorClass::NotSettled)
        .with_outer_detail(crate::monitor::ErrorDetail::QuotaEvidenceIncomplete)
}

#[derive(Clone, Copy)]
pub struct FlowExemption<'a> {
    pub operation: &'static str,
    pub occurrence: usize,
    pub slot: &'static str,
    pub value: &'a str,
}

#[doc(hidden)]
pub async fn flow_check_composite_scope<T>(
    fixture: &'static str,
    declared_empty: &'static [&'static str],
    exemption: Option<FlowExemption<'_>>,
    future: impl std::future::Future<Output = T>,
) -> T {
    crate::wire::product::exit::flow::composite_scope(fixture, declared_empty, exemption, future)
        .await
}

pub async fn flow_check_scope<T>(
    fixture: &'static str,
    declared_empty: &'static [&'static str],
    exemption: Option<FlowExemption<'_>>,
    future: impl std::future::Future<Output = T>,
) -> T {
    crate::wire::product::exit::flow::fixture_scope(fixture, declared_empty, exemption, future)
        .await
}

#[doc(hidden)]
pub fn flow_sensitive_origin_field(name: &str) -> bool {
    crate::wire::product::exit::flow::origin::sensitive_field(name)
}

#[doc(hidden)]
pub fn flow_safe_quote_resource_field(name: &str) -> bool {
    crate::quote::input::origin_resource_field(name)
}

#[doc(hidden)]
pub fn flow_origin_contains_boolean(value: bool) -> bool {
    crate::wire::product::exit::flow::contains_boolean_origin(value)
}

#[doc(hidden)]
pub fn flow_origin_contains(value: &str) -> bool {
    crate::wire::product::exit::flow::contains_origin(value)
}

#[doc(hidden)]
pub fn flow_origin_text(value: &str) {
    crate::wire::product::exit::flow::origin_text(value);
}

#[doc(hidden)]
pub fn flow_origin_json(value: &[u8]) {
    crate::wire::product::exit::flow::origin_json(value);
}

#[doc(hidden)]
pub fn flow_origin_input<T: serde::Serialize>(value: &T, default: Option<&T>) {
    crate::wire::product::exit::flow::origin::input(value, default);
}
