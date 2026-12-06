use super::*;
use crate::testing::with_write_loopback;
use crate::wire::product::{evidence::Evidence, exit};

mod findings;

const CALLER: &str = r#"{"userId":"user-1","accountId":1,"userType":"iam-user"}"#;
const PROJECTS: &str = r#"{"projects":[{"projectId":"proj-1","region":"hcm-3"}]}"#;
const CALLER_PATH: &str = "GET /accounts-api/v1/auth/userinfo";
const PROJECT_PATH: &str = "GET /v1/projects";

#[derive(Clone, Copy)]
enum Target {
    Vpc,
    Table,
}

impl Target {
    fn request(self) -> Request {
        match self {
            Self::Vpc => Request::new(
                "network.DeleteVPC",
                "v2/{}/networks/{}",
                &Method::DELETE,
                &[StatusCode::OK],
            ),
            Self::Table => Request::new(
                "network.DeleteRouteTable",
                "v2/{}/route-table/{}",
                &Method::DELETE,
                &[StatusCode::ACCEPTED],
            ),
        }
    }

    fn descriptor(self) -> (&'static str, &'static str, &'static str) {
        match self {
            Self::Vpc => ("vpc-1", "networks", "network.GetVPC"),
            Self::Table => ("table-1", "route-table", "network.GetRouteTable"),
        }
    }

    fn target_reply(self) -> Response {
        reply(
            "200 OK",
            match self {
                Self::Vpc => r#"{"id":"vpc-1"}"#,
                Self::Table => {
                    r#"{"data":{"uuid":"table-1","status":"ACTIVE","networkId":"vpc-1","routes":[]}}"#
                }
            },
        )
    }

    async fn delete(
        self,
        client: &crate::network::Client,
    ) -> Result<(), (Box<crate::Error>, WriteDispatch)> {
        let ctx = RequestContext::new().0;
        match self {
            Self::Vpc => client
                .delete_vpc(
                    &ctx,
                    DeleteVpcInput {
                        vpc_id: "vpc-1".into(),
                        no_wait: true,
                    },
                )
                .await
                .map(|_| ())
                .map_err(|failure| {
                    let (error, _, dispatch) = failure.into_parts();
                    (Box::new(error), dispatch)
                }),
            Self::Table => client
                .delete_route_table(
                    &ctx,
                    DeleteRouteTableInput {
                        route_table_id: "table-1".into(),
                        no_wait: true,
                    },
                )
                .await
                .map(|_| ())
                .map_err(|failure| {
                    let (error, _, dispatch) = failure.into_parts();
                    (Box::new(error), dispatch)
                }),
        }
    }
}

fn config(server: &Server, configured: bool) -> Config {
    let options = ConfigOptions::default()
        .with_region("hcm-3".into())
        .with_static_token(Secret::new("toy-credential"));
    let options = if configured {
        options.with_project_id("proj-1".into())
    } else {
        options
    };
    let options = with_write_loopback(Product::Vserver, options, server);
    let options = with_write_loopback(Product::Dashboard, options, server);
    Config::new(options).unwrap()
}

fn requests(server: &Server) -> Vec<String> {
    server
        .heads()
        .iter()
        .map(|head| {
            let line = std::str::from_utf8(head).unwrap().lines().next().unwrap();
            let mut parts = line.split_whitespace();
            format!("{} {}", parts.next().unwrap(), parts.next().unwrap())
        })
        .collect()
}

