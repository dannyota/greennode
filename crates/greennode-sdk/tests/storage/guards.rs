use super::*;

#[tokio::test]
async fn discovery_cannot_seed_management_with_an_incomplete_region_list() {
    use greennode_sdk::storage::ListStoragePricesInput;
    for suffix in [r#", "data":[]"#, r#", "isNext":null"#] {
        let bad = format!(
            r#"{{"success":true,"datas":[{{"regionId":"wrong-region","regionName":"HCM04"}}]{suffix}}}"#
        );
        let server = Server::start(vec![
            response(&bad),
            response(REGIONS),
            response(CREATED_KEY),
        ]);
        let client = client(&server);
        let (ctx, _) = RequestContext::new();
        let result = client
            .list_storage_prices(&ctx, ListStoragePricesInput::default())
            .await;
        assert!(result.is_err(), "incomplete region list was accepted");
        assert_eq!(server.requests(), 1);
        assert!(
            client
                .create_s3_key(&ctx, CreateS3KeyInput::new("project-1"))
                .await
                .is_ok()
        );
        assert_eq!(server.requests(), 3);
        let heads = server.heads();
        assert!(
            heads[2]
                .windows(b"region: region-id-2".len())
                .any(|section| section == b"region: region-id-2")
        );
    }
}

#[tokio::test]
async fn zero_monthly_purchase_id_never_reaches_price_or_order() {
    let mut types: serde_json::Value = serde_json::from_str(PROJECT_TYPES).unwrap();
    for kind in types["datas"].as_array_mut().unwrap() {
        for resource in kind["billableResources"]
            .as_array_mut()
            .into_iter()
            .flatten()
        {
            if resource["purchaseTypeId"] == 4 {
                resource["purchaseTypeId"] = 0.into();
            }
        }
    }
    let monthly =
        r#"{"success":true,"datas":[{"id":0,"name":"Normal","title":"Pay monthly","status":1}]}"#;
    for create in [false, true] {
        let mut replies = if create {
            catalog_replies(&[EMPTY, GOLD_QUOTE, ACCEPTED])
        } else {
            catalog_replies(&[GOLD_QUOTE])
        };
        replies[1] = response(&types.to_string());
        replies[2] = response(monthly);
        let server = Server::start(replies);
        let (ctx, _) = RequestContext::new();
        let client = client(&server);
        let mut input = CreateProjectInput::new("Gold", 30);
        input.name = "backups".into();
        input.max_price = 30_000.0;
        let error = if create {
            let Err(failure) = client.create_project(&ctx, input).await else {
                panic!("zero purchase ID was accepted");
            };
            failure.into_parts().0
        } else {
            let Err(failure) = client.quote_create_project(&ctx, input).await else {
                panic!("zero purchase ID was accepted");
            };
            failure.into_parts().0
        };
        assert!(error.has_identity(ErrorClass::InvalidInput));
        assert_eq!(server.requests(), 7);
    }
}

#[tokio::test]
async fn key_create_controls_ordinary_delivery_when_ack_diagnostics_reflect_the_issued_value() {
    for field in ["errorMsg", "code"] {
        let mut body: serde_json::Value = serde_json::from_str(CREATED_KEY).unwrap();
        body[field] = "toy-issued-secret".into();
        let server = Server::start(vec![response(REGIONS), response(&body.to_string())]);
        let (ctx, _) = RequestContext::new();
        let Err(failure) = client(&server)
            .create_s3_key(&ctx, CreateS3KeyInput::new("project-1"))
            .await
        else {
            panic!("reflected acknowledgement was accepted");
        };
        assert!(failure.error().has_identity(ErrorClass::NotSettled));
        assert!(failure.partial().is_none());
        assert!(greennode_sdk::storage::issued_s3_key_secret(&failure).is_some());
        assert_eq!(server.requests(), 2);
    }
}

#[tokio::test]
async fn price_discovery_stops_after_http_auth_or_throttle_exhaustion() {
    use greennode_sdk::storage::ListStoragePricesInput;
    for (status, attempts) in [("401 Unauthorized", 2), ("429 Too Many Requests", 4)] {
        let mut replies = catalog_replies(&[]);
        replies.extend((0..attempts).map(|_| status_response(status, "{}")));
        replies.push(response(ARCHIVE_QUOTE));
        let server = Server::start(replies);
        let options = ConfigOptions::default()
            .with_region("hcm-3".into())
            .with_credentials_provider(Arc::new(StorageRefresh(AtomicBool::new(false))));
        let options =
            greennode_sdk::testing::with_clock(options, greennode_sdk::testing::retry_clock());
        let client = Client::new(
            &Config::new(with_product_loopback(Product::Storage, options, &server)).unwrap(),
        );
        let (ctx, _) = RequestContext::new();
        let failure = client
            .list_storage_prices(
                &ctx,
                ListStoragePricesInput {
                    allow_partial: true,
                    ..Default::default()
                },
            )
            .await
            .unwrap_err();
        assert_eq!(failure.error().class(), ErrorClass::DiscoveryIncomplete);
        assert_eq!(server.requests(), 7 + attempts);
        assert_eq!(failure.partial().unwrap().metadata.failures.len(), 1);
    }
}

