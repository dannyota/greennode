use super::*;
use crate::cli::op::InheritedBinding;

const WRITE_NAME: Field = flag("name", "string", true);
const MEMBER_NAME: Field = flag("member-name", "string", true);
const SERVER_ID: Field = flag("backend-server-id", "string", true);
const VPC_ID: Field = flag("backend-vpc-id", "string", true);
const SUBNET_ID: Field = flag("backend-subnet-id", "string", true);
const BACKEND_PORT: Field = flag("backend-port", "int", true);
const LISTENER_PORT: Field = flag("port", "int", true);
const CIDRS: Field = flag("allowed-cidrs", "[]string", true);
const PROJECT_INPUT: &str = "BackendProjectID";
const PROJECT: InheritedBinding = InheritedBinding {
    flag: flag("project-id", "string", true),
    input_field: PROJECT_INPUT,
};

fn confirm(matches: &ArgMatches, message: &'static str) -> Result<(), InputError> {
    if matches.get_one::<bool>("yes") == Some(&true) {
        Ok(())
    } else {
        Err(InputError(message))
    }
}

macro_rules! port {
    ($ty:ty, $name:literal, $flag:ident, $field:ident) => {
        InputField {
            json_name: $name,
            flag: Some($flag),
            secret: false,
            nullable: false,
            set_json: crate::cli::input::JsonSetter::Value(|input: &mut $ty, value| {
                input.$field = value.as_i64().ok_or(())?;
                Ok(())
            }),
            set_flag: Some(|input: &mut $ty, matches| {
                input.$field = *matches.get_one::<i64>($flag.name).ok_or(())?;
                Ok(())
            }),
            requirement: Requirement::Nonzero(|input| input.$field != 0),
        }
    };
}

macro_rules! project {
    ($ty:ty) => {
        InputField {
            json_name: PROJECT_INPUT,
            flag: None,
            secret: false,
            nullable: false,
            set_json: crate::cli::input::JsonSetter::Value(|input: &mut $ty, value| {
                input.backend_project_id = value.as_str().ok_or(())?.into();
                Ok(())
            }),
            set_flag: None,
            requirement: Requirement::Nonzero(|input| !input.backend_project_id.is_empty()),
        }
    };
}

const ALLOWED_CIDRS: InputField<sdk::CreateListenerInput> = InputField {
    json_name: "AllowedCIDRs",
    flag: Some(CIDRS),
    secret: false,
    nullable: true,
    set_json: crate::cli::input::JsonSetter::Value(|input, value| {
        input.allowed_cidrs = if value.is_null() {
            Vec::new()
        } else {
            serde_json::from_value(value).map_err(|_| ())?
        };
        Ok(())
    }),
    set_flag: Some(|input, matches| {
        input.allowed_cidrs = matches
            .get_many::<String>(CIDRS.name)
            .ok_or(())?
            .cloned()
            .collect();
        Ok(())
    }),
    requirement: Requirement::Nonzero(|input| !input.allowed_cidrs.is_empty()),
};

pub(super) const CREATE_POOL: Operation = operation!(
    CreatePoolInput, || sdk::CreatePoolInput::new("", "", "", "", "", "", "", 0), create_pool,
    "create-pool", "CreatePool", "Create a TCP pool with one private member group and one vServer backend.",
    &["Each child write requires an eligible region and package in the caller's catalogs; only hcm-3 is live-verified. Requires --yes. Step one of a Layer 4 setup: create the pool first, then `create-listener`. Adds one TCP pool with one private member group holding one vServer backend, on an existing Layer 4 load balancer that has no pool and no listener. The backend address is the server's private fixed IP, proven from the server, VPC and subnet under `--project-id`, which must be the project of this client; a floating IP is never used and no raw address is accepted. No quote is available, and the request carries no price or payment field. GreenNode bills child usage under the account's terms; the SDK neither selects nor verifies the payment source. Deleting does not promise a refund. The create is sent once and never resent. Success needs exact read-back of one pool and its group, never traffic. The pool and its health monitor must be ACTIVE; member health is reported, not required, so a new backend shows OFFLINE until health checks pass, and UNHEALTHY if they cannot reach it. On NotSettled or WriteFailed the partial output on stdout holds only IDs; inspect inventory and billing before another mutation."], [
        LOAD_BALANCER_ID => required_id!(sdk::CreatePoolInput, load_balancer_id, LOAD_BALANCER_ID, "LoadBalancerID"),
        WRITE_NAME => required_id!(sdk::CreatePoolInput, name, WRITE_NAME, "Name"),
        MEMBER_NAME => required_id!(sdk::CreatePoolInput, member_name, MEMBER_NAME, "MemberName"),
        SERVER_ID => required_id!(sdk::CreatePoolInput, backend_server_id, SERVER_ID, "BackendServerID"),
        VPC_ID => required_id!(sdk::CreatePoolInput, backend_vpc_id, VPC_ID, "BackendVPCID"),
        SUBNET_ID => required_id!(sdk::CreatePoolInput, backend_subnet_id, SUBNET_ID, "BackendSubnetID"),
        BACKEND_PORT => port!(sdk::CreatePoolInput, "BackendPort", BACKEND_PORT, backend_port),
    ], Kind::Write, Some(|_, matches| confirm(matches, "create-pool requires --yes to confirm")),
    Some("greennode globalloadbalancer create-pool --load-balancer-id <glb-id> --name <name> --member-name <member-name> --backend-server-id <server-id> --backend-vpc-id <vpc-id> --backend-subnet-id <subnet-id> --backend-port <port> --project-id <project-id> --yes"),
    Some((PROJECT_INPUT, |input, value| input.backend_project_id = value.into())), &[PROJECT], [project!(sdk::CreatePoolInput)]
);

