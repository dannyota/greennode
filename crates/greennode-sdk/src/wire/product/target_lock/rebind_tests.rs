use super::*;
use crate::wire::product::{
    absence::{ClassifiedMode, RequestIdentity},
    guard::{CleanReceipt, ReceiptClass, ReceiptPolicy},
    response::Screen,
};

#[tokio::test]
async fn rebind_rejects_stale_guard_receipts() {
    crate::wire::product::exit::scope(async {
        let evidence = Evidence::for_write();
        let target = Url::parse(
            "https://example.invalid/v2/project-1/loadBalancers/lb-1/listeners/listener-1",
        )
        .unwrap();
        let parent = Url::parse("https://example.invalid/v2/project-1/loadBalancers/lb-1").unwrap();
        let caller = Url::parse("https://example.invalid/accounts-api/v1/auth/userinfo").unwrap();
        let project = Url::parse("https://example.invalid/v1/projects").unwrap();
        let req = |id, method, route, url: &Url| {
            TargetRequest::new(id, method, route, url.clone(), bytes::Bytes::new())
        };
        let mut lock = TargetLock::new(
            req(
                "loadbalancer.GetListener",
                Method::GET,
                "v2/{}/loadBalancers/{}/listeners/{}",
                &target,
            ),
            vec![
                req(
                    "iam.GetCallerIdentity",
                    Method::GET,
                    "accounts-api/v1/auth/userinfo",
                    &caller,
                ),
                req("project.ListProjects", Method::GET, "v1/projects", &project),
            ],
            req(
                "loadbalancer.DeleteListener",
                Method::DELETE,
                "v2/{}/loadBalancers/{}/listeners/{}",
                &target,
            ),
            vec![],
            (
                "hcm-3",
                "vlb",
                Some(("project-1".into(), "hcm-3".into())),
                true,
            ),
        )
        .unwrap();
        lock.declare_guard(req(
            "loadbalancer.GetLoadBalancer",
            Method::GET,
            "v2/{}/loadBalancers/{}",
            &parent,
        ))
        .unwrap();
        let receipt = |id, route, url: &Url| {
            let identity = RequestIdentity::new(
                (id, route),
                &Method::GET,
                (url, &[], false),
                url,
                ClassifiedMode::Json,
            );
            CleanReceipt::new(
                b"{}",
                Screen::Clean.clean().unwrap(),
                identity,
                ReceiptPolicy::All,
            )
            .with_pool(evidence.receipt_pool())
            .guard_source((), ReceiptClass::Ordinary, &evidence)
            .unwrap()
            .sources()
            .unwrap()
            .clone()
        };
        let old_parent = receipt(
            "loadbalancer.GetLoadBalancer",
            "v2/{}/loadBalancers/{}",
            &parent,
        );
        let old_child = receipt(
            "loadbalancer.GetListener",
            "v2/{}/loadBalancers/{}/listeners/{}",
            &target,
        );
        let mut old = old_parent.clone();
        old.extend(&old_child);
        old.extend(&receipt(
            "iam.GetCallerIdentity",
            "accounts-api/v1/auth/userinfo",
            &caller,
        ));
        old.extend(&receipt("project.ListProjects", "v1/projects", &project));
        {
            let mut state = lock.state.lock().unwrap();
            state.active = true;
            state.digest = Some(Zeroizing::new([1; 32]));
            state.caller_digest = Some(Zeroizing::new([2; 32]));
            state.origin_project = Some(Some("project-1".into()));
            state.sources = old;
            state.verified_routes = vec![
                (
                    "loadbalancer.GetListener",
                    Method::GET,
                    "v2/{}/loadBalancers/{}/listeners/{}",
                ),
                (
                    "loadbalancer.GetLoadBalancer",
                    Method::GET,
                    "v2/{}/loadBalancers/{}",
                ),
            ];
        }
        let fresh_child = receipt(
            "loadbalancer.GetListener",
            "v2/{}/loadBalancers/{}/listeners/{}",
            &target,
        );
        let mut stale = old_parent;
        stale.extend(&fresh_child);
        assert!(lock.rebind(&evidence, &stale).is_err());
    })
    .await;
}