#[tokio::test]
async fn price_discovery_keeps_completed_quotes_after_context_expiry() {
    use greennode_sdk::storage::ListStoragePricesInput;
    use greennode_sdk::{Clock, TestClock};
    use std::time::Duration;

    for cause in [ErrorClass::Cancelled, ErrorClass::DeadlineExceeded] {
        let clock = TestClock::new(time::OffsetDateTime::UNIX_EPOCH);
        let deadline = Duration::from_secs(30);
        let (received, waiting) = tokio::sync::oneshot::channel();
        let mut replies = catalog_replies(&[GOLD_QUOTE]);
        replies.push(Response::StallBeforeHead(received));
        let server = Server::start(replies);
        let options = ConfigOptions::default()
            .with_region("hcm-3".into())
            .with_static_token(Secret::new("toy-storage-token"));
        let clock_for_requests = greennode_sdk::testing::clock_advancing_on_sleep(
            clock.clone(),
            Duration::from_millis(500),
        );
        let options = greennode_sdk::testing::with_clock(options, Arc::new(clock_for_requests));
        let client = Client::new(
            &Config::new(with_product_loopback(Product::Storage, options, &server)).unwrap(),
        );
        let (ctx, cancel) = RequestContext::new();
        let ctx = ctx.child_with_deadline(clock.monotonic_now() + deadline);
        let (result, ()) = tokio::join!(
            client.list_storage_prices(
                &ctx,
                ListStoragePricesInput {
                    allow_partial: true,
                    ..Default::default()
                }
            ),
            async {
                waiting.await.unwrap();
                if cause == ErrorClass::Cancelled {
                    cancel.cancel();
                } else {
                    clock.advance(deadline);
                }
            }
        );
        let failure = result.unwrap_err();
        assert_eq!(failure.error().class(), ErrorClass::DiscoveryIncomplete);
        assert!(failure.error().has_class(cause));
        let partial = failure.partial().unwrap();
        assert!(
            partial
                .items
                .iter()
                .any(|item| item.price.status == "quoted")
        );
        assert_eq!(partial.metadata.failures.len(), 1);
        assert_eq!(server.requests(), 9);
    }
}