async fn clean_resolution(target: Target, configured: bool) {
    let mut replies = vec![target.target_reply()];
    if matches!(target, Target::Table) {
        replies.push(reply("200 OK", r#"{"id":"vpc-1"}"#));
    }
    replies.extend([
        reply("200 OK", "[]"),
        reply(
            if matches!(target, Target::Vpc) {
                "200 OK"
            } else {
                "202 Accepted"
            },
            "accepted",
        ),
    ]);
    let server = locked_server(replies);
    target
        .delete(&crate::network::Client::new(&config(&server, configured)))
        .await
        .unwrap();
    let actual = requests(&server);
    assert_eq!(
        &actual[..4],
        [CALLER_PATH, PROJECT_PATH, CALLER_PATH, PROJECT_PATH]
    );
    assert_eq!(
        actual
            .iter()
            .filter(|line| line.as_str() == CALLER_PATH)
            .count(),
        3
    );
    assert_eq!(
        actual
            .iter()
            .filter(|line| line.as_str() == PROJECT_PATH)
            .count(),
        3
    );
}

#[tokio::test]
async fn configured_vpc_delete_resolves_identity_before_the_target_route() {
    clean_resolution(Target::Vpc, true).await;
}

#[tokio::test]
async fn configured_table_delete_resolves_identity_before_the_target_route() {
    clean_resolution(Target::Table, true).await;
}

#[tokio::test]
async fn discovered_vpc_delete_resolves_identity_before_the_target_route() {
    clean_resolution(Target::Vpc, false).await;
}

#[tokio::test]
async fn discovered_table_delete_resolves_identity_before_the_target_route() {
    clean_resolution(Target::Table, false).await;
}

#[tokio::test]
async fn project_resolution_refusals_send_no_target_request() {
    for target in [Target::Vpc, Target::Table] {
        for configured in [true, false] {
            for caller_refusal in [true, false] {
                let replies = if caller_refusal {
                    vec![reply("403 Forbidden", "{}")]
                } else {
                    vec![
                        reply("200 OK", CALLER),
                        reply("200 OK", r#"{"projects":[]}"#),
                    ]
                };
                let server = Server::start(replies);
                let (error, dispatch) = target
                    .delete(&crate::network::Client::new(&config(&server, configured)))
                    .await
                    .unwrap_err();
                assert_eq!(dispatch, WriteDispatch::NotSent);
                if caller_refusal {
                    assert!(error.has_class(ErrorClass::PermissionDenied));
                    assert_eq!(requests(&server), [CALLER_PATH]);
                } else {
                    assert_eq!(error.api_error().unwrap().code(), "InvalidResponse");
                    assert_eq!(requests(&server), [CALLER_PATH, PROJECT_PATH]);
                }
            }
        }
    }
}

#[tokio::test]
async fn a_caller_change_between_project_and_target_resolution_sends_no_target() {
    for target in [Target::Vpc, Target::Table] {
        for configured in [true, false] {
            let server = Server::start(vec![
                reply("200 OK", CALLER),
                reply("200 OK", PROJECTS),
                reply(
                    "200 OK",
                    r#"{"userId":"user-2","accountId":1,"userType":"iam-user"}"#,
                ),
            ]);
            let (error, dispatch) = target
                .delete(&crate::network::Client::new(&config(&server, configured)))
                .await
                .unwrap_err();
            assert_eq!(dispatch, WriteDispatch::NotSent);
            assert_eq!(error.api_error().unwrap().code(), "InvalidResponse");
            assert_eq!(requests(&server), [CALLER_PATH, PROJECT_PATH, CALLER_PATH]);
        }
    }
}

#[tokio::test]
async fn the_project_resolution_proof_stops_later_reads_and_mutations() {
    const LATE: &str = "late-project-proof-marker";
    for target in [Target::Vpc, Target::Table] {
        for configured in [true, false] {
            for field in ["name", "decisionOnly"] {
                for mutation in [false, true] {
                    let projects = format!(
                        r#"{{"projects":[{{"projectId":"proj-1","region":"hcm-3","{field}":"{LATE}"}}]}}"#
                    );
                    let mut replies = vec![
                        reply("200 OK", CALLER),
                        reply("200 OK", &projects),
                        reply("200 OK", CALLER),
                        reply("200 OK", PROJECTS),
                    ];
                    if mutation {
                        replies.extend([
                            target.target_reply(),
                            reply("200 OK", CALLER),
                            reply("200 OK", PROJECTS),
                        ]);
                    }
                    let server = Server::start(replies);
                    let client = crate::network::Client::new(&config(&server, configured));
                    exit::scope(async {
                        let ctx = RequestContext::new().0;
                        let mut write =
                            Write::new::<()>(&client, &ctx, Evidence::for_write()).unwrap();
                        let (id, collection, read) = target.descriptor();
                        write
                            .begin_locked_delete(target.request(), id, collection, read)
                            .await
                            .unwrap();
                        if mutation {
                            match target {
                                Target::Vpc => {
                                    write.locked_vpc(&ctx, id).await.unwrap();
                                }
                                Target::Table => {
                                    write.locked_table(&ctx, id).await.unwrap();
                                }
                            }
                            write.activate_locked_delete().await.unwrap();
                        }
                        let sent = server.requests();
                        assert_eq!(sent, if mutation { 7 } else { 4 });
                        write.reads.evidence_mut().add_bearer(&Secret::new(LATE));
                        let error = if mutation {
                            write
                                .send::<()>(target.request(), &[id], None)
                                .await
                                .unwrap_err()
                                .into_parts()
                                .0
                        } else {
                            match target {
                                Target::Vpc => write.locked_vpc(&ctx, id).await.unwrap_err(),
                                Target::Table => write.locked_table(&ctx, id).await.unwrap_err(),
                            }
                        };
                        assert_eq!(error.api_error().unwrap().code(), "InvalidResponse");
                        assert_eq!(server.requests(), sent);
                    })
                    .await;
                }
            }
        }
    }
}

#[tokio::test]
async fn a_late_project_id_credential_stops_the_target_read() {
    for target in [Target::Vpc, Target::Table] {
        for configured in [true, false] {
            let server = locked_server(Vec::new());
            let client = crate::network::Client::new(&config(&server, configured));
            exit::scope(async {
                let ctx = RequestContext::new().0;
                let mut write = Write::new::<()>(&client, &ctx, Evidence::for_write()).unwrap();
                let (id, collection, read) = target.descriptor();
                write
                    .begin_locked_delete(target.request(), id, collection, read)
                    .await
                    .unwrap();
                assert_eq!(server.requests(), 4);
                write
                    .reads
                    .evidence_mut()
                    .add_bearer(&Secret::new("proj-1"));
                let error = match target {
                    Target::Vpc => write.locked_vpc(&ctx, id).await.map(|_| ()),
                    Target::Table => write.locked_table(&ctx, id).await.map(|_| ()),
                }
                .unwrap_err();
                assert!(!error.to_string().contains("proj-1"));
                assert_eq!(server.requests(), 4);
            })
            .await;
        }
    }
}

#[tokio::test]
async fn ordinary_project_discovery_keeps_its_single_read() {
    let server = Server::start(vec![
        reply("200 OK", PROJECTS),
        reply("200 OK", r#"{"id":"vpc-1"}"#),
    ]);
    let client = crate::network::Client::new(&config(&server, false));
    client
        .get_vpc(
            &RequestContext::new().0,
            crate::network::GetVpcInput::new("vpc-1"),
        )
        .await
        .unwrap();
    assert_eq!(
        requests(&server),
        [PROJECT_PATH, "GET /v2/proj-1/networks/vpc-1"]
    );
}
