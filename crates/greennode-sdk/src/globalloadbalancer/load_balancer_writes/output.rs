use super::*;

pub(super) fn create_output(
    mut load_balancer: LoadBalancer,
    evidence: &Evidence,
) -> CreateLoadBalancerOutput {
    for text in [
        &mut load_balancer.id,
        &mut load_balancer.name,
        &mut load_balancer.description,
        &mut load_balancer.status,
        &mut load_balancer.package,
        &mut load_balancer.r#type,
        &mut load_balancer.created_at,
        &mut load_balancer.updated_at,
        &mut load_balancer.deleted_at,
    ] {
        text.redact(evidence);
    }
    CreateLoadBalancerOutput {
        load_balancer,
        redact_user_id: evidence.output_reflects(&json!(0)),
    }
}

pub(super) fn delete_output(
    id: &str,
    deleted: bool,
    evidence: &Evidence,
) -> DeleteLoadBalancerOutput {
    let mut load_balancer_id = id.to_owned();
    load_balancer_id.redact(evidence);
    DeleteLoadBalancerOutput {
        load_balancer_id,
        deleted,
        redact_deleted: evidence.output_reflects(&json!(deleted)),
    }
}