#[tokio::test]
async fn discovery_rejects_missing_region_list_and_preserves_cached_rows() {
    use greennode_sdk::storage::ListStoragePricesInput;

    let server = Server::start(vec![
        response(REGIONS),
        response(PROJECTS),
        response(r#"{"success":true}"#),
        response(PROJECTS),
    ]);
    let client = client(&server);
    let (ctx, _) = RequestContext::new();
    client
        .list_projects(&ctx, ListProjectsInput::default())
        .await
        .unwrap();
    let failure = client
        .list_storage_prices(
            &ctx,
            ListStoragePricesInput {
                region: "DAD01".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    assert!(
        failure
            .error()
            .api_error()
            .is_some_and(|api| api.code() == "InvalidResponse")
    );
    client
        .list_projects(&ctx, ListProjectsInput::default())
        .await
        .unwrap();
    assert_eq!(server.requests(), 4);
}

#[tokio::test]
async fn region_misses_preserve_cached_rows_for_discovery_and_management() {
    use greennode_sdk::storage::ListStoragePricesInput;

    let unrelated = r#"{"success":true,"datas":[{"regionId":"region-hue","regionName":"HUE01"}]}"#;
    for discovery in [true, false] {
        let server = Server::start(vec![
            response(REGIONS),
            response(PROJECTS),
            response(unrelated),
            response(PROJECTS),
        ]);
        let client = client(&server);
        let (ctx, _) = RequestContext::new();
        client
            .list_projects(&ctx, ListProjectsInput::default())
            .await
            .unwrap();
        let region = "DAD01".into();
        if discovery {
            let failure = client
                .list_storage_prices(
                    &ctx,
                    ListStoragePricesInput {
                        region,
                        ..Default::default()
                    },
                )
                .await
                .unwrap_err();
            assert!(failure.error().has_identity(ErrorClass::InvalidInput));
        } else {
            let failure = client
                .list_projects(&ctx, ListProjectsInput { region })
                .await
                .unwrap_err();
            assert!(failure.error().has_identity(ErrorClass::InvalidInput));
        }
        assert!(
            client
                .list_projects(&ctx, ListProjectsInput::default())
                .await
                .is_ok(),
            "region miss replaced the previous catalogue"
        );
        assert_eq!(server.requests(), 4);
    }
}

struct RowExpiryClock {
    clock: greennode_sdk::TestClock,
    pacing: Box<dyn greennode_sdk::Clock>,
    response_bodies: std::sync::atomic::AtomicUsize,
    wall_calls_after_last_body: std::sync::atomic::AtomicUsize,
    row_checks: std::sync::atomic::AtomicUsize,
    trigger: usize,
    cancel: Option<greennode_sdk::CancelHandle>,
}

impl greennode_sdk::Clock for RowExpiryClock {
    fn utc_now(&self) -> time::OffsetDateTime {
        if self.response_bodies.load(Ordering::Relaxed) == 7 {
            self.wall_calls_after_last_body
                .fetch_add(1, Ordering::Relaxed);
        }
        self.clock.utc_now()
    }

    fn monotonic_now(&self) -> tokio::time::Instant {
        if self.wall_calls_after_last_body.load(Ordering::Relaxed) == 2
            && self.row_checks.fetch_add(1, Ordering::Relaxed) == self.trigger
        {
            if let Some(cancel) = &self.cancel {
                cancel.cancel();
            } else {
                self.clock.advance(std::time::Duration::from_secs(60));
            }
        }
        self.clock.monotonic_now()
    }

    fn sleep_until(
        &self,
        deadline: tokio::time::Instant,
    ) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        self.pacing.sleep_until(deadline)
    }

    fn response_body_started(&self) {
        self.response_bodies.fetch_add(1, Ordering::Relaxed);
    }
}

async fn inapplicable_rows_after_interruption(
    trigger: usize,
    cause: ErrorClass,
    expected_rows: usize,
) {
    use greennode_sdk::storage::ListStoragePricesInput;
    use greennode_sdk::{Clock, TestClock};
    use std::time::Duration;

    let (ctx, cancel) = RequestContext::new();
    let clock = TestClock::new(time::OffsetDateTime::UNIX_EPOCH);
    let ctx = ctx.child_with_deadline(clock.monotonic_now() + Duration::from_secs(60));
    let clock = RowExpiryClock {
        pacing: Box::new(greennode_sdk::testing::clock_advancing_on_sleep(
            clock.clone(),
            Duration::from_millis(500),
        )),
        clock,
        response_bodies: 0.into(),
        wall_calls_after_last_body: 0.into(),
        row_checks: 0.into(),
        trigger,
        cancel: (cause == ErrorClass::Cancelled).then_some(cancel),
    };
    let server = Server::start(catalog_replies(&[]));
    let options = ConfigOptions::default()
        .with_region("hcm-3".into())
        .with_static_token(Secret::new("toy-storage-token"));
    let options = greennode_sdk::testing::with_clock(options, Arc::new(clock));
    let client = Client::new(
        &Config::new(with_product_loopback(Product::Storage, options, &server)).unwrap(),
    );
    let failure = client
        .list_storage_prices(
            &ctx,
            ListStoragePricesInput {
                allow_partial: true,
                quota_gb: 1,
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    assert_eq!(failure.error().class(), ErrorClass::DiscoveryIncomplete);
    assert!(failure.error().has_identity(cause));
    let partial = failure.partial().unwrap();
    assert_eq!(partial.items.len(), expected_rows);
    assert!(
        partial
            .items
            .iter()
            .all(|row| row.price.status == "inapplicable")
    );
    assert_eq!(partial.metadata.failures.len(), 1);
    assert_eq!(server.requests(), 7);
}

#[tokio::test]
async fn price_discovery_retains_rows_after_cancellation_during_row_construction() {
    inapplicable_rows_after_interruption(1, ErrorClass::Cancelled, 1).await;
}

#[tokio::test]
async fn price_discovery_retains_rows_when_the_next_row_budget_check_expires() {
    inapplicable_rows_after_interruption(2, ErrorClass::DeadlineExceeded, 1).await;
}

#[tokio::test]
async fn price_discovery_retains_rows_when_the_next_inapplicable_note_check_expires() {
    inapplicable_rows_after_interruption(3, ErrorClass::DeadlineExceeded, 1).await;
}

#[tokio::test]
async fn price_discovery_retains_rows_when_zero_quote_preflight_expires() {
    inapplicable_rows_after_interruption(4, ErrorClass::DeadlineExceeded, 2).await;
}
