use super::*;

const REQUIRED_NAME: Field = flag("name", "string", true);
const PACKAGE_ID: Field = flag("package-id", "string", true);
const DESCRIPTION: Field = flag("description", "string", false);

fn confirm_create(
    _: &sdk::CreateLoadBalancerInput,
    matches: &ArgMatches,
) -> Result<(), InputError> {
    if matches.get_one::<bool>("yes") == Some(&true) {
        Ok(())
    } else {
        Err(InputError(
            "create-load-balancer requires --yes to confirm charges",
        ))
    }
}

pub(super) const CREATE: Operation = operation!(
    CreateLoadBalancerInput, || sdk::CreateLoadBalancerInput::new("", ""), create_load_balancer,
    "create-load-balancer", "CreateLoadBalancer",
    "Create using credits-only automated payment; a prepaid three-day hold and later connection and traffic charges apply.",
    &["Requires --yes. Automated payment holds credits for a prepaid three-day forecast; a recorded GNLB_4000 create held 176,000 VND (billing get-balances CashHolding), and deleting the load balancer did not release the hold within minutes; later connection and traffic charges apply. Delete does not promise a refund. On NotSettled inspect inventory and billing before another mutation."], [
        REQUIRED_NAME => required_id!(sdk::CreateLoadBalancerInput, name, REQUIRED_NAME, "Name"),
        PACKAGE_ID => required_id!(sdk::CreateLoadBalancerInput, package_id, PACKAGE_ID, "PackageID"),
        DESCRIPTION => string_field!(sdk::CreateLoadBalancerInput, description, DESCRIPTION, "Description", Requirement::Optional),
    ], Kind::Write, Some(confirm_create), Some("greennode globalloadbalancer create-load-balancer --name <name> --package-id <package-id> --yes")
);

pub(super) const DELETE: Operation = operation!(
    DeleteLoadBalancerInput, || sdk::DeleteLoadBalancerInput::new(""), delete_load_balancer,
    "delete-load-balancer", "DeleteLoadBalancer", "Delete a Layer 4 global load balancer",
    &["Requires --yes. `Deleted` is true only when the detail read returns 404 with the exact `global_load_balancer_not_found` error body; a detail that still returns the load balancer keeps waiting, and any other reply ends as NotSettled. Deletion is not a refund promise; later connection and traffic charges may apply. On NotSettled inspect inventory and billing before another mutation."], [
        LOAD_BALANCER_ID => required_id!(sdk::DeleteLoadBalancerInput, load_balancer_id, LOAD_BALANCER_ID, "LoadBalancerID"),
    ], Kind::DestructiveWrite, None, Some("greennode globalloadbalancer delete-load-balancer --load-balancer-id <load-balancer-id> --yes")
);
