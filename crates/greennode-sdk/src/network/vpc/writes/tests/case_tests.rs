use super::*;

fn acl(direction: &str, action: &str) -> String {
    format!(
        r#"{{"data":{{"uuid":"acl-1","status":"ACTIVE","interfaceNetworkUuid":"vpc-1","defaultAcl":false,"subnetAssociationList":[],"aclPolicyRules":[{{"uuid":"rule-1","type":"{direction}","seqNumber":100,"protocol":"tcp","port":"80","source":"192.0.2.0/24","action":"{action}","system":false}}]}}}}"#
    )
}

async fn duplicate(direction: &str, action: &str) {
    let server = Server::start(vec![reply("200 OK", &acl(direction, action))]);
    let mut input =
        AddNetworkAclRuleInput::new("acl-1", "ingress", 100, "tcp", "192.0.2.0/24", "pass");
    input.port_range_min = 80;
    let output = client(&server)
        .add_network_acl_rule(&RequestContext::new().0, input)
        .await
        .unwrap();
    assert!(!output.changed);
    assert_eq!(server.requests(), 1);
}

#[tokio::test]
async fn add_slot_direction_uses_go_fold() {
    duplicate("ingreſſ", "pass").await;
}

#[tokio::test]
async fn add_existing_action_uses_go_fold() {
    duplicate("ingress", "paſſ").await;
}

#[tokio::test]
async fn remove_slot_direction_uses_go_fold() {
    let server = Server::start(vec![
        reply("200 OK", &acl("ingreſſ", "pass")),
        reply("400 Bad Request", "{}"),
    ]);
    let result = client(&server)
        .remove_network_acl_rule(
            &RequestContext::new().0,
            RemoveNetworkAclRuleInput::new("acl-1", "ingress", 100),
        )
        .await;
    assert!(result.is_err());
    assert_eq!(server.requests(), 2);
}
