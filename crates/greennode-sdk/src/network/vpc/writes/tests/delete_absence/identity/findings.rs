use super::*;
use crate::{CredentialsProvider, Token};
use std::sync::atomic::AtomicBool;

mod scope;

const OTHER_PROJECT: &str = r#"{"projects":[{"projectId":"proj-2","region":"hcm-3"}]}"#;
const LATE: &str = "late-restarted-project-bearer";

fn gated(
    response: Response,
) -> (
    Response,
    tokio::sync::oneshot::Receiver<()>,
    tokio::sync::oneshot::Sender<()>,
) {
    let Response::Http {
        status,
        headers,
        body,
    } = response
    else {
        panic!("expected an HTTP fixture");
    };
    let mut raw = format!("HTTP/1.1 {status}\r\n").into_bytes();
    for (name, value) in headers {
        raw.extend_from_slice(format!("{name}: {value}\r\n").as_bytes());
    }
    raw.extend_from_slice(b"\r\n");
    raw.extend_from_slice(&body);
    let (ready, arrived) = tokio::sync::oneshot::channel();
    let (release, proceed) = tokio::sync::oneshot::channel();
    (
        Response::Gated {
            ready,
            proceed,
            response: raw,
        },
        arrived,
        release,
    )
}

fn target_path(target: Target) -> &'static str {
    match target {
        Target::Vpc => "/v2/proj-1/networks/vpc-1",
        Target::Table => "/v2/proj-1/route-table/table-1",
    }
}

async fn delete_wait(
    target: Target,
    client: &crate::network::Client,
) -> Result<(), Box<crate::Error>> {
    let ctx = RequestContext::new().0;
    match target {
        Target::Vpc => client
            .delete_vpc(&ctx, DeleteVpcInput::new("vpc-1"))
            .await
            .map(|_| ())
            .map_err(|failure| Box::new(failure.into_parts().0)),
        Target::Table => client
            .delete_route_table(&ctx, DeleteRouteTableInput::new("table-1"))
            .await
            .map(|_| ())
            .map_err(|failure| Box::new(failure.into_parts().0)),
    }
}

async fn concurrent_project_replacement(target: Target) {
    let mut outcomes = Vec::new();
    for stage in ["target", "guards", "mutation", "poll"] {
        let mut replies = vec![
            reply("200 OK", CALLER),
            reply("200 OK", PROJECTS),
            reply("200 OK", CALLER),
            reply("200 OK", PROJECTS),
            target.target_reply(),
        ];
        let path = target_path(target);
        let mut expected = vec![
            CALLER_PATH.to_owned(),
            PROJECT_PATH.to_owned(),
            CALLER_PATH.to_owned(),
            PROJECT_PATH.to_owned(),
            format!("GET {path}"),
        ];
        if matches!(target, Target::Table) {
            replies.push(reply("200 OK", r#"{"id":"vpc-1"}"#));
            expected.push("GET /v2/proj-1/networks/vpc-1".into());
        }
        let subnets_index = replies.len();
        replies.extend([
            reply("200 OK", "[]"),
            reply("200 OK", CALLER),
            reply("200 OK", PROJECTS),
        ]);
        expected.extend([
            "GET /v2/proj-1/networks/vpc-1/subnets".into(),
            CALLER_PATH.into(),
            PROJECT_PATH.into(),
        ]);
        let delete_index = replies.len();
        replies.push(reply(
            if matches!(target, Target::Vpc) {
                "200 OK"
            } else {
                "202 Accepted"
            },
            "accepted",
        ));
        replies.push(reply("404 Not Found", match target {
            Target::Vpc => r#"{"message":"The VPC vpc-1 was not found in the requested project inventory"}"#,
            Target::Table => r#"{"message":"The route table table-1 was not found in the requested project inventory"}"#,
        }));
        expected.extend([format!("DELETE {path}"), format!("GET {path}")]);
        let index = match stage {
            "target" => 2,
            "guards" => 4,
            "mutation" => subnets_index,
            _ => delete_index,
        };
        let (response, arrived, release) = gated(replies.remove(index));
        replies.insert(index, response);
        replies.insert(index + 1, reply("200 OK", CALLER));
        replies.insert(index + 2, reply("200 OK", OTHER_PROJECT));
        expected.insert(index + 1, CALLER_PATH.into());
        expected.insert(index + 2, PROJECT_PATH.into());
        let server = Server::start(replies);
        let config = config(&server, false);
        let client = crate::network::Client::new(&config);
        let mut deleting = Box::pin(delete_wait(target, &client));
        tokio::select! {
            _ = &mut deleting => panic!("delete ended before the controlled project replacement"),
            ready = arrived => ready.unwrap(),
        }
        let replacement = tokio::spawn(async move {
            exit::scope(async {
                let ctx = RequestContext::new().0;
                let mut evidence = Evidence::for_write();
                config
                    .session()
                    .require_decision_project_id(&ctx, &mut evidence, &Default::default())
                    .await
                    .unwrap()
                    .0
            })
            .await
        })
        .await
        .unwrap();
        assert_eq!(replacement, "proj-2");
        release.send(()).unwrap();
        let result = deleting.await;
        outcomes.push((stage, result.is_ok(), requests(&server) == expected));
    }
    assert_eq!(
        outcomes,
        [
            ("target", true, true),
            ("guards", true, true),
            ("mutation", true, true),
            ("poll", true, true)
        ]
    );
}

#[tokio::test]
async fn a_vpc_delete_keeps_its_verified_project_when_shared_discovery_changes() {
    concurrent_project_replacement(Target::Vpc).await;
}

#[tokio::test]
async fn a_table_delete_keeps_its_verified_project_when_shared_discovery_changes() {
    concurrent_project_replacement(Target::Table).await;
}

async fn invalid_projects(target: Target) {
    let mut outcomes = Vec::new();
    for project in ["proj_1", "proj space"] {
        let projects =
            serde_json::json!({"projects":[{"projectId":project,"region":"hcm-3"}]}).to_string();
        let server = Server::start(vec![
            reply("200 OK", CALLER),
            reply("200 OK", &projects),
            reply("200 OK", CALLER),
            reply("200 OK", &projects),
            target.target_reply(),
        ]);
        let result = target
            .delete(&crate::network::Client::new(&config(&server, false)))
            .await;
        let correct = result.err().is_some_and(|(error, dispatch)| {
            dispatch == WriteDispatch::NotSent
                && error
                    .api_error()
                    .is_some_and(|api| api.code() == "InvalidResponse")
        });
        outcomes.push((
            project,
            correct,
            requests(&server) == [CALLER_PATH, PROJECT_PATH],
        ));
    }
    assert_eq!(
        outcomes,
        [("proj_1", true, true), ("proj space", true, true)]
    );
}

#[tokio::test]
async fn a_vpc_delete_rejects_a_probe_project_outside_the_strict_path_alphabet() {
    invalid_projects(Target::Vpc).await;
}

#[tokio::test]
async fn a_table_delete_rejects_a_probe_project_outside_the_strict_path_alphabet() {
    invalid_projects(Target::Table).await;
}

struct Refreshing {
    refreshed: AtomicBool,
}

impl CredentialsProvider for Refreshing {
    fn token<'a>(
        &'a self,
        _: &'a RequestContext,
    ) -> Pin<Box<dyn Future<Output = Result<Token, crate::Error>> + Send + 'a>> {
        Box::pin(async {
            let token = if self.refreshed.load(Ordering::SeqCst) {
                LATE
            } else {
                "initial-restart-bearer"
            };
            Ok(Token::new(Secret::new(token), None))
        })
    }

    fn invalidate<'a>(
        &'a self,
        _: &'a RequestContext,
        _: &'a Secret,
    ) -> Pin<Box<dyn Future<Output = Result<(), crate::Error>> + Send + 'a>> {
        Box::pin(async {
            self.refreshed.store(true, Ordering::SeqCst);
            Ok(())
        })
    }
}

