use super::*;

use crate::{CredentialsProvider, Token};
use std::{
    future::Future,
    pin::Pin,
    sync::atomic::{AtomicUsize, Ordering},
};

struct Rotating(AtomicUsize, usize, &'static str);
impl CredentialsProvider for Rotating {
    fn token<'a>(
        &'a self,
        _: &'a RequestContext,
    ) -> Pin<Box<dyn Future<Output = Result<Token, Error>> + Send + 'a>> {
        let value = if self.0.fetch_add(1, Ordering::Relaxed) < self.1 {
            "initial-canary"
        } else {
            self.2
        };
        Box::pin(async move { Ok(Token::new(Secret::new(value), None)) })
    }

    fn invalidate<'a>(
        &'a self,
        _: &'a RequestContext,
        _: &'a Secret,
    ) -> Pin<Box<dyn Future<Output = Result<(), Error>> + Send + 'a>> {
        Box::pin(async { Ok(()) })
    }
}

fn rotating_history_client(server: &Server, rotates_at: usize, later: &'static str) -> Client {
    let config = Config::new(
        ConfigOptions::default()
            .with_region("hcm-3".into())
            .with_credentials_provider(Arc::new(Rotating(0.into(), rotates_at, later)))
            .with_endpoint_overrides(EndpointOverrides {
                billing: Some(server.origin.clone()),
                ..Default::default()
            }),
    )
    .unwrap();
    config
        .session()
        .set_test_product_root(server.root_der.clone());
    Client::new(&config)
}

#[tokio::test]
async fn walk_refuses_previous_rows_with_later_unicode_credentials() {
    const LATER: &str = "future-canary-ŋ";
    let first = payment_row(
        1,
        &format!("prefix {} suffix", crate::go_text::go_upper(LATER)),
    );
    let second = payment_row(2, "ordinary");
    let server = Server::start(vec![
        response("200 OK", page_body(1, 2, &first).as_bytes()),
        response("200 OK", page_body(2, 2, &second).as_bytes()),
    ]);
    let (ctx, _) = RequestContext::new();
    let client = rotating_history_client(&server, 1, LATER);
    let result = crate::testing::flow_check_scope(
        "billing history Unicode page",
        &[],
        None,
        client.list_payments(
            &ctx,
            ListPaymentsInput {
                all: true,
                ..payments()
            },
        ),
    )
    .await;
    assert_eq!(server.requests(), 1);
    assert!(result.unwrap_err().partial().is_none());
}

