use super::*;
use crate::wire::test_server::{Response, Server};
use crate::{
    ConfigOptions, CredentialsProvider, EndpointOverrides, Error, RequestContext, Secret, Token,
    WriteDispatch,
};
use std::{
    future::Future,
    pin::Pin,
    sync::atomic::{AtomicUsize, Ordering},
};

const LATER: &str = "storage-late-credential";
const REGIONS: &str = include_str!("../../tests/fixtures/storage/list_regions.json");
const PROJECTS: &str = r#"{"success":true,"datas":[]}"#;
const TYPES: &str = include_str!("../../tests/fixtures/storage/project_types.json");
const PURCHASES: &str = include_str!("../../tests/fixtures/storage/project_purchase_types.json");
const QUOTE: &str = include_str!("../../tests/fixtures/storage/project_quote_gold.json");
const CONFIG: [&str; 4] = [
    include_str!(
        "../../tests/fixtures/storage/project_configuration_vos_billing_normal_min_quota.json"
    ),
    include_str!(
        "../../tests/fixtures/storage/project_configuration_vos_billing_normal_max_quota.json"
    ),
    include_str!("../../tests/fixtures/storage/project_configuration_user_region_limit.json"),
    include_str!("../../tests/fixtures/storage/project_configuration_enable_iam_checkout.json"),
];

struct Rotate(AtomicUsize, usize);

impl CredentialsProvider for Rotate {
    fn token<'a>(
        &'a self,
        _: &'a RequestContext,
    ) -> Pin<Box<dyn Future<Output = Result<Token, Error>> + Send + 'a>> {
        let rotating = self.0.fetch_add(1, Ordering::Relaxed) >= self.1;
        Box::pin(async move {
            Ok(Token::new(
                Secret::new(if rotating {
                    LATER
                } else {
                    "initial-storage-token"
                }),
                None,
            ))
        })
    }

    fn invalidate<'a>(
        &'a self,
        _: &'a RequestContext,
        _: &'a Secret,
    ) -> Pin<Box<dyn Future<Output = Result<(), Error>> + Send + 'a>> {
        Box::pin(async { Ok(()) })
    }
}

fn response(status: &str, body: &str) -> Response {
    Response::Http {
        status: status.into(),
        headers: vec![("Content-Length".into(), body.len().to_string())],
        body: body.as_bytes().to_vec(),
    }
}

fn client(server: &Server, rotates_at: usize) -> Client {
    configured_client(
        server,
        ConfigOptions::default()
            .with_clock(crate::testing::retry_clock())
            .with_credentials_provider(Arc::new(Rotate(0.into(), rotates_at))),
    )
}

fn configured_client(server: &Server, options: ConfigOptions) -> Client {
    let config = Config::new(options.with_region("hcm-3".into()).with_endpoint_overrides(
        EndpointOverrides {
            storage: Some(server.origin.clone()),
            billing: Some(server.origin.clone()),
            ..Default::default()
        },
    ))
    .unwrap();
    config
        .session()
        .set_test_product_root(server.root_der.clone());
    Client::new(&config)
}

