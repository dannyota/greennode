use super::{channel_writes::client, response, target};
use greennode_sdk::monitor::Client;
use greennode_sdk::monitor::{CreateLogProjectInput, DeleteLogProjectInput};
use greennode_sdk::testing::{Product, Server, with_write_loopback};
use greennode_sdk::{
    Config, ConfigOptions, CredentialsProvider, Error, ErrorClass, RequestContext, Secret, Token,
    WriteDispatch,
};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

const EMPTY: &str =
    r#"{"content":[],"currentPage":0,"pageSize":100,"totalPages":0,"totalElements":0}"#;
const CLASSES: &str = include_str!("../fixtures/monitor/remaining_log_classes.json");
const QUOTE: &str = include_str!("../fixtures/monitor/remaining_log_quote.json");

#[tokio::test]
async fn invalid_max_price_uses_baseline_diagnostic_before_requests() {
    let server = Server::start(vec![]);
    let (ctx, _) = RequestContext::new();
    let mut input = CreateLogProjectInput::new("Logs");
    input.max_price = f64::NAN;
    let failure = client(&server)
        .create_log_project(&ctx, input)
        .await
        .unwrap_err();
    assert_eq!(failure.error().class(), ErrorClass::InvalidInput);
    assert_eq!(
        failure.error().detail::<String>().map(String::as_str),
        Some(
            "vngcloud: invalid input: monitor.CreateLogProject requires MaxPrice a non-negative, finite number"
        )
    );
    assert_eq!(server.requests(), 0);
}

#[tokio::test]
async fn duplicate_log_project_uses_baseline_diagnostic() {
    let server = Server::start(vec![response(
        "200 OK",
        r#"{"content":[{"id":"project-1","name":"Logs"}],"currentPage":0,"pageSize":100,"totalPages":1,"totalElements":1}"#,
    )]);
    let (ctx, _) = RequestContext::new();
    let failure = client(&server)
        .create_log_project(&ctx, CreateLogProjectInput::new("Logs"))
        .await
        .unwrap_err();
    assert_eq!(
        failure.error().detail::<String>().map(String::as_str),
        Some(
            "vngcloud: invalid input: monitor.CreateLogProject requires Name a name not already used by a log project"
        )
    );
    assert_eq!(server.requests(), 1);
}

#[tokio::test]
async fn log_order_overflow_uses_baseline_diagnostic_before_price_request() {
    let server = Server::start(vec![response("200 OK", EMPTY), response("200 OK", CLASSES)]);
    let (ctx, _) = RequestContext::new();
    let mut input = CreateLogProjectInput::new("Logs");
    input.gb_per_day = i64::MAX;
    let failure = client(&server)
        .create_log_project(&ctx, input)
        .await
        .unwrap_err();
    assert_eq!(
        failure.error().detail::<String>().map(String::as_str),
        Some(
            "vngcloud: invalid input: monitor.CreateLogProject GBPerDay and RetentionDays produce an overflowing quantity"
        )
    );
    assert_eq!(server.requests(), 2);
}

