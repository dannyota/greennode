use super::*;

use greennode_sdk::WriteDispatch;
use greennode_sdk::storage::{GetProjectAutoRenewInput, PutProjectAutoRenewInput};
use greennode_sdk::testing::{retry_clock, with_clock};

const PROJECT: &str = r#"{"projectId":"project-1","projectName":"backups","regionId":"region-id-2","regionName":"HCM04","status":1,"totalQuota":30,"projectType":1,"projectTypeName":"Gold","purchaseTypeId":4,"purchaseTypeName":"Pay monthly","enableAutoRenew":false,"autoRenewPeriod":0}"#;
const RESOURCE: &str = r#"{"artifactId":"project-1","artifactType":"object-storage","product":"vstorage","renewType":"MANUAL","billingType":"PREPAID","channel":0,"isRenewing":null,"endBillingTime":1890000000123,"renewPeriod":null}"#;
const ACCOUNT: &str = r#"{"code":200,"data":{"accountId":12580}}"#;
const ACCEPTED: &str = r#"{"code":200,"data":{"successAll":true,"errorAutoRenewResources":[]}}"#;
const REJECTED: &str = r#"{"code":200,"data":{"successAll":false,"errorAutoRenewResources":[]}}"#;

fn renewal_client(server: &Server) -> Client {
    renewal_client_with_clock(server, retry_clock())
}

fn renewal_client_with_clock(server: &Server, clock: Arc<dyn greennode_sdk::Clock>) -> Client {
    let options = ConfigOptions::default()
        .with_region("hcm-3".into())
        .with_static_token(Secret::new("toy-storage-token"));
    let options = with_product_loopback(Product::Storage, options, server);
    let options = with_product_loopback(Product::Billing, options, server);
    Client::new(&Config::new(with_clock(options, clock)).unwrap())
}