async fn restarted_sources(target: Target, at_target: bool, reflect: bool) {
    let project = if reflect {
        format!(
            r#"{{"projects":[{{"projectId":"proj-1","region":"hcm-3","decisionOnly":"{LATE}"}}]}}"#
        )
    } else {
        PROJECTS.to_owned()
    };
    let mut replies = vec![reply("200 OK", CALLER), reply("200 OK", &project)];
    let mut expected = vec![CALLER_PATH.to_owned(), PROJECT_PATH.to_owned()];
    if at_target {
        replies.extend([reply("200 OK", CALLER), reply("200 OK", PROJECTS)]);
        expected.extend([
            CALLER_PATH.into(),
            PROJECT_PATH.into(),
            format!("GET {}", target_path(target)),
        ]);
    } else {
        expected.push(CALLER_PATH.into());
    }
    replies.push(reply("401 Unauthorized", "{}"));
    if !reflect {
        replies.extend([
            reply("200 OK", CALLER),
            reply("200 OK", PROJECTS),
            target.target_reply(),
        ]);
        expected.extend([
            CALLER_PATH.into(),
            PROJECT_PATH.into(),
            format!("GET {}", target_path(target)),
        ]);
    }
    let server = Server::start(replies);
    let provider = Arc::new(Refreshing {
        refreshed: AtomicBool::new(false),
    });
    let options = ConfigOptions::default()
        .with_region("hcm-3".into())
        .with_project_id("proj-1".into())
        .with_credentials_provider(provider.clone());
    let options = with_write_loopback(Product::Vserver, options, &server);
    let options = with_write_loopback(Product::Dashboard, options, &server);
    let client = crate::network::Client::new(&Config::new(options).unwrap());
    exit::scope(async {
        let ctx = RequestContext::new().0;
        let mut write = Write::new::<()>(&client, &ctx, Evidence::for_write()).unwrap();
        let (id, collection, read) = target.descriptor();
        let result = match write
            .begin_locked_delete(target.request(), id, collection, read)
            .await
        {
            Ok(()) => match target {
                Target::Vpc => write.locked_vpc(&ctx, id).await.map(|_| ()),
                Target::Table => write.locked_table(&ctx, id).await.map(|_| ()),
            },
            Err(error) => Err(error),
        };
        assert_eq!(result.is_ok(), !reflect);
        if let Err(error) = result {
            assert_eq!(error.api_error().unwrap().code(), "InvalidResponse");
            assert!(!error.to_string().contains(LATE));
        }
    })
    .await;
    assert!(provider.refreshed.load(Ordering::SeqCst));
    assert_eq!(requests(&server), expected);
}

#[tokio::test]
async fn project_proofs_survive_a_restart_in_the_target_probes() {
    for target in [Target::Vpc, Target::Table] {
        for reflect in [false, true] {
            restarted_sources(target, false, reflect).await;
        }
    }
}

#[tokio::test]
async fn project_proofs_survive_a_restart_in_the_target_read() {
    for target in [Target::Vpc, Target::Table] {
        for reflect in [false, true] {
            restarted_sources(target, true, reflect).await;
        }
    }
}