#[tokio::test]
async fn storage_rechecks_sources_on_read_and_write_attempts() {
    let (ctx, _) = RequestContext::new();
    for tainted in [false, true] {
        let mut regions: serde_json::Value = serde_json::from_str(REGIONS).unwrap();
        if tainted {
            regions["datas"][0]["unused"] = LATER.into();
        }
        let server = Server::start(vec![
            response("200 OK", &regions.to_string()),
            response("200 OK", PROJECTS),
            response("401 Unauthorized", "{}"),
            response("200 OK", PROJECTS),
        ]);
        let client = client(&server, 3);
        for attempt in 0..2 {
            let result = crate::testing::flow_check_scope(
                "cached storage region authorizes project reads",
                &["storage.ListProjects"],
                None,
                client.list_projects(&ctx, ListProjectsInput::default()),
            )
            .await;
            assert_eq!(
                result.is_err(),
                tainted && attempt == 1,
                "project list result: {result:?}"
            );
        }
        assert_eq!(server.requests(), if tainted { 3 } else { 4 });
    }
    for tainted_catalogue in [None, Some(0), Some(1)] {
        let mut catalogues =
            [TYPES, PURCHASES].map(|raw| serde_json::from_str::<serde_json::Value>(raw).unwrap());
        if let Some(index) = tainted_catalogue {
            catalogues[index]["datas"][0]["unused"] = LATER.into();
        }
        let replies = [response("200 OK", REGIONS)]
            .into_iter()
            .chain(
                catalogues
                    .iter()
                    .map(|body| response("200 OK", &body.to_string())),
            )
            .chain(
                CONFIG
                    .into_iter()
                    .chain([PROJECTS, QUOTE])
                    .map(|body| response("200 OK", body)),
            )
            .chain([response("403 Forbidden", r#"{"success":false,"code":403}"#)]);
        let server = Server::start(replies.collect());
        let client = client(&server, 9);
        let mut input = CreateProjectInput::new("Gold", 30);
        input.name = "new-project".into();
        input.max_price = 1_000_000.0;
        let result = crate::testing::flow_check_scope(
            "catalogue selects and authorizes the storage order",
            &["storage.CreateProject"],
            None,
            client.create_project(&ctx, input),
        )
        .await;
        let failure = result.unwrap_err();
        let expected = if tainted_catalogue.is_some() { 9 } else { 10 };
        assert_eq!(server.requests(), expected, "order result: {failure:?}");
        if tainted_catalogue.is_some() {
            assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
        }
    }
}

const ACTIVE: &str = r#"{"success":true,"datas":[{"projectId":"project-1","projectName":"backups","regionId":"region-id-2","regionName":"HCM04","status":1,"enableAutoRenew":true,"autoRenewPeriod":1}]}"#;
const AUTO: &str = r#"{"code":200,"data":{"data":[{"artifactId":"project-1","artifactType":"object-storage","product":"vstorage","renewType":"AUTO-RENEW","billingType":"PREPAID","channel":0,"endBillingTime":1890000000123,"renewPeriod":1}]}}"#;
const ACCOUNT: &str = r#"{"code":200,"data":{"accountId":12580}}"#;
const ACCEPTED: &str = r#"{"code":200,"data":{"successAll":true,"errorAutoRenewResources":[]}}"#;
const REJECTED: &str = r#"{"code":200,"data":{"successAll":false,"errorAutoRenewResources":[]}}"#;

fn disable_renewal() -> PutProjectAutoRenewInput {
    PutProjectAutoRenewInput {
        project_id: "project-1".into(),
        region: String::new(),
        enabled: Some(false),
        period_months: None,
        max_price: 0.0,
    }
}

mod review;

#[tokio::test]
async fn storage_renewal_rechecks_rejection_before_reconciling() {
    let (ctx, _) = RequestContext::new();
    for (trace, expected) in [("ordinary", 7), (LATER, 5)] {
        let rejection = serde_json::json!({"code":200,"data":{"successAll":false,"errorAutoRenewResources":[],"trace":trace}});
        let replies = [ACTIVE, AUTO, ACCOUNT, &rejection.to_string(), ACTIVE, AUTO];
        let server = Server::start(
            std::iter::once(REGIONS)
                .chain(replies)
                .map(|body| response("200 OK", body))
                .collect(),
        );
        let failure = client(&server, 5)
            .put_project_auto_renew(&ctx, disable_renewal())
            .await
            .unwrap_err();
        assert_eq!(server.requests(), expected);
        assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
        assert_eq!(
            failure.error().api_error().unwrap().code(),
            "AutoRenewRejected"
        );
        assert!(!failure.partial().unwrap().changed);
    }
}

tokio::task_local! {
    static WRITE_DECODE_BUDGETS: std::cell::RefCell<Vec<bool>>;
    static ACK_CODE_DECODE_BUDGETS: std::cell::RefCell<Vec<bool>>;
}

pub(super) fn record_write_decode_budget() {
    let _ = WRITE_DECODE_BUDGETS.try_with(|budgets| {
        budgets
            .borrow_mut()
            .push(crate::wire::product::response::active_budget().is_some());
    });
}

pub(super) fn record_ack_code_decode_budget() {
    let _ = ACK_CODE_DECODE_BUDGETS.try_with(|budgets| {
        budgets
            .borrow_mut()
            .push(crate::wire::product::response::active_budget().is_some());
    });
}
