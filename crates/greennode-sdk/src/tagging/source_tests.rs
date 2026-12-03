use super::*;
use crate::testing::flow_check_scope;
use crate::wire::product::{evidence::Evidence, exit, guard::Guarded};
use crate::wire::test_server::{Response, Server};
use crate::{ConfigOptions, CredentialsProvider, EndpointOverrides, Secret, Token};
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};

const EARLY: &str = "toy-tagging-early-bearer";
const LATE: &str = "toy-tagging-late-bearer";

struct Sequence {
    tokens: Vec<&'static str>,
    next: AtomicUsize,
}

impl Sequence {
    fn new(tokens: Vec<&'static str>) -> Arc<Self> {
        Arc::new(Self {
            tokens,
            next: AtomicUsize::new(0),
        })
    }
}

impl CredentialsProvider for Sequence {
    fn token<'a>(
        &'a self,
        _: &'a RequestContext,
    ) -> Pin<Box<dyn Future<Output = Result<Token, Error>> + Send + 'a>> {
        Box::pin(async move {
            let index = self.next.fetch_add(1, Ordering::SeqCst);
            let value = self
                .tokens
                .get(index)
                .or_else(|| self.tokens.last())
                .copied()
                .unwrap_or(EARLY);
            Ok(Token::new(Secret::new(value), None))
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

fn http_response(body: &str) -> Response {
    Response::Http {
        status: "200 OK".into(),
        headers: vec![("Content-Length".into(), body.len().to_string())],
        body: body.as_bytes().to_vec(),
    }
}

fn client_with_tokens(server: &Server, tokens: Vec<&'static str>) -> Client {
    let config = Config::new(
        ConfigOptions::default()
            .with_region("hcm-3".into())
            .with_project_id("project-1".into())
            .with_credentials_provider(Sequence::new(tokens))
            .with_endpoint_overrides(EndpointOverrides {
                vserver: Some(server.origin.clone()),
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
async fn unrelated_dirty_receipt_does_not_block_empty_tagging_reads() {
    let server = Server::start(vec![http_response("[]"), http_response("[]")]);
    let client = client_with_tokens(&server, vec![LATE, LATE]);
    let (ctx, _) = RequestContext::new();
    let dirty = format!(r#"{{"note":"{LATE}"}}"#);
    exit::scope(async {
        let mut evidence = Evidence::new();
        assert!(evidence.keep_guard_for_test("test.unrelated", dirty.as_bytes()));
        Guarded::latest((), &evidence)
            .unwrap()
            .retain_carried(&mut evidence)
            .unwrap();
        let list = client
            .list_resource_tags_with_evidence(
                &ctx,
                ListResourceTagsInput::new("res-1"),
                &mut evidence,
            )
            .await;
        assert!(list.is_ok());
        let mut write_evidence = Evidence::for_write();
        assert!(write_evidence.keep_guard_for_test("test.unrelated", dirty.as_bytes()));
        Guarded::latest((), &write_evidence)
            .unwrap()
            .retain_carried(&mut write_evidence)
            .unwrap();
        let noop = client
            .replace_tag_with_evidence(&ctx, "res-1", "SERVER", "absent", None, &mut write_evidence)
            .await;
        assert!(noop.is_ok());
    })
    .await;
    assert_eq!(server.requests(), 2);
}

#[tokio::test]
async fn tag_and_untag_writes_refuse_late_credential_in_initial_snapshot() {
    let before = format!(
        r#"[{{"key":"env","value":"old","systemTag":false}},{{"key":"vng.zone","value":"{LATE}","systemTag":true}}]"#
    );
    for is_tag in [true, false] {
        let after = if is_tag {
            r#"[{"key":"env","value":"new","systemTag":false},{"key":"vng.zone","value":"safe","systemTag":true}]"#
        } else {
            r#"[{"key":"vng.zone","value":"safe","systemTag":true}]"#
        };
        for rotated in [true, false] {
            let server = Server::start(vec![
                http_response(&before),
                http_response(""),
                http_response(after),
            ]);
            let tokens = if rotated {
                vec![EARLY, LATE, LATE]
            } else {
                vec![EARLY, EARLY, EARLY]
            };
            let client = client_with_tokens(&server, tokens);
            let (ctx, _) = RequestContext::new();
            let result = flow_check_scope("tagging write source", &[], None, async {
                if is_tag {
                    client
                        .tag_resource(
                            &ctx,
                            TagResourceInput {
                                resource_id: "res-1".into(),
                                resource_type: "SERVER".into(),
                                key: "env".into(),
                                value: "new".into(),
                            },
                        )
                        .await
                } else {
                    client
                        .untag_resource(
                            &ctx,
                            UntagResourceInput {
                                resource_id: "res-1".into(),
                                resource_type: "SERVER".into(),
                                key: "env".into(),
                            },
                        )
                        .await
                }
            })
            .await;
            if rotated {
                let failure = result.unwrap_err();
                assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
                assert_eq!(server.requests(), 1);
            } else {
                assert!(result.is_ok());
                assert_eq!(server.requests(), 3);
            }
        }
    }
}

#[tokio::test]
async fn tag_and_untag_confirm_reads_recheck_snapshot_and_write_outcome_independently() {
    let clean_before = r#"[{"key":"env","value":"old","systemTag":false}]"#;
    let dirty_before = format!(
        r#"[{{"key":"env","value":"old","systemTag":false}},{{"key":"vng.zone","value":"{LATE}","systemTag":true}}]"#
    );
    let dirty_ack = format!(r#"{{"note":"{LATE}"}}"#);
    for is_tag in [true, false] {
        let after = if is_tag {
            r#"[{"key":"env","value":"new","systemTag":false}]"#
        } else {
            "[]"
        };
        for (before, ack, rotated) in [
            (dirty_before.as_str(), "", true),
            (clean_before, dirty_ack.as_str(), true),
            (dirty_before.as_str(), "", false),
            (clean_before, dirty_ack.as_str(), false),
        ] {
            let server = Server::start(vec![
                http_response(before),
                http_response(ack),
                http_response(after),
            ]);
            let tokens = if rotated {
                vec![EARLY, EARLY, LATE]
            } else {
                vec![EARLY, EARLY, EARLY]
            };
            let client = client_with_tokens(&server, tokens);
            let (ctx, _) = RequestContext::new();
            let result = flow_check_scope("tagging confirm source", &[], None, async {
                if is_tag {
                    client
                        .tag_resource(
                            &ctx,
                            TagResourceInput {
                                resource_id: "res-1".into(),
                                resource_type: "SERVER".into(),
                                key: "env".into(),
                                value: "new".into(),
                            },
                        )
                        .await
                } else {
                    client
                        .untag_resource(
                            &ctx,
                            UntagResourceInput {
                                resource_id: "res-1".into(),
                                resource_type: "SERVER".into(),
                                key: "env".into(),
                            },
                        )
                        .await
                }
            })
            .await;
            if rotated {
                let failure = result.unwrap_err();
                assert_eq!(failure.error().class(), ErrorClass::NotSettled);
                assert_eq!(failure.write_dispatch(), WriteDispatch::MayHaveBeenSent);
                assert_eq!(server.requests(), 2);
            } else {
                assert!(result.is_ok());
                assert_eq!(server.requests(), 3);
            }
        }
    }
}
