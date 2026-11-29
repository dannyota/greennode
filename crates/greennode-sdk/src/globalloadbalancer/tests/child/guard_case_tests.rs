use super::*;

async fn rejects_pool_preflight(which: &str) {
    let mut f = child_fixture();
    match which {
        "parent" => f["parent"]["status"] = json!("ACTıVE"),
        "region" => f["regions"][1]["status"] = json!("ACTıVE"),
        "server" => f["server"]["data"]["status"] = json!("ACTıVE"),
        "vpc" => f["vpc"]["status"] = json!("ACTıVE"),
        "subnet" => f["subnet"]["status"] = json!("ACTıVE"),
        _ => panic!("invalid case"),
    }
    let mut glb = catalog(&f);
    glb.extend([empty(), empty(), response("400 Bad Request", "{}")]);
    let mut regional = vec![ok(&f["projects"])];
    regional.extend(placement(&f));
    let (client, glb, _regional) = servers(glb, regional, false, TOKEN);
    let failure = client
        .create_pool(&RequestContext::new().0, pool_input())
        .await
        .unwrap_err();
    assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
    let reason = match which {
        "parent" => "the load balancer is not an eligible Layer 4 load balancer",
        "region" => "the configured region is not eligible",
        _ => "the backend server, VPC and subnet are not an exact eligible match",
    };
    assert!(
        failure
            .error()
            .api_error()
            .is_some_and(|api| api.message().contains(reason)),
        "class={:?} glb={}",
        failure.error().class(),
        glb.requests()
    );
    assert!(glb.heads().iter().all(|head| head.starts_with(b"GET ")));
}

macro_rules! pool_case {
    ($name:ident, $which:literal) => {
        #[tokio::test]
        async fn $name() {
            rejects_pool_preflight($which).await;
        }
    };
}

pool_case!(parent_rejects_dotless_i, "parent");
pool_case!(region_rejects_dotless_i, "region");
pool_case!(server_rejects_dotless_i, "server");
pool_case!(vpc_rejects_dotless_i, "vpc");
pool_case!(subnet_rejects_dotless_i, "subnet");

async fn rejects_listener_preflight(which: &str) {
    let mut f = child_fixture();
    match which {
        "listener" => f["listener"]["status"] = json!("ACTıVE"),
        "pool" => f["pool"]["status"] = json!("ACTıVE"),
        "health" => f["pool"]["health"]["status"] = json!("ACTıVE"),
        _ => panic!("invalid case"),
    }
    let mut glb = catalog(&f);
    glb.extend([ok(&f["listener"]), ok(&json!([f["listener"]]))]);
    glb.extend(chain(&f));
    glb.push(response("400 Bad Request", "{}"));
    let (client, glb, _regional) = servers(glb, vec![], true, TOKEN);
    let failure = client
        .delete_listener(
            &RequestContext::new().0,
            DeleteListenerInput::new("glb-1", "listener-1"),
        )
        .await
        .unwrap_err();
    assert_eq!(failure.write_dispatch(), WriteDispatch::NotSent);
    assert!(glb.heads().iter().all(|head| head.starts_with(b"GET ")));
}

macro_rules! listener_case {
    ($name:ident, $which:literal) => {
        #[tokio::test]
        async fn $name() {
            rejects_listener_preflight($which).await;
        }
    };
}

listener_case!(listener_rejects_dotless_i, "listener");
listener_case!(pool_rejects_dotless_i, "pool");
listener_case!(health_rejects_dotless_i, "health");
