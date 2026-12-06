use super::*;

const PROJECTS: Route = Route {
    operation: "project.ListProjects",
    method: http::Method::GET,
    template: "v1/projects",
    product: "vserver",
    probe_project: true,
    recovery: true,
};

async fn invalid_project(cached: bool) {
    let mut outcomes = Vec::new();
    for project in ["proj_1", "proj space"] {
        let body =
            serde_json::json!({"projects":[{"projectId":project,"region":"hcm-3"}]}).to_string();
        let fx = fixture(vec![caller("user-1"), ok(&body)], None, false);
        let refused = exit::scope(async {
            let ctx = RequestContext::new().0;
            let mut evidence = Evidence::new();
            let sources = SourceSet::default();
            let session = fx.config.session();
            if cached {
                let exchange = Exchange::new(session, &ctx, PROJECTS, None, &sources).unwrap();
                assert!(exchange.verify(&mut evidence).await.is_ok());
            }
            let exchange = Exchange::new(session, &ctx, PROJECTS, None, &sources)
                .unwrap()
                .resolving_project();
            match exchange.verify(&mut evidence).await {
                Ok(_) => false,
                Err(error) => error
                    .api_error()
                    .is_some_and(|api| api.code() == "InvalidResponse"),
            }
        })
        .await;
        outcomes.push((project, refused, fx.server.requests()));
    }
    assert_eq!(outcomes, [("proj_1", true, 2), ("proj space", true, 2)]);
}

#[tokio::test]
async fn resolving_projects_rejects_invalid_path_ids_before_returning_a_verification() {
    invalid_project(false).await;
}

#[tokio::test]
async fn resolving_projects_rejects_invalid_path_ids_in_cached_identities() {
    invalid_project(true).await;
}