#[tokio::test]
async fn guarded_log_project_lookup_passes_the_ordinary_receipt_limit() {
    let mut responses: Vec<_> = (0..513)
        .map(|page| {
            response(
                "200 OK",
                &format!(r#"{{"content":[{{"id":"other-{page}","name":"Different"}}],"currentPage":{page},"pageSize":100,"totalPages":513,"totalElements":513}}"#),
            )
        })
        .collect();
    responses.extend([
        response("200 OK", CLASSES),
        response("200 OK", QUOTE),
        response("201 Created", r#"{"orderId":4001}"#),
    ]);
    let server = Server::start(responses);
    let (ctx, _) = RequestContext::new();
    let mut input = CreateLogProjectInput::new("Logs");
    input.max_price = 5.0;
    input.no_wait = true;
    let result = client(&server).create_log_project(&ctx, input).await;
    assert_eq!(server.requests(), 516);
    assert!(result.is_ok_and(|out| out.order_id == "4001"));
}

#[tokio::test]
async fn log_order_releases_preflight_page_slots_before_confirmation() {
    let mut responses: Vec<_> = (0..1000).map(|page| {
        let body = serde_json::json!({"content":[{"id":format!("other-{page}"),"name":"Different"}],
            "currentPage":page,"pageSize":100,"totalPages":1000,"totalElements":1000});
        response("200 OK", &body.to_string())
    }).collect();
    responses.extend([
        response("200 OK", CLASSES),
        response("200 OK", QUOTE),
        response("201 Created", r#"{"orderId":4001}"#),
        response("200 OK", r#"{"content":[{"id":"project-1","name":"Logs","status":"ACTIVE"}],"currentPage":0,"pageSize":100,"totalPages":1,"totalElements":1}"#),
    ]);
    let server = Server::start(responses);
    let (ctx, _) = RequestContext::new();
    let mut input = CreateLogProjectInput::new("Logs");
    input.max_price = 5.0;
    let result = client(&server).create_log_project(&ctx, input).await;
    assert_eq!(server.requests(), 1004);
    assert_eq!(result.unwrap().log_project.id, "project-1");
}

#[tokio::test]
async fn log_order_uses_the_exact_body_that_was_priced() {
    let server = Server::start(vec![
        response("200 OK", EMPTY),
        response("200 OK", CLASSES),
        response("200 OK", QUOTE),
        response("201 Created", r#"{"orderId":4001,"paymentUrl":"withheld"}"#),
    ]);
    let (ctx, _) = RequestContext::new();
    let mut input = CreateLogProjectInput::new("Logs");
    input.max_price = 5.0;
    input.no_wait = true;
    let output = client(&server)
        .create_log_project(&ctx, input)
        .await
        .unwrap();
    assert_eq!(output.order_id, "4001");
    assert!(output.log_project.id.is_empty());
    let bodies = server.bodies();
    assert!(bodies[2] == bodies[3]);
    assert_eq!(
        target(&server.heads()[2]).path(),
        "/billing-api/v2/log/prices/created-price"
    );
    assert_eq!(
        target(&server.heads()[3]).path(),
        "/billing-api/v2/log/quotas"
    );
}

#[tokio::test]
async fn log_order_above_price_sends_nothing_and_ambiguous_order_never_retries() {
    let (ctx, _) = RequestContext::new();
    let mut input = CreateLogProjectInput::new("Logs");
    input.no_wait = true;
    let server = Server::start(vec![
        response("200 OK", EMPTY),
        response("200 OK", CLASSES),
        response("200 OK", QUOTE),
    ]);
    let failure = client(&server)
        .create_log_project(&ctx, input.clone())
        .await
        .unwrap_err();
    assert_eq!(failure.error().class(), ErrorClass::PriceAboveMax);
    assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
    assert_eq!(server.requests(), 3);
    input.max_price = 5.0;
    let server = Server::start(vec![
        response("200 OK", EMPTY),
        response("200 OK", CLASSES),
        response("200 OK", QUOTE),
        response("503 Service Unavailable", "{}"),
        response("201 Created", "{}"),
    ]);
    let failure = client(&server)
        .create_log_project(&ctx, input)
        .await
        .unwrap_err();
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    assert_eq!(server.requests(), 4);
}

#[tokio::test]
async fn log_project_purge_after_a_missing_live_resource_uses_the_trash_route() {
    let server = Server::start(vec![
        response("404 Not Found", "{}"),
        response("204 No Content", ""),
    ]);
    let (ctx, _) = RequestContext::new();
    let mut input = DeleteLogProjectInput::new("project-1");
    input.purge = true;
    input.no_wait = true;
    client(&server)
        .delete_log_project(&ctx, input)
        .await
        .unwrap();
    let heads = server.heads();
    assert!(heads[0].starts_with(b"DELETE /billing-api/v1/log/quotas/project-1 "));
    assert!(heads[1].starts_with(b"DELETE /billing-api/v1/trash/log/quotas/project-1 "));
}

struct PurgeBearer(AtomicUsize);

impl CredentialsProvider for PurgeBearer {
    fn token<'a>(
        &'a self,
        _: &'a RequestContext,
    ) -> Pin<Box<dyn Future<Output = Result<Token, Error>> + Send + 'a>> {
        let token = if self.0.fetch_add(1, Ordering::SeqCst) == 0 {
            "toy-delete-bearer"
        } else {
            "toy-purge-bearer"
        };
        Box::pin(async move { Ok(Token::new(Secret::new(token), None)) })
    }

    fn invalidate<'a>(
        &'a self,
        _: &'a RequestContext,
        _: &'a Secret,
    ) -> Pin<Box<dyn Future<Output = Result<(), Error>> + Send + 'a>> {
        Box::pin(async { Ok(()) })
    }
}

#[tokio::test]
async fn log_project_purge_rechecks_the_missing_delete_reply_against_its_own_bearer() {
    for reflected in [false, true] {
        let missing = if reflected {
            r#"{"trace":"toy-purge-bearer"}"#
        } else {
            r#"{"trace":"unrelated"}"#
        };
        let server = Server::start(vec![
            response("404 Not Found", missing),
            response("204 No Content", ""),
        ]);
        let options = ConfigOptions::default()
            .with_region("hcm-3".into())
            .with_credentials_provider(Arc::new(PurgeBearer(AtomicUsize::new(0))));
        let client = Client::new(
            &Config::new(with_write_loopback(Product::Monitor, options, &server)).unwrap(),
        );
        let (ctx, _) = RequestContext::new();
        let mut input = DeleteLogProjectInput::new("project-1");
        input.purge = true;
        input.no_wait = true;
        let result = client.delete_log_project(&ctx, input).await;
        assert_eq!(result.is_ok(), !reflected);
        if let Err(failure) = result {
            assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
        }
        assert_eq!(server.requests(), if reflected { 1 } else { 2 });
    }
}

#[tokio::test]
async fn name_lookup_refuses_a_lone_nested_status_alias() {
    let row = include_str!("../fixtures/monitor/remaining_log_project.json")
        .replace("\"status\"", "\"Status\"");
    let page = format!(
        r#"{{"content":[{}],"currentPage":0,"pageSize":100,"totalPages":1,"totalElements":1}}"#,
        row
    );
    let server = Server::start(vec![response("200 OK", &page)]);
    let (ctx, _) = RequestContext::new();
    let failure = client(&server)
        .create_log_project(&ctx, CreateLogProjectInput::new("Project"))
        .await
        .unwrap_err();
    assert_eq!(
        failure.error().api_error().map(|error| error.code()),
        Some("InvalidResponse")
    );
    assert_eq!(server.requests(), 1);
}

#[tokio::test]
async fn retained_project_is_screened_against_bearer_from_later_page() {
    use super::quota_writes::{DispatchBearer, with_dispatch_bearer};
    let page = |current, row| {
        format!(
            r#"{{"content":[{row}],"currentPage":{current},"pageSize":100,"totalPages":2,"totalElements":2}}"#
        )
    };
    let server = Server::start(vec![
        response("200 OK", EMPTY),
        response("200 OK", CLASSES),
        response("200 OK", QUOTE),
        response("201 Created", r#"{"orderId":4001,"paymentUrl":null}"#),
        response(
            "200 OK",
            &page(
                0,
                r#"{"id":"project-1","name":"Logs","status":"ACTIVE","description":"fixture-later-bearer"}"#,
            ),
        ),
        response(
            "200 OK",
            &page(
                1,
                r#"{"id":"project-2","name":"Another","status":"ACTIVE"}"#,
            ),
        ),
    ]);
    let source = std::sync::Arc::new(DispatchBearer::changing_at(5, "fixture-later-bearer"));
    let client = with_dispatch_bearer(&server, source);
    let (ctx, _) = RequestContext::new();
    let mut input = CreateLogProjectInput::new("Logs");
    input.max_price = 5.0;
    let Err(failure) = client.create_log_project(&ctx, input).await else {
        panic!("retained project failed credential screening");
    };
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    assert_eq!(
        failure.error().api_error().map(|error| error.code()),
        Some("InvalidResponse")
    );
    assert_eq!(server.requests(), 5);
}

#[tokio::test]
async fn failed_project_settlement_withholds_a_retained_encoded_id() {
    use super::quota_writes::{DispatchBearer, with_dispatch_bearer};
    let server = Server::start(vec![
        response("200 OK", EMPTY),
        response("200 OK", CLASSES),
        response("200 OK", QUOTE),
        response("201 Created", r#"{"orderId":4001,"paymentUrl":null}"#),
        response(
            "200 OK",
            r#"{"content":[{"id":"prefixYWJjsuffix","name":"Logs","status":"CREATING"}],"currentPage":0,"pageSize":100,"totalPages":1,"totalElements":1}"#,
        ),
        response("403 Forbidden", "{}"),
    ]);
    let client = with_dispatch_bearer(
        &server,
        std::sync::Arc::new(DispatchBearer::changing_at(5, "abc")),
    );
    let (ctx, _) = RequestContext::new();
    let mut input = CreateLogProjectInput::new("Logs");
    input.max_price = 5.0;
    let failure = client.create_log_project(&ctx, input).await.unwrap_err();
    assert!(failure.error().has_class(ErrorClass::NotSettled));
    assert!(failure.partial().is_none());
    assert_eq!(server.requests(), 5);
}

#[tokio::test]
async fn unfinished_credential_observation_withholds_project_partial() {
    use super::quota_writes::{DispatchBearer, with_dispatch_bearer};
    let server = Server::start(vec![
        response("200 OK", EMPTY),
        response("200 OK", CLASSES),
        response("200 OK", QUOTE),
        response("201 Created", r#"{"orderId":4001,"paymentUrl":null}"#),
        response(
            "200 OK",
            r#"{"content":[{"id":"project-1","name":"Logs","status":"CREATING"}],"currentPage":0,"pageSize":100,"totalPages":1,"totalElements":1}"#,
        ),
    ]);
    let client = with_dispatch_bearer(
        &server,
        std::sync::Arc::new(DispatchBearer::changing_at(5, "")),
    );
    let (ctx, _) = RequestContext::new();
    let mut input = CreateLogProjectInput::new("Logs");
    input.max_price = 5.0;
    let failure = client.create_log_project(&ctx, input).await.unwrap_err();
    assert!(failure.partial().is_none());
    assert_eq!(server.requests(), 5);
}

#[tokio::test]
async fn retention_errors_screen_both_day_and_option_counts() {
    use super::quota_writes::{DispatchBearer, with_dispatch_bearer};
    let mut classes: serde_json::Value = serde_json::from_str(CLASSES).unwrap();
    let retention = classes[0]["config"]["retentions"][0].clone();
    classes[0]["config"]["retentions"] = serde_json::Value::Array(vec![retention; 17]);
    for (days, catalog) in [(17, CLASSES.to_owned()), (0, classes.to_string())] {
        let server = Server::start(vec![
            response("200 OK", EMPTY),
            response("200 OK", &catalog),
        ]);
        let client = with_dispatch_bearer(
            &server,
            std::sync::Arc::new(DispatchBearer::changing_at(1, "17")),
        );
        let (ctx, _) = RequestContext::new();
        let mut input = CreateLogProjectInput::new("Logs");
        input.retention_days = days;
        let failure = client.create_log_project(&ctx, input).await.unwrap_err();
        assert!(failure.error().has_class(ErrorClass::InvalidInput));
        assert!(
            failure
                .error()
                .detail::<String>()
                .is_none_or(|message| !message.contains("17"))
        );
        assert_eq!(server.requests(), 2);
    }
}

#[tokio::test]
async fn invalid_class_diagnostic_is_screened_after_go_quoting() {
    use super::quota_writes::{DispatchBearer, with_dispatch_bearer};
    let server = Server::start(vec![response("200 OK", EMPTY), response("200 OK", CLASSES)]);
    let client = with_dispatch_bearer(
        &server,
        std::sync::Arc::new(DispatchBearer::changing_at(1, r#"Missing\nTier"#)),
    );
    let (ctx, _) = RequestContext::new();
    let mut input = CreateLogProjectInput::new("Logs");
    input.class = "Missing\nTier".into();
    let failure = client.create_log_project(&ctx, input).await.unwrap_err();
    assert!(failure.error().has_class(ErrorClass::InvalidInput));
    assert!(
        failure
            .error()
            .detail::<String>()
            .is_none_or(|message| !message.contains(r#"Missing\nTier"#))
    );
    assert_eq!(server.requests(), 2);
}

#[tokio::test]
async fn log_order_requires_a_clean_acknowledgement_even_without_an_id() {
    let server = Server::start(vec![
        response("200 OK", EMPTY),
        response("200 OK", CLASSES),
        response("200 OK", QUOTE),
        response("201 Created", r#"{"ignored":"toy-management"}"#),
    ]);
    let (ctx, _) = RequestContext::new();
    let mut input = CreateLogProjectInput::new("Logs");
    input.max_price = 5.0;
    input.no_wait = true;
    let outcome = client(&server).create_log_project(&ctx, input).await;
    let Err(failure) = outcome else {
        panic!("an unclean acknowledgement confirmed an order");
    };
    assert!(failure.error().has_class(ErrorClass::NotSettled));
    assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
    assert_eq!(server.requests(), 4);
}

#[tokio::test]
async fn log_order_returns_decimal_order_reference() {
    let server = Server::start(vec![
        response("200 OK", EMPTY),
        response("200 OK", CLASSES),
        response("200 OK", QUOTE),
        response("201 Created", r#"{"orderId":4001.0}"#),
    ]);
    let (ctx, _) = RequestContext::new();
    let mut input = CreateLogProjectInput::new("Logs");
    input.max_price = 5.0;
    input.no_wait = true;
    let output = client(&server)
        .create_log_project(&ctx, input)
        .await
        .unwrap();
    assert_eq!(output.order_id, "4001.0");
    assert_eq!(server.requests(), 4);
}
