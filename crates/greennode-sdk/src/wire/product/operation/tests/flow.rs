use super::*;
use crate::testing::{FlowExemption, flow_check_scope};
use crate::wire::product::guard::{Guarded, ReceiptClass, SourceSet};
use crate::wire::strict_json::ShapeField;

struct Fixture {
    server: Server,
    base: crate::endpoint::Base,
    clients: sender::Clients,
    clock: TestClock,
    ctx: crate::RequestContext,
}

impl Fixture {
    fn new(replies: &[&[u8]]) -> Self {
        let server = Server::start(
            replies
                .iter()
                .map(|body| response("200 OK", body))
                .collect(),
        );
        let trust = || Trust::test(server.root_der.clone());
        Self {
            base: crate::endpoint::Base::parse(&server.origin).unwrap(),
            clients: sender::Clients {
                pooled: PooledClient::new(HeadLimit::Api, trust()).unwrap(),
                one_send: OneSendClient::new(HeadLimit::Api, trust()).unwrap(),
            },
            server,
            clock: TestClock::new(time::OffsetDateTime::UNIX_EPOCH),
            ctx: crate::RequestContext::new().0,
        }
    }

    fn runtime<'a>(&'a self, jitter: &'a mut (dyn FnMut() -> u64 + Send)) -> sender::Runtime<'a> {
        sender::Runtime {
            configured_credentials: None,
            client: &self.clients,
            clock: &self.clock,
            ctx: &self.ctx,
            deadline: self.clock.monotonic_now() + Duration::from_secs(5),
            sleeper: &Immediate,
            discovery: None,
            jitter,
        }
    }

    async fn producer(&self, evidence: &mut Evidence) -> sender::Response {
        let producer = Operation {
            id: "test.ListDatabaseEngineVersions",
            cap: 4 << 20,
            ..declaration()
        };
        execute_raw(
            self.runtime(&mut || 0),
            &self.base,
            &GuardOperation::new(producer),
            &Options::with_sources(&SourceSet::default()),
            &["producer"],
            &[],
            RouteAuth::Bearer(&Source(false, "toy-bearer")),
            bytes::Bytes::new(),
            evidence,
        )
        .await
        .unwrap()
    }

    #[allow(clippy::result_large_err)]
    async fn consumer(
        &self,
        operand: Operand<'_>,
        sources: &SourceSet,
        evidence: &mut Evidence,
    ) -> Result<(StatusCode, Example), crate::Failure<Example>> {
        let mut op = declaration();
        op.id = "test.consumer";
        op.template = "consumer/{}";
        let path = [match operand {
            Operand::Path(value) => value,
            _ => "independent",
        }];
        let query = match operand {
            Operand::Query(value) => vec![("filter", value)],
            _ => vec![],
        };
        let options = Options {
            headers: match operand {
                Operand::Header(value) => &[("region", value)],
                _ => &[],
            },
            ..Options::with_sources(sources)
        };
        let body = match operand {
            Operand::Body(value) => bytes::Bytes::copy_from_slice(value.as_bytes()),
            _ => bytes::Bytes::new(),
        };
        execute_with_evidence(
            self.runtime(&mut || 0),
            &self.base,
            &op,
            &options,
            &path,
            &query,
            &Source(false, "toy-bearer"),
            body,
            evidence,
        )
        .await
    }
}