fn projects(rows: &str) -> Response {
    response(&format!(r#"{{"success":true,"datas":[{rows}]}}"#))
}

fn resources(rows: &str) -> Response {
    response(&format!(r#"{{"code":200,"data":{{"data":[{rows}]}}}}"#))
}

fn observation(period: Option<i64>) -> [Response; 2] {
    if let Some(period) = period {
        let project = PROJECT
            .replace(r#""enableAutoRenew":false"#, r#""enableAutoRenew":true"#)
            .replace(
                r#""autoRenewPeriod":0"#,
                &format!(r#""autoRenewPeriod":{period}"#),
            );
        let resource = RESOURCE.replace("MANUAL", "AUTO-RENEW").replace(
            r#""renewPeriod":null"#,
            &format!(r#""renewPeriod":{period}"#),
        );
        [projects(&project), resources(&resource)]
    } else {
        [projects(PROJECT), resources(RESOURCE)]
    }
}

fn quote(body: &str) -> impl Iterator<Item = Response> + '_ {
    [PROJECT_TYPES, PURCHASE_TYPES]
        .into_iter()
        .chain(CATALOG_CONFIG)
        .chain([body])
        .map(response)
}

fn put(enabled: bool, period_months: Option<i64>, max_price: f64) -> PutProjectAutoRenewInput {
    PutProjectAutoRenewInput {
        project_id: "project-1".into(),
        region: String::new(),
        enabled: Some(enabled),
        period_months,
        max_price,
    }
}

#[tokio::test]
async fn preview_and_noop_preserve_the_configured_period() {
    let server = Server::start(
        [response(REGIONS)]
            .into_iter()
            .chain(observation(Some(3)))
            .chain(quote(GOLD_QUOTE))
            .chain(observation(Some(3)))
            .chain(quote(GOLD_QUOTE))
            .collect(),
    );
    let client = renewal_client(&server);
    let (ctx, _) = RequestContext::new();
    let mut input = GetProjectAutoRenewInput::new("project-1");
    input.period_months = Some(12);
    let state = client
        .get_project_auto_renew(&ctx, input)
        .await
        .unwrap()
        .state
        .unwrap();
    assert_eq!(state.period_months, Some(3));
    assert_eq!(state.quote_period_months, 12);
    assert_eq!(state.quoted_renewal_charge, Some(360000.0));
    assert_eq!(state.next_charge, Some(90000.0));
    let out = client
        .put_project_auto_renew(&ctx, put(true, None, 0.0))
        .await
        .unwrap();
    assert!(!out.changed);
    assert_eq!(out.state.unwrap().quote_period_months, 3);
    assert_eq!(server.requests(), 19);
}

#[tokio::test]
async fn sends_exact_setting_and_confirms_both_reads_without_repricing() {
    let server = Server::start(
        [response(REGIONS)]
            .into_iter()
            .chain(observation(None))
            .chain(quote(GOLD_QUOTE))
            .chain([response(ACCOUNT), response(ACCEPTED)])
            .chain(observation(Some(3)))
            .chain(observation(Some(3)))
            .chain([response(ACCOUNT), response(ACCEPTED)])
            .chain(observation(None))
            .collect(),
    );
    let client = renewal_client(&server);
    let (ctx, _) = RequestContext::new();
    let enabled = client
        .put_project_auto_renew(&ctx, put(true, Some(3), 90000.0))
        .await
        .unwrap();
    assert!(enabled.changed);
    assert_eq!(enabled.state.unwrap().next_charge, Some(90000.0));
    let disabled = client
        .put_project_auto_renew(&ctx, put(false, None, 0.0))
        .await
        .unwrap();
    assert!(disabled.changed);
    let state = disabled.state.unwrap();
    assert_eq!(state.enabled, Some(false));
    assert_eq!(state.next_charge, None);
    assert!(
        state.price_error_code == "NotRequested",
        "unexpected status for unrequested pricing"
    );
    assert_eq!(server.requests(), 20);
    let heads = server.heads();
    let bodies = server.bodies();
    for (index, body) in [
        (11, br#"[{"product":"vstorage","artifactType":"object-storage","artifactId":"project-1","channel":0,"autoRenewInfo":{"isEnable":true,"period":129600}}]"#.as_slice()),
        (17, br#"[{"product":"vstorage","artifactType":"object-storage","artifactId":"project-1","channel":0,"autoRenewInfo":{"isEnable":false,"period":43200}}]"#.as_slice()),
    ] {
        assert!(heads[index].starts_with(b"PUT /gateway/api/v1/resources/autoRenew "));
        assert!(
            String::from_utf8_lossy(&heads[index]).contains("\r\nportal-user-id: 12580\r\n"),
            "renewal PUT used the wrong billing account header"
        );
        assert!(!String::from_utf8_lossy(&heads[index]).contains("\r\nregion"));
        assert!(bodies[index] == body, "unexpected renewal setting");
    }
}

#[tokio::test]
async fn lost_or_rejected_write_never_reports_changed() {
    for (reply, period, class, code) in [
        (Response::Close, Some(1), ErrorClass::NotSettled, None),
        (
            response("{}"),
            Some(1),
            ErrorClass::NotSettled,
            Some("InvalidResponse"),
        ),
        (
            response(REJECTED),
            Some(1),
            ErrorClass::NotSettled,
            Some("AutoRenewRejected"),
        ),
        (
            response(REJECTED),
            None,
            ErrorClass::Api,
            Some("AutoRenewRejected"),
        ),
    ] {
        let server = Server::start(
            [response(REGIONS)]
                .into_iter()
                .chain(observation(None))
                .chain(quote(GOLD_QUOTE))
                .chain([response(ACCOUNT), reply])
                .chain(observation(period))
                .collect(),
        );
        let (ctx, _) = RequestContext::new();
        let failure = renewal_client(&server)
            .put_project_auto_renew(&ctx, put(true, None, 30000.0))
            .await
            .unwrap_err();
        assert_eq!(failure.error().class(), class);
        if let Some(code) = code {
            assert!(
                failure.error().api_error().unwrap().code() == code,
                "unexpected renewal API code"
            );
        }
        assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
        let out = failure.partial().unwrap();
        assert!(!out.changed);
        assert_eq!(out.state.as_ref().unwrap().period_months, period);
        assert_eq!(server.requests(), 14);
    }
}

#[tokio::test]
async fn refreshed_bearer_reflected_in_acknowledgement_refuses_confirmation_retry() {
    let accepted = ACCEPTED.replace("{\"code\":", "{\"trace\":\"abc\",\"code\":");
    for refresh_on_billing_read in [false, true] {
        let mut replies = [response(REGIONS)]
            .into_iter()
            .chain(observation(Some(1)))
            .chain([response(ACCOUNT), response(&accepted)])
            .collect::<Vec<_>>();
        let mut confirmation = observation(None).into_iter();
        if refresh_on_billing_read {
            replies.extend(confirmation.next());
        }
        replies.push(status_response("401 Unauthorized", "{}"));
        let expected_requests = replies.len();
        replies.extend(confirmation);
        let server = Server::start(replies);
        let options = ConfigOptions::default()
            .with_region("hcm-3".into())
            .with_credentials_provider(Arc::new(StorageRefresh(AtomicBool::new(false))));
        let options = with_product_loopback(Product::Storage, options, &server);
        let options = with_product_loopback(Product::Billing, options, &server);
        let client = Client::new(&Config::new(with_clock(options, retry_clock())).unwrap());
        let (ctx, _) = RequestContext::new();
        let Err(failure) = client
            .put_project_auto_renew(&ctx, put(false, None, 0.0))
            .await
        else {
            panic!("renewal confirmed after its acknowledgement became untrusted");
        };
        assert_eq!(failure.error().class(), ErrorClass::NotSettled);
        assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
        assert_eq!(server.requests(), expected_requests);
    }
}

#[tokio::test]
async fn rejects_ambiguous_project_and_billing_inventories_before_pricing() {
    let duplicate_project = format!("{PROJECT},{PROJECT}");
    let duplicate_resource = format!("{RESOURCE},{RESOURCE}");
    let conflicting_lists = format!(r#"{{"success":true,"data":[{PROJECT}],"datas":[]}}"#);
    let cases = [
        (projects(""), None, ErrorClass::NotFound),
        (projects(&duplicate_project), None, ErrorClass::Api),
        (
            response(r#"{"success":true,"datas":[],"isNext":true}"#),
            None,
            ErrorClass::Api,
        ),
        (response(&conflicting_lists), None, ErrorClass::Api),
        (
            projects(&PROJECT.replace(
                r#""projectId":"project-1""#,
                r#""projectId":"old","projectId":"project-1""#,
            )),
            None,
            ErrorClass::Api,
        ),
        (
            projects(&PROJECT.replace("HCM04", "HAN02")),
            Some(resources(RESOURCE)),
            ErrorClass::Api,
        ),
        (
            projects(&PROJECT.replace(r#""enableAutoRenew":false"#, r#""enableAutoRenew":null"#)),
            Some(resources(RESOURCE)),
            ErrorClass::Api,
        ),
        (
            projects(&PROJECT.replace(r#""autoRenewPeriod":0"#, r#""autoRenewPeriod":3"#)),
            Some(resources(RESOURCE)),
            ErrorClass::Api,
        ),
        (
            projects(PROJECT),
            Some(resources(&duplicate_resource)),
            ErrorClass::Api,
        ),
        (
            projects(PROJECT),
            Some(resources(
                &RESOURCE.replace("object-storage", "OBJECT_STORAGE_6"),
            )),
            ErrorClass::Api,
        ),
        (
            projects(PROJECT),
            Some(resources(&RESOURCE.replace("vstorage", "vmonitor"))),
            ErrorClass::Api,
        ),
        (
            projects(PROJECT),
            Some(resources(&RESOURCE.replace("1890000000123", "null"))),
            ErrorClass::Api,
        ),
        (
            projects(PROJECT),
            Some(resources(
                &RESOURCE.replace("1890000000123", "9223372036854775807"),
            )),
            ErrorClass::Api,
        ),
    ];
    for (projects, billing, class) in cases {
        let count = 2 + usize::from(billing.is_some());
        let server = Server::start(
            [response(REGIONS), projects]
                .into_iter()
                .chain(billing)
                .collect(),
        );
        let (ctx, _) = RequestContext::new();
        let failure = renewal_client(&server)
            .put_project_auto_renew(&ctx, put(true, None, 30000.0))
            .await
            .unwrap_err();
        assert_eq!(failure.error().class(), class);
        assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
        assert_eq!(server.requests(), count);
    }
}

#[tokio::test]
async fn rejects_ineligible_settings_before_account_lookup() {
    for (project, resource, class) in [
        (
            PROJECT.to_owned(),
            RESOURCE.replace("MANUAL", "NON-RENEWABLE"),
            ErrorClass::InvalidInput,
        ),
        (
            PROJECT.to_owned(),
            RESOURCE.replace("MANUAL", "FUTURE"),
            ErrorClass::Api,
        ),
        (
            PROJECT.to_owned(),
            RESOURCE.replace(r#""billingType":"PREPAID""#, r#""billingType":null"#),
            ErrorClass::Api,
        ),
        (
            PROJECT.to_owned(),
            RESOURCE.replace("PREPAID", "FUTURE"),
            ErrorClass::Api,
        ),
        (
            PROJECT.to_owned(),
            RESOURCE.replace("PREPAID", "POSTPAID"),
            ErrorClass::InvalidInput,
        ),
        (
            PROJECT.to_owned(),
            RESOURCE.replace(r#""channel":0"#, r#""channel":null"#),
            ErrorClass::Api,
        ),
        (
            PROJECT.to_owned(),
            RESOURCE.replace(r#""isRenewing":null"#, r#""isRenewing":true"#),
            ErrorClass::InvalidInput,
        ),
        (
            PROJECT.to_owned(),
            RESOURCE.replace("1890000000123", "0"),
            ErrorClass::InvalidInput,
        ),
        (
            PROJECT.replace(r#""status":1"#, r#""status":null"#),
            RESOURCE.to_owned(),
            ErrorClass::Api,
        ),
        (
            PROJECT.replace(r#""status":1"#, r#""status":999"#),
            RESOURCE.to_owned(),
            ErrorClass::Api,
        ),
        (
            PROJECT.replace(
                r#""totalQuota":30"#,
                r#""totalQuota":30.000000000000000001"#,
            ),
            RESOURCE.to_owned(),
            ErrorClass::Api,
        ),
        (
            PROJECT.replace(r#""totalQuota":30"#, r#""totalQuota":9223372036854775808"#),
            RESOURCE.to_owned(),
            ErrorClass::Api,
        ),
        (
            PROJECT.replace(r#""status":1"#, r#""status":1,"period":6"#),
            RESOURCE.to_owned(),
            ErrorClass::InvalidInput,
        ),
    ] {
        let server = Server::start(vec![
            response(REGIONS),
            projects(&project),
            resources(&resource),
        ]);
        let (ctx, _) = RequestContext::new();
        let failure = renewal_client(&server)
            .put_project_auto_renew(&ctx, put(true, None, 30000.0))
            .await
            .unwrap_err();
        assert_eq!(failure.error().class(), class);
        assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
        assert!(failure.partial().unwrap().state.is_some());
        assert_eq!(server.requests(), 3);
    }
}

#[tokio::test]
async fn failed_preview_succeeds_with_state_but_the_same_quote_blocks_enable() {
    for (quote_body, code, class) in [
        (
            r#"{"success":true,"data":{}}"#,
            "QuoteFailed",
            ErrorClass::Api,
        ),
        (
            r#"{"success":true,"data":{"optimumPrice":null}}"#,
            "QuoteFailed",
            ErrorClass::Api,
        ),
        (
            r#"{"success":true,"data":{"optimumPrice":0}}"#,
            "Unpriced",
            ErrorClass::Unpriced,
        ),
        (
            r#"{"success":true,"data":{"optimumPrice":-1}}"#,
            "Unpriced",
            ErrorClass::Unpriced,
        ),
        (
            r#"{"success":true,"data":{"optimumPrice":"NaN"}}"#,
            "QuoteFailed",
            ErrorClass::Api,
        ),
        (
            r#"{"success":true,"data":{"optimumPrice":1e308}}"#,
            "QuoteFailed",
            ErrorClass::Api,
        ),
    ] {
        let server = Server::start(
            [response(REGIONS)]
                .into_iter()
                .chain(observation(None))
                .chain(quote(quote_body))
                .chain(observation(None))
                .chain(quote(quote_body))
                .collect(),
        );
        let client = renewal_client(&server);
        let (ctx, _) = RequestContext::new();
        let mut input = GetProjectAutoRenewInput::new("project-1");
        input.period_months = Some(12);
        let state = client
            .get_project_auto_renew(&ctx, input)
            .await
            .unwrap()
            .state
            .unwrap();
        assert_eq!(state.enabled, Some(false));
        assert!(
            state.price_error_code == code,
            "unexpected renewal price error code"
        );
        assert!(
            state.price_status == "Unavailable",
            "unexpected renewal price status"
        );
        assert_eq!(state.monthly_price, None);
        assert_eq!(state.next_charge, None);
        assert!(state.currency.is_empty());
        let failure = client
            .put_project_auto_renew(&ctx, put(true, Some(12), 1e308))
            .await
            .unwrap_err();
        assert_eq!(failure.error().class(), class);
        assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
        assert_eq!(server.requests(), 19);
    }
}

#[tokio::test]
async fn rejected_catalogue_identity_cannot_authorize_a_quote() {
    for (project, purchases, class) in [
        (
            PROJECT.replace(r#""purchaseTypeId":4"#, r#""purchaseTypeId":999"#),
            PURCHASE_TYPES.to_owned(),
            ErrorClass::Api,
        ),
        (
            PROJECT
                .replace("Pay monthly", "Trial")
                .replace(r#""purchaseTypeId":4"#, r#""purchaseTypeId":2"#),
            PURCHASE_TYPES.replace(
                r#""isDefault": true"#,
                r#""isDefault": true}, {"id": 2, "name": "Trial", "title": "Trial", "status": 1"#,
            ),
            ErrorClass::InvalidInput,
        ),
    ] {
        let server = Server::start(
            [
                response(REGIONS),
                projects(&project),
                resources(RESOURCE),
                response(PROJECT_TYPES),
                response(&purchases),
            ]
            .into_iter()
            .chain(CATALOG_CONFIG.map(response))
            .collect(),
        );
        let (ctx, _) = RequestContext::new();
        let failure = renewal_client(&server)
            .put_project_auto_renew(&ctx, put(true, None, 30000.0))
            .await
            .unwrap_err();
        assert_eq!(failure.error().class(), class);
        assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
        assert_eq!(server.requests(), 9);
    }
}

#[tokio::test]
async fn invalid_renewal_inputs_fail_without_requests() {
    let server = Server::start(Vec::new());
    let client = renewal_client(&server);
    let (ctx, _) = RequestContext::new();
    for input in [
        PutProjectAutoRenewInput {
            enabled: None,
            ..put(true, None, 0.0)
        },
        PutProjectAutoRenewInput {
            project_id: "bad/path".into(),
            ..put(true, None, 0.0)
        },
        put(false, Some(1), 0.0),
        put(true, Some(0), 0.0),
        put(true, Some(2), 0.0),
        put(true, None, f64::NAN),
        put(true, None, f64::INFINITY),
        put(true, None, -1.0),
    ] {
        let failure = client
            .put_project_auto_renew(&ctx, input)
            .await
            .unwrap_err();
        assert!(failure.error().has_identity(ErrorClass::InvalidInput));
        assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
        assert!(failure.partial().is_none());
    }
    assert_eq!(server.requests(), 0);
}

#[tokio::test]
async fn conflicting_renewal_state_polls_within_the_confirmation_bound() {
    for resolves in [false, true] {
        let mut replies = vec![response(REGIONS)];
        replies.extend(observation(None));
        replies.extend(quote(GOLD_QUOTE));
        replies.extend([response(ACCOUNT), response(ACCEPTED)]);
        for _ in 0..if resolves { 1 } else { 15 } {
            let [_, billed] = observation(Some(1));
            replies.extend([projects(PROJECT), billed]);
        }
        if resolves {
            replies.extend(observation(Some(1)));
        }
        let count = replies.len();
        let server = Server::start(replies);
        let (ctx, _) = RequestContext::new();
        let clock = Arc::new(ConfirmationClock::new());
        let result = renewal_client_with_clock(&server, clock.clone())
            .put_project_auto_renew(&ctx, put(true, None, 30000.0))
            .await;
        if resolves {
            assert!(result.unwrap().changed);
        } else {
            let failure = result.unwrap_err();
            assert!(failure.error().has_identity(ErrorClass::NotSettled));
            assert_eq!(clock.polls.load(Ordering::SeqCst), 15);
            let out = failure.partial().unwrap();
            assert!(!out.changed);
            assert_eq!(out.state.as_ref().unwrap().enabled, Some(false));
        }
        assert_eq!(server.requests(), count);
    }
}

struct ConfirmationClock {
    time: greennode_sdk::TestClock,
    replies: std::sync::atomic::AtomicUsize,
    polls: std::sync::atomic::AtomicUsize,
}

impl ConfirmationClock {
    fn new() -> Self {
        Self {
            time: greennode_sdk::TestClock::new(time::OffsetDateTime::UNIX_EPOCH),
            replies: 0.into(),
            polls: 0.into(),
        }
    }
}

impl greennode_sdk::Clock for ConfirmationClock {
    fn utc_now(&self) -> time::OffsetDateTime {
        self.time.utc_now()
    }

    fn monotonic_now(&self) -> tokio::time::Instant {
        self.time.monotonic_now()
    }

    fn sleep_until(
        &self,
        deadline: tokio::time::Instant,
    ) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        let step = std::time::Duration::from_secs(2);
        let replies = self.replies.load(Ordering::SeqCst);
        let polls = self.polls.load(Ordering::SeqCst);
        if deadline - self.monotonic_now() == step && replies == 14 + 2 * polls {
            return Box::pin(async move {
                self.polls.fetch_add(1, Ordering::SeqCst);
                self.time.advance(step);
            });
        }
        self.time.sleep_until(deadline)
    }

    fn response_body_started(&self) {
        self.replies.fetch_add(1, Ordering::SeqCst);
    }
}

#[tokio::test]
async fn known_http_refusals_return_without_reconciliation_or_resending() {
    for (status, class) in [
        ("401 Unauthorized", ErrorClass::Auth),
        ("403 Forbidden", ErrorClass::PermissionDenied),
        ("429 Too Many Requests", ErrorClass::RateLimited),
    ] {
        let replies = [response(REGIONS)]
            .into_iter()
            .chain(observation(Some(1)))
            .chain([response(ACCOUNT), status_response(status, "{}")])
            .collect();
        let server = Server::start(replies);
        let (ctx, _) = RequestContext::new();
        let failure = renewal_client(&server)
            .put_project_auto_renew(&ctx, put(false, None, 0.0))
            .await
            .unwrap_err();
        assert!(failure.error().has_class(class));
        assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
        assert_eq!(
            failure.partial().unwrap().state.as_ref().unwrap().enabled,
            Some(true)
        );
        assert_eq!(server.requests(), 5);
    }
}

#[path = "auto_renew/region.rs"]
mod region;
#[path = "auto_renew/settlement.rs"]
mod settlement;

#[path = "auto_renew/price_cap.rs"]
mod price_cap;