#[tokio::test]
async fn billing_history_rechecks_earlier_page_before_continuing() {
    let mut actual = Vec::new();
    let mut expected = Vec::new();
    for payment in [false, true] {
        for (note, requests) in [("future-page-bearer", 2), ("ordinary note", 3)] {
            let replies = (1..=3).map(|page| {
                let row = if payment {
                    payment_row(page, "ordinary")
                } else {
                    format!(r#"{{"transactionID":{page},"transactionType":2,"creditStatus":true,"transactionValue":5,"cumulativeValue":5,"sourceReference":null,"description":null,"userServiceReference":null,"invoiceId":null,"createTimeStamp":"2024-11-11T18:00:00+00:00"}}"#)
                };
                let mut body: serde_json::Value = serde_json::from_str(&page_body(page, 3, &row)).unwrap();
                if page == 1 {
                    body["data"]["content"][0]["unused"] = serde_json::json!(note);
                }
                response("200 OK", body.to_string().as_bytes())
            }).collect();
            let server = Server::start(replies);
            let client = rotating_history_client(&server, 2, "future-page-bearer");
            let (ctx, _) = RequestContext::new();
            let ids =
                crate::testing::flow_check_scope("billing history page chain", &[], None, async {
                    if payment {
                        client
                            .list_payments(
                                &ctx,
                                ListPaymentsInput {
                                    all: true,
                                    ..payments()
                                },
                            )
                            .await
                            .map(|output| {
                                output
                                    .items
                                    .into_iter()
                                    .map(|row| row.id)
                                    .collect::<Vec<_>>()
                            })
                            .map_err(|failure| failure.partial().is_none())
                    } else {
                        client
                            .list_transactions(
                                &ctx,
                                ListTransactionsInput {
                                    all: true,
                                    end_date: "2024-11-30".into(),
                                    size: 1,
                                    ..ListTransactionsInput::new("2024-11-01")
                                },
                            )
                            .await
                            .map(|output| {
                                output
                                    .items
                                    .into_iter()
                                    .map(|row| row.id)
                                    .collect::<Vec<_>>()
                            })
                            .map_err(|failure| failure.partial().is_none())
                    }
                })
                .await;
            actual.push((payment, server.requests(), ids));
            expected.push((
                payment,
                requests,
                if requests == 2 {
                    Err(true)
                } else {
                    Ok(vec![1, 2, 3])
                },
            ));
        }
    }
    assert_eq!(actual, expected);
}

#[tokio::test]
async fn guard_history_refuses_duplicate_or_folded_schema_keys() {
    let clean = page_body(1, 2, &payment_row(1, "ordinary"));
    let second = page_body(2, 2, &payment_row(2, "ordinary"));
    let mut actual = Vec::new();
    for body in [
        clean.replace(r#""number":1"#, r#""number":99,"number":1"#),
        clean.replace(r#""paymentID":1"#, r#""paymentID":99,"paymentId":1"#),
    ] {
        let server = Server::start(vec![
            response("200 OK", body.as_bytes()),
            response("200 OK", second.as_bytes()),
        ]);
        let client = client(&server, BEARER);
        let (ctx, _) = RequestContext::new();
        let result = client
            .list_payments(
                &ctx,
                ListPaymentsInput {
                    all: true,
                    ..payments()
                },
            )
            .await;
        actual.push((
            server.requests(),
            result
                .err()
                .is_some_and(|failure| failure.partial().is_none()),
        ));
        let server = Server::start(vec![response("200 OK", body.as_bytes())]);
        let standalone = super::client(&server, BEARER)
            .list_payments(&ctx, payments())
            .await
            .unwrap();
        assert_eq!(
            (server.requests(), standalone.page, standalone.items[0].id),
            (1, 1, 1)
        );
    }
    assert_eq!(actual, [(1, true), (1, true)]);
}

#[tokio::test]
async fn guard_history_rechecks_unicode_folded_derived_labels() {
    for (kind, requests) in [(1, 1), (2, 2)] {
        let replies = (1..=2).map(|page| {
            let row = format!(r#"{{"transactionID":{page},"transactionType":{kind},"creditStatus":true,"transactionValue":5,"cumulativeValue":5,"sourceReference":null,"description":null,"userServiceReference":null,"invoiceId":null,"createTimeStamp":"2024-11-11T18:00:00+00:00"}}"#);
            response("200 OK", page_body(page, 2, &row).as_bytes())
        }).collect();
        let server = Server::start(replies);
        let client = rotating_history_client(&server, 1, "PURCHAſE");
        let (ctx, _) = RequestContext::new();
        let result = client
            .list_transactions(
                &ctx,
                ListTransactionsInput {
                    all: true,
                    size: 1,
                    end_date: "2024-11-30".into(),
                    ..ListTransactionsInput::new("2024-11-01")
                },
            )
            .await;
        assert_eq!(server.requests(), requests, "transaction type {kind}");
        assert_eq!(result.is_ok(), kind == 2);
    }
}

#[tokio::test]
async fn standalone_history_ledger_ignores_unknown_fields() {
    let row = payment_row(71, "ordinary");
    let first = page_body(
        1,
        1,
        &row.replace(
            r#""paymentID":71"#,
            r#""paymentID":71,"ignored":"01/11/2024""#,
        ),
    );
    let second = page_body(1, 1, &row);
    let server = Server::start(vec![
        response("200 OK", first.as_bytes()),
        response("200 OK", second.as_bytes()),
    ]);
    let client = client(&server, BEARER);
    let (ctx, _) = RequestContext::new();
    let result = crate::testing::flow_check_scope(
        "standalone billing history projection",
        &[],
        None,
        RequestContext::with_response_screening(async {
            client.list_payments(&ctx, payments()).await?;
            client.list_payments(&ctx, payments()).await
        }),
    )
    .await;
    assert_eq!(server.requests(), 2);
    assert_eq!(result.unwrap().items[0].id, 71);
}

#[tokio::test]
async fn history_walk_preserves_validation_error_envelopes() {
    let mut actual = Vec::new();
    let mut expected = Vec::new();
    for payment in [false, true] {
        for (body, code) in [
            (r#"{"code":400,"data":[]}"#, "400"),
            (r#"{"code":"400","data":[]}"#, "400"),
            (r#"{"code":200,"code":400,"data":[]}"#, "InvalidResponse"),
            (r#"{"Code":400,"data":[]}"#, "InvalidResponse"),
        ] {
            let server = Server::start(vec![response("200 OK", body.as_bytes())]);
            let client = client(&server, BEARER);
            let (ctx, _) = RequestContext::new();
            let error = if payment {
                let failure = client
                    .list_payments(
                        &ctx,
                        ListPaymentsInput {
                            all: true,
                            ..payments()
                        },
                    )
                    .await
                    .unwrap_err();
                assert!(failure.partial().is_none());
                failure.into_parts().0
            } else {
                let failure = client
                    .list_transactions(
                        &ctx,
                        ListTransactionsInput {
                            all: true,
                            end_date: "2024-11-30".into(),
                            ..ListTransactionsInput::new("2024-11-01")
                        },
                    )
                    .await
                    .unwrap_err();
                assert!(failure.partial().is_none());
                failure.into_parts().0
            };
            let api = error.api_error().unwrap();
            actual.push((
                payment,
                server.requests(),
                api.status(),
                api.code().to_owned(),
            ));
            expected.push((payment, 1, Some(200), code.to_owned()));
        }
    }
    assert_eq!(actual, expected);
}

#[tokio::test]
async fn guard_history_checks_unknown_objects_in_success_envelopes() {
    let mut actual = Vec::new();
    let mut expected = Vec::new();
    for payment in [false, true] {
        for (keys, refused) in [
            (r#""x":1,"x":2"#, true),
            (r#""x":1,"X":2"#, true),
            (r#""x":1,"y":2"#, false),
        ] {
            let replies = (1..=2).map(|page| {
                let row = if payment {
                    payment_row(page, "ordinary")
                } else {
                    format!(r#"{{"transactionID":{page},"transactionType":2,"creditStatus":true,"transactionValue":5,"cumulativeValue":5,"sourceReference":null,"description":null,"userServiceReference":null,"invoiceId":null,"createTimeStamp":"2024-11-11T18:00:00+00:00"}}"#)
                };
                let mut body = page_body(page, 2, &row);
                if page == 1 {
                    body.insert_str(1, &format!(r#""meta":{{{keys}}},"#));
                }
                response("200 OK", body.as_bytes())
            }).collect();
            let server = Server::start(replies);
            let client = client(&server, BEARER);
            let (ctx, _) = RequestContext::new();
            let result = if payment {
                client
                    .list_payments(
                        &ctx,
                        ListPaymentsInput {
                            all: true,
                            ..payments()
                        },
                    )
                    .await
                    .map(|output| output.items.len())
                    .map_err(|failure| {
                        failure.partial().is_none()
                            && failure
                                .error()
                                .api_error()
                                .is_some_and(|api| api.code() == "InvalidResponse")
                    })
            } else {
                client
                    .list_transactions(
                        &ctx,
                        ListTransactionsInput {
                            all: true,
                            size: 1,
                            end_date: "2024-11-30".into(),
                            ..ListTransactionsInput::new("2024-11-01")
                        },
                    )
                    .await
                    .map(|output| output.items.len())
                    .map_err(|failure| {
                        failure.partial().is_none()
                            && failure
                                .error()
                                .api_error()
                                .is_some_and(|api| api.code() == "InvalidResponse")
                    })
            };
            actual.push((payment, server.requests(), result));
            expected.push(if refused {
                (payment, 1, Err(true))
            } else {
                (payment, 2, Ok(2))
            });
        }
    }
    assert_eq!(actual, expected);
}