#[derive(Clone, Copy)]
enum Operand<'a> {
    Path(&'a str),
    Query(&'a str),
    Header(&'a str),
    Body(&'a str),
}

fn producer_proof(reply: &sender::Response, evidence: &Evidence) -> Guarded<String> {
    let value: serde_json::Value = reply
        .decode_accepted_projection(|body| Ok(serde_json::from_slice(body).unwrap()))
        .unwrap();
    let id = value["id"].as_str().unwrap().to_owned();
    reply
        .clean_receipt()
        .unwrap()
        .guard_source(id, ReceiptClass::Ordinary, evidence)
        .unwrap()
}

#[tokio::test]
async fn flow_check_names_producing_response() {
    let cases = [
        Operand::Path("zone-493"),
        Operand::Query("zone space+é"),
        Operand::Query(r#"{"filters":[{"selected":"zone space+é"}]}"#),
        Operand::Query("MySQL"),
        Operand::Header("zone-493"),
        Operand::Body(r#"{"renamed":"zone-493"}"#),
        Operand::Body(r#"{"renamed":"n-1"}"#),
        Operand::Body(r#"{"renamed":"9007199254740993"}"#),
    ];
    let mut actual = Vec::new();
    for operand in cases {
        let peer = Fixture::new(&[
            r#"{"id":"zone-493","values":[{"uuid":"zone space+é","type":"MySQL","resourceId":9007199254740993,"associatedNetworks":["n-1"]}]}"#.as_bytes(),
            br#"{"id":"different","resourceId":9007199254740992}"#,
            br#"{"id":"final"}"#,
            br#"{"id":"final"}"#,
            br#"{"id":"final"}"#,
        ]);
        let result = flow_check_scope("flow_check_names_producing_response", &[], None, async {
            crate::RequestContext::with_response_screening(async {
                let mut evidence = Evidence::new();
                let reply = peer.producer(&mut evidence).await;
                let right = producer_proof(&reply, &evidence);
                let reply = peer.producer(&mut evidence).await;
                let wrong = producer_proof(&reply, &evidence);
                let mut result = Vec::new();
                for sources in [
                    &SourceSet::default(),
                    wrong.sources().unwrap(),
                    right.sources().unwrap(),
                ] {
                    let attempted = peer.consumer(operand, sources, &mut evidence).await;
                    let names_source = attempted.as_ref().err().is_some_and(|failure| {
                        failure.error().api_error().is_some_and(|api| {
                            api.operation() == "test.ListDatabaseEngineVersions"
                                && api.code() == "ResponseSourceCheck"
                        })
                    });
                    result.push((attempted.is_ok(), names_source, peer.server.requests()));
                }
                result
            })
            .await
        })
        .await;
        actual.push(result);
    }
    assert_eq!(
        actual,
        vec![vec![(false, true, 2), (false, true, 2), (true, false, 3)]; cases.len()]
    );
}

#[tokio::test]
async fn flow_check_rejects_skipped_raw_decode_record() {
    let peer = Fixture::new(&[br#"{"id":"zone-493"}"#]);
    let task = tokio::spawn(flow_check_scope(
        "skipped_raw_decode",
        &[],
        None,
        async move {
            crate::RequestContext::with_response_screening(async {
                let mut evidence = Evidence::new();
                let reply = peer.producer(&mut evidence).await;
                let body = reply.clean_receipt().unwrap();
                let decoded: Example = serde_json::from_slice(body.body()).unwrap();
                assert!(decoded.id == "zone-493");
                assert_eq!(peer.server.requests(), 1);
            })
            .await;
        },
    ));
    let failure = task
        .await
        .expect_err("the unrecorded raw response must fail the scope");
    let panic = failure.into_panic();
    let diagnostic = panic.downcast_ref::<String>().unwrap();
    assert!(diagnostic.contains("test.ListDatabaseEngineVersions has no response disposition"));
}

#[tokio::test]
async fn flow_check_rejects_unrecorded_projection_decode() {
    let peer = Fixture::new(&[br#"{"id":"zone-493"}"#]);
    let task = tokio::spawn(flow_check_scope(
        "unrecorded_projection_decode",
        &[],
        None,
        async move {
            crate::RequestContext::with_response_screening(async {
                let mut evidence = Evidence::new();
                let reply = peer.producer(&mut evidence).await;
                reply.decode_projection(|_| Ok(())).unwrap();
                assert_eq!(peer.server.requests(), 1);
            })
            .await;
        },
    ));
    let failure = task
        .await
        .expect_err("unrecorded projection must fail the scope");
    let panic = failure.into_panic();
    let diagnostic = panic.downcast_ref::<String>().unwrap();
    assert!(diagnostic.contains("test.ListDatabaseEngineVersions has no response disposition"));
}

#[tokio::test]
async fn flow_check_rejects_unfinished_deferred_decode() {
    let peer = Fixture::new(&[br#"{"id":"zone-493"}"#]);
    let task = tokio::spawn(flow_check_scope(
        "unfinished_deferred_decode",
        &[],
        None,
        async move {
            crate::RequestContext::with_response_screening(async {
                let mut evidence = Evidence::new();
                let reply = peer.producer(&mut evidence).await;
                reply.decode_deferred(|_| Ok(())).unwrap();
                assert_eq!(peer.server.requests(), 1);
            })
            .await;
        },
    ));
    let failure = task
        .await
        .expect_err("unfinished decode must fail the scope");
    let panic = failure.into_panic();
    let diagnostic = panic.downcast_ref::<String>().unwrap();
    assert!(diagnostic.contains("test.ListDatabaseEngineVersions has no response disposition"));
}

#[derive(Default, serde::Deserialize)]
#[cfg_attr(any(test, feature = "test-support"), derive(serde::Serialize))]
struct Typed {
    id: String,
    format: String,
}

impl Output for Typed {
    const SCHEMA: Shape<'static> = Shape::Object(&[
        ShapeField {
            name: "id",
            shape: Shape::Any,
        },
        ShapeField {
            name: "format",
            shape: Shape::Any,
        },
    ]);
}

#[derive(Default, serde::Deserialize, serde::Serialize)]
struct TypedDrop {
    id: String,
}

impl Output for TypedDrop {
    const SCHEMA: Shape<'static> = Shape::Object(&[
        ShapeField {
            name: "id",
            shape: Shape::Any,
        },
        ShapeField {
            name: "ignored",
            shape: Shape::Any,
        },
    ]);
}

#[tokio::test]
async fn typed_decode_ignores_schema_fields_dropped_by_decoder() {
    let peer = Fixture::new(&[
        br#"{"id":"zone-493","ignored":"independent-value"}"#,
        br#"{"id":"final"}"#,
        br#"{"id":"final"}"#,
    ]);
    let (independent, known) = flow_check_scope(
        "typed decoded projection",
        &[],
        None,
        crate::RequestContext::with_response_screening(async {
            let mut evidence = Evidence::new();
            let (_, value) = execute_with_evidence::<TypedDrop>(
                peer.runtime(&mut || 0),
                &peer.base,
                &declaration(),
                &Options::with_sources(&SourceSet::default()),
                &["producer"],
                &[],
                &Source(false, "toy-bearer"),
                bytes::Bytes::new(),
                &mut evidence,
            )
            .await
            .unwrap_or_else(|_| panic!("typed producer failed"));
            assert!(value.id == "zone-493");
            let independent = peer
                .consumer(
                    Operand::Path("independent-value"),
                    &SourceSet::default(),
                    &mut evidence,
                )
                .await;
            let known = peer
                .consumer(
                    Operand::Path("zone-493"),
                    &SourceSet::default(),
                    &mut evidence,
                )
                .await;
            (independent, known)
        }),
    )
    .await;
    assert_eq!(peer.server.requests(), 2);
    assert!(independent.is_ok());
    assert_eq!(
        known.unwrap_err().error().api_error().unwrap().code(),
        "ResponseSourceCheck"
    );
}

#[tokio::test]
async fn flow_check_exempts_one_independent_operand() {
    let mut observed = Vec::new();
    for reply in [
        br#"{"id":"zone-493","format":"application/json","unknown":"ignored-field-value"}"#
            .as_slice(),
        br#"{"id":"zone-719","format":"application/json"}"#,
    ] {
        let peer = Fixture::new(&[
            reply,
            br#"{"id":"final"}"#,
            br#"{"id":"final"}"#,
            br#"{"id":"final"}"#,
        ]);
        observed.push(
            flow_check_scope(
                "coincidental_value",
                &[],
                Some(FlowExemption {
                    operation: "test.consumer",
                    occurrence: 1,
                    slot: "path[0]",
                    value: "zone-493",
                }),
                async {
                    crate::RequestContext::with_response_screening(async {
                        let mut evidence = Evidence::new();
                        let (_, producer) = execute_with_evidence::<Typed>(
                            peer.runtime(&mut || 0),
                            &peer.base,
                            &declaration(),
                            &Options::with_sources(&SourceSet::default()),
                            &["producer"],
                            &[],
                            &Source(false, "toy-bearer"),
                            bytes::Bytes::new(),
                            &mut evidence,
                        )
                        .await
                        .unwrap_or_else(|_| panic!("typed producer failed"));
                        assert!(producer.id == "zone-493" || producer.id == "zone-719");
                        assert!(producer.format == "application/json");
                        let result = peer
                            .consumer(
                                Operand::Path("zone-493"),
                                &SourceSet::default(),
                                &mut evidence,
                            )
                            .await;
                        assert!(peer.server.heads()[1].starts_with(b"GET /consumer/zone-493 "));
                        let ignored = peer
                            .consumer(
                                Operand::Path("ignored-field-value"),
                                &SourceSet::default(),
                                &mut evidence,
                            )
                            .await;
                        let repeated = peer
                            .consumer(
                                Operand::Path("zone-493"),
                                &SourceSet::default(),
                                &mut evidence,
                            )
                            .await;
                        (
                            result.is_ok(),
                            ignored.is_ok(),
                            repeated.is_ok(),
                            peer.server.requests(),
                        )
                    })
                    .await
                },
            )
            .await,
        );
    }
    assert_eq!(observed, [(true, true, false, 3), (true, true, true, 4)]);
}

#[tokio::test]
async fn cache_flow_limits_apply_only_during_scoped_access() {
    use crate::wire::product::guard::CachedValue;

    let peer = Fixture::new(&[br#"{"ids":["first"]}"#]);
    let cache = crate::RequestContext::with_response_screening(async {
        let mut evidence = Evidence::new();
        let reply = peer.producer(&mut evidence).await;
        reply
            .decode_accepted_projection(|body| {
                Ok(serde_json::from_slice::<serde_json::Value>(body).unwrap())
            })
            .unwrap();
        let proof = reply
            .clean_receipt()
            .unwrap()
            .guard(())
            .unwrap()
            .into_cached_proof()
            .unwrap();
        CachedValue::new(
            (0..131_073)
                .map(|index| format!("item-value-{index}"))
                .collect::<Vec<_>>(),
            proof,
        )
    })
    .await;
    assert_eq!(cache.get().0.len(), 131_073);
    assert_eq!(peer.server.requests(), 1);
    let task = tokio::spawn(flow_check_scope(
        "cache_flow_limit",
        &[],
        None,
        async move {
            crate::RequestContext::with_response_screening(async {
                let _ = cache.get();
            })
            .await;
        },
    ));
    let failure = task
        .await
        .expect_err("scoped cache access must enforce the operand limit");
    let panic = failure.into_panic();
    let diagnostic = panic
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| panic.downcast_ref::<String>().map(String::as_str))
        .unwrap();
    assert!(diagnostic.contains("flow check response operand limit exceeded"));
}

#[tokio::test]
async fn clean_receipt_records_only_decoded_operands() {
    let peer = Fixture::new(&[
        br#"{"id":"zone-493","unused":"independent-value"}"#,
        br#"{"id":"final"}"#,
        br#"{"id":"final"}"#,
    ]);
    let observed = flow_check_scope("receipt projection", &[], None, async {
        crate::RequestContext::with_response_screening(async {
            let mut evidence = Evidence::new();
            let reply = peer.producer(&mut evidence).await;
            let receipt = reply.clean_receipt().unwrap();
            let id = receipt
                .decode(|body| {
                    let value: serde_json::Value = serde_json::from_slice(body).unwrap();
                    Ok::<_, Box<crate::Error>>(value["id"].as_str().unwrap().to_owned())
                })
                .unwrap();
            let proof = receipt
                .guard_source(id, ReceiptClass::Ordinary, &evidence)
                .unwrap();
            let independent = peer
                .consumer(
                    Operand::Path("independent-value"),
                    &SourceSet::default(),
                    &mut evidence,
                )
                .await;
            let declared = peer
                .consumer(
                    Operand::Path("zone-493"),
                    proof.sources().unwrap(),
                    &mut evidence,
                )
                .await;
            (
                independent.is_ok(),
                declared.is_ok(),
                peer.server.requests(),
            )
        })
        .await
    })
    .await;
    assert_eq!(observed, (true, true, 3));
}

#[tokio::test]
async fn cached_projection_registers_only_decoded_value_in_fresh_scope() {
    let peer = Fixture::new(&[
        br#"{"id":"z-1","unused":"independent-value"}"#,
        br#"{"id":"final"}"#,
        br#"{"id":"final"}"#,
    ]);
    let cache = crate::RequestContext::with_response_screening(async {
        let mut evidence = Evidence::new();
        let reply = peer.producer(&mut evidence).await;
        let decoded = reply
            .decode_accepted_projection(|body| {
                Ok(serde_json::from_slice::<serde_json::Value>(body).unwrap())
            })
            .unwrap();
        let id = decoded["id"].as_str().unwrap().to_owned();
        reply
            .clean_receipt()
            .unwrap()
            .guard_source(id, ReceiptClass::Ordinary, &evidence)
            .unwrap()
            .into_cached()
            .unwrap()
    })
    .await;
    let observed = flow_check_scope("cached projection", &[], None, async {
        crate::RequestContext::with_response_screening(async {
            let mut evidence = Evidence::new();
            let (id, proof) = cache.get();
            let missing = peer
                .consumer(Operand::Path(id), &SourceSet::default(), &mut evidence)
                .await;
            let after_missing = peer.server.requests();
            let independent = peer
                .consumer(
                    Operand::Path("independent-value"),
                    &SourceSet::default(),
                    &mut evidence,
                )
                .await;
            let sources = proof.sources(&evidence).unwrap();
            let declared = peer
                .consumer(Operand::Path(id), &sources, &mut evidence)
                .await;
            (
                missing.is_err(),
                after_missing,
                independent.is_ok(),
                declared.is_ok(),
                peer.server.requests(),
            )
        })
        .await
    })
    .await;
    assert_eq!(observed, (true, 1, true, true, 3));
}

#[tokio::test]
async fn missing_sources_are_detected_in_test_build() {
    let peer = Fixture::new(&[
        br#"{"id":"derived-zone-1"}"#,
        br#"{"id":"final"}"#,
        br#"{"id":"final"}"#,
    ]);
    let observed = flow_check_scope(
        "missing_sources_are_detected_in_test_build",
        &[],
        None,
        async {
            crate::RequestContext::with_response_screening(async {
                let mut evidence = Evidence::new();
                let reply = peer.producer(&mut evidence).await;
                let proof = producer_proof(&reply, &evidence);
                let missing = peer
                    .consumer(
                        Operand::Path("derived-zone-1"),
                        &SourceSet::default(),
                        &mut evidence,
                    )
                    .await;
                let detected = missing.as_ref().err().is_some_and(|failure| {
                    failure.error().api_error().is_some_and(|api| {
                        api.operation() == "test.ListDatabaseEngineVersions"
                            && api.code() == "ResponseSourceCheck"
                    })
                });
                let before_declared = peer.server.requests();
                let declared = peer
                    .consumer(
                        Operand::Path("derived-zone-1"),
                        proof.sources().unwrap(),
                        &mut evidence,
                    )
                    .await;
                (
                    missing.is_err(),
                    detected,
                    before_declared,
                    declared.is_ok(),
                    peer.server.requests(),
                )
            })
            .await
        },
    )
    .await;
    assert_eq!(observed, (true, true, 1, true, 2));
}

mod origin_tests;

#[tokio::test]
async fn secret_acknowledgement_serialization_does_not_expose_the_identifier() {
    let peer = Fixture::new(&[br#"{}"#]);
    crate::RequestContext::with_response_screening(async {
        let mut evidence = Evidence::new();
        let reply = peer.producer(&mut evidence).await;
        let _: serde_json::Value = reply
            .decode_accepted_projection(|body| Ok(serde_json::from_slice(body).unwrap()))
            .unwrap();
        let secret = crate::Secret::new("toy-ack-secret");
        let acknowledgement = reply
            .clean_receipt()
            .unwrap()
            .bind_secret_id(&secret)
            .unwrap();
        let serialized = serde_json::to_value(&acknowledgement).unwrap();
        assert!(serialized.get("id").is_none());
        let detached = acknowledgement.detach().unwrap();
        let attached = detached.attach(&evidence).unwrap();
        let serialized = serde_json::to_value(&attached).unwrap();
        assert!(serialized.get("id").is_none());
    })
    .await;
}