pub(super) const CREATE_LISTENER: Operation = operation!(
    CreateListenerInput, || sdk::CreateListenerInput::new("", "", "", 0, Vec::new(), "", ""), create_listener,
    "create-listener", "CreateListener", "Create a TCP listener bound to the pool, limited to the allowed source CIDRs.",
    &["Each child write requires an eligible region and package in the caller's catalogs; only hcm-3 is live-verified. Requires --yes. Step two of a Layer 4 setup, after `create-pool`: add one TCP listener bound to the load balancer's only pool, which must be ACTIVE and have no listener; member health (ONLINE, OFFLINE, HEALTHY or UNHEALTHY) is reported, not required. `--allowed-cidrs` is repeatable and required. Each value is a canonical IPv4 network from /8 through /32 with no host bits, with no repeats and no set covering all IPv4 addresses; prefer a /32 for a known client. The set is confirmed by exact read-back, but that does not prove the provider enforces it. No quote is available, and the request carries no price or payment field. GreenNode bills child usage under the account's terms; the SDK neither selects nor verifies the payment source. Deleting does not promise a refund. The create is sent once and never resent. On NotSettled or WriteFailed the partial output on stdout holds only IDs; inspect inventory and billing before another mutation."], [
        LOAD_BALANCER_ID => required_id!(sdk::CreateListenerInput, load_balancer_id, LOAD_BALANCER_ID, "LoadBalancerID"),
        WRITE_NAME => required_id!(sdk::CreateListenerInput, name, WRITE_NAME, "Name"),
        POOL_ID => required_id!(sdk::CreateListenerInput, pool_id, POOL_ID, "PoolID"),
        LISTENER_PORT => port!(sdk::CreateListenerInput, "Port", LISTENER_PORT, port),
        CIDRS => ALLOWED_CIDRS,
        SERVER_ID => required_id!(sdk::CreateListenerInput, backend_server_id, SERVER_ID, "BackendServerID"),
    ], Kind::Write, Some(|_, matches| confirm(matches, "create-listener requires --yes to confirm")),
    Some("greennode globalloadbalancer create-listener --load-balancer-id <glb-id> --name <name> --pool-id <pool-id> --port <port> --allowed-cidrs <cidr> --backend-server-id <server-id> --project-id <project-id> --yes"),
    Some((PROJECT_INPUT, |input, value| input.backend_project_id = value.into())), &[PROJECT], [project!(sdk::CreateListenerInput)]
);

pub(super) const DELETE_LISTENER: Operation = operation!(
    DeleteListenerInput, || sdk::DeleteListenerInput::new("", ""), delete_listener,
    "delete-listener", "DeleteListener", "Delete the listener only; the pool and its member group stay.",
    &["Each child write requires an eligible region and package in the caller's catalogs; only hcm-3 is live-verified. Requires --yes. Step one of cleanup, then `delete-pool`, and `delete-load-balancer`. Deletes the sole listener of a Layer 4 load balancer after re-reading it and its pool; the pool and its member group stay, and the listener stops receiving traffic. `Deleted` is true only after the complete listener list omits the ID while its pool and the load balancer remain; a 404 or 500 on the exact read adds nothing, and a detail that still returns the listener keeps waiting. Deleting does not promise a refund. On NotSettled the partial output holds the IDs; inspect inventory and billing before another mutation."], [
        LOAD_BALANCER_ID => required_id!(sdk::DeleteListenerInput, load_balancer_id, LOAD_BALANCER_ID, "LoadBalancerID"),
        LISTENER_ID => required_id!(sdk::DeleteListenerInput, listener_id, LISTENER_ID, "ListenerID"),
    ], Kind::DestructiveWrite, None,
    Some("greennode globalloadbalancer delete-listener --load-balancer-id <glb-id> --listener-id <listener-id> --yes")
);

pub(super) const DELETE_POOL: Operation = operation!(
    DeletePoolInput, || sdk::DeletePoolInput::new("", ""), delete_pool,
    "delete-pool", "DeletePool", "Delete a pool that has no listener, with its member group and backend row; the vServer stays.",
    &["Each child write requires an eligible region and package in the caller's catalogs; only hcm-3 is live-verified. Requires --yes. Step two of cleanup, after `delete-listener` and before `delete-load-balancer`. Deletes the pool together with its one private member group and backend row, never the vServer. Refuses, sending nothing, unless the pool is the load balancer's only pool, is ACTIVE with an ACTIVE health monitor, has no listener, and holds exactly one expected private group; member health (ONLINE, OFFLINE, HEALTHY or UNHEALTHY) is reported, not required. Delete the pool before its backend server: the command refuses while the API reports the backend row as not settled, such as CREATING. The API refuses to delete the last group on its own, so there is no command for it. `Deleted` is true only after the complete pool list omits the ID while the load balancer remains; a 404 or 500 on the exact read adds nothing, a detail that still returns the pool keeps waiting, and the pool's group list must itself be valid and omit the group, since an error from it ends as NotSettled. Deleting does not promise a refund. On NotSettled the partial output holds the IDs; inspect inventory and billing before another mutation."], [
        LOAD_BALANCER_ID => required_id!(sdk::DeletePoolInput, load_balancer_id, LOAD_BALANCER_ID, "LoadBalancerID"),
        POOL_ID => required_id!(sdk::DeletePoolInput, pool_id, POOL_ID, "PoolID"),
    ], Kind::DestructiveWrite, None,
    Some("greennode globalloadbalancer delete-pool --load-balancer-id <glb-id> --pool-id <pool-id> --yes")
);
