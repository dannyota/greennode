//! Read GreenNode network resources.

mod bandwidth;
mod connectivity;
mod endpoint_filters;
mod endpoint_models;
mod endpoint_quote;
mod endpoint_quote_scope;
mod endpoint_writes;
mod endpoints;
mod inventory;
mod mutations;
mod nat;
mod nat_catalog;
mod nat_create;
mod nat_models;
mod nat_quote;
mod nat_writes;
mod prices;
mod route_inventory;
mod routes;
mod security_group_writes;
mod server_reads;
mod virtual_ip;
mod virtual_ip_writes;
mod vpc;
mod vpn;
mod wire;

pub use crate::model::server::Zone;
pub use bandwidth::{BandwidthPackage, ListBandwidthPackagesInput, ListBandwidthPackagesOutput};
pub use connectivity::{
    ElasticNetworkInterface, Interconnect, ListInterconnectsInput, ListInterconnectsOutput,
    ListNetworkInterfacesInput, ListNetworkInterfacesOutput, ListPeeringsInput, ListPeeringsOutput,
    ListWanIpsInput, ListWanIpsOutput, Peering, WanIp,
};
pub use endpoint_models::{Endpoint, EndpointTag, VNetworkRegion};
pub use endpoint_quote::*;
pub use endpoint_writes::*;
pub use endpoints::*;
pub use nat::{
    GetNatInstanceInput, GetNatInstanceOutput, ListNatInboundRulesInput, ListNatInboundRulesOutput,
    NatDetail, NatInboundRule,
};
pub use routes::{
    GetRouteTableInput, GetRouteTableOutput, ListRouteTableRoutesInput, ListRouteTableRoutesOutput,
    ListRouteTablesInput, ListRouteTablesOutput, Route, RouteTable, RouteTableRoute,
};
pub use virtual_ip::{
    AddressPair, GetVirtualIpAddressInput, GetVirtualIpAddressOutput,
    ListAddressPairsByVirtualIpAddressInput, ListAddressPairsByVirtualIpAddressOutput,
    ListAddressPairsByVirtualSubnetInput, ListAddressPairsByVirtualSubnetOutput,
    ListAllVirtualIpAddressAddressPairsInput, ListAllVirtualIpAddressAddressPairsOutput,
    ListVirtualIpAddressesInput, ListVirtualIpAddressesOutput, VirtualIpAddress,
};
pub use vpn::{
    ListVpnConnectionsInput, ListVpnConnectionsOutput, VpnConnection, VpnPackage, VpnPhase1Config,
    VpnPhase2Config, VpnProject, VpnSite, VpnSubnet, VpnTunnel, VpnVpc,
};

pub use nat_catalog::*;
pub use nat_create::{CreateNatInstanceInput, CreateNatInstanceOutput};
pub use nat_models::*;
pub use nat_quote::*;
pub use nat_writes::*;
pub use prices::*;
pub use security_group_writes::*;
pub use server_reads::*;
pub use virtual_ip_writes::*;

pub use vpc::*;
pub(crate) use vpc::{exposure_invalid, read_security_group_exposure};

use std::sync::{Arc, OnceLock};

use crate::config::Session;
use crate::{Config, Error, Failure, WriteDispatch};

/// Client for network operations.
#[derive(Clone)]
pub struct Client {
    session: Arc<Session>,
    region: String,
    endpoint_zone: Arc<OnceLock<EndpointZone>>,
    endpoint_verified_zone: Arc<OnceLock<EndpointZone>>,
}

#[derive(Clone)]
struct EndpointZone {
    value: String,
    #[cfg(any(test, feature = "test-support"))]
    flow: crate::wire::product::exit::flow::CachedIdentifier,
    #[cfg(test)]
    proof: Option<crate::wire::product::guard::CachedProof>,
}

impl EndpointZone {
    fn new(value: String, _operation: &'static str) -> Self {
        Self {
            value,
            #[cfg(any(test, feature = "test-support"))]
            flow: crate::wire::product::exit::flow::CachedIdentifier::new(_operation),
            #[cfg(test)]
            proof: None,
        }
    }

    fn get(&self) -> &String {
        #[cfg(test)]
        if let Some(proof) = &self.proof {
            proof.register_flow();
            return &self.value;
        }
        #[cfg(any(test, feature = "test-support"))]
        self.flow.register(&self.value);
        &self.value
    }
}

impl Client {
    /// Shares the configuration's session without performing I/O.
    pub fn new(config: &Config) -> Self {
        Self {
            session: Arc::clone(config.session()),
            region: config.region().to_owned(),
            endpoint_zone: Arc::new(OnceLock::new()),
            endpoint_verified_zone: Arc::new(OnceLock::new()),
        }
    }
}

fn failure<T>(error: Error) -> Failure<T> {
    Failure::new(error, None, WriteDispatch::NotAWrite)
}

#[cfg(test)]
mod tests;
