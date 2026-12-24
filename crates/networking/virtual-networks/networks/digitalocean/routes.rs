use std::collections::BTreeMap;

use ipnet::IpNet;
use itertools::Itertools;
use reqwest::Method;
use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;
use zirbana_accounts::{Observation, Owner, ProviderError, Refusal, Submission};

use super::{DROPLET, Networks, PROVIDER};
use crate::resources::{NextHop, Resource, Route, RouteTable};

// --- [VALUES] --------------------------------------------------------------------------

const NAT_GATEWAY: &str = "do:nat_gateway:";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
pub(super) struct Native {
    id: String,
    destination_cidr: IpNet,
    target_urns: Vec<String>,
    modifiable: Option<bool>,
}

impl From<Native> for Route {
    fn from(native: Native) -> Self {
        let next_hop = native.target_urns.iter().exactly_one().ok().and_then(|urn| {
            let machine = urn.strip_prefix(DROPLET).map(|id| NextHop::Machine(id.to_owned()));
            machine.or_else(|| urn.strip_prefix(NAT_GATEWAY).map(|id| NextHop::NatGateway(id.to_owned())))
        });
        Self { destination: native.destination_cidr, id: native.id, next_hop, owned: false, ready: true }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Networks {
    pub(super) async fn routes(&self, network: &str, subnet: &str) -> Result<Vec<Native>, ProviderError> { self.0.client.list(["vpcs", network, "subnets", subnet, "routes"], []).await }

    pub(super) async fn put_routes(&self, (network, subnet): (&str, &str), routes: &BTreeMap<IpNet, Option<NextHop>>, found: Option<&Observation<Resource>>) -> Result<Submission, ProviderError> {
        let path = ["vpcs", network, "subnets", subnet, "routes"];
        let held = found.and_then(|found| found.observed.try_as_route_table_ref()).into_iter().flat_map(|table| &table.routes);
        let held = held.map(|route| (route.destination, route)).collect::<BTreeMap<_, _>>();
        for (destination, hop) in routes {
            let target = match hop {
                Some(NextHop::Machine(id)) => Some(format!("{DROPLET}{id}")),
                Some(NextHop::NatGateway(id)) => Some(format!("{NAT_GATEWAY}{id}")),
                Some(_) => return Err(PROVIDER.refuse(subnet, Refusal::Unsupported("a route needs a machine or NAT gateway"))),
                None => None,
            };
            match (held.get(destination), target) {
                (Some(route), Some(_)) if route.next_hop == *hop => {}
                (Some(route), Some(target)) => self.0.client.submit(Method::PATCH, path.into_iter().chain([route.id.as_str()]), Some(&json!({ "target_urns": [target] }))).await?,
                (None, Some(target)) => self.0.client.submit(Method::POST, path, Some(&json!({ "destination_cidr": destination, "target_urns": [target] }))).await?,
                (Some(route), None) => self.0.client.delete(path.into_iter().chain([route.id.as_str()])).await?,
                (None, None) => {}
            }
        }
        Ok(Submission::new(subnet, None))
    }

    pub(super) async fn delete_routes(&self, table: &RouteTable) -> Result<(), ProviderError> {
        for (subnet, route) in table.subnets.iter().cartesian_product(&table.routes) {
            self.0.client.delete(["vpcs", &table.network, "subnets", subnet, "routes", &route.id]).await?;
        }
        Ok(())
    }
}

pub(super) fn table(network: &str, subnet: &str, owner: Option<Uuid>, routes: Vec<Native>) -> Observation<Resource> {
    let (routes, inherited): (Vec<_>, Vec<_>) = routes.into_iter().partition(|route| route.modifiable == Some(true));
    let table = RouteTable {
        network: network.to_owned(),
        subnets: [subnet.to_owned()].into(),
        routes: routes.into_iter().map(Route::from).collect(),
        inherited: inherited.into_iter().map(Route::from).collect(),
    };
    Observation::new(subnet, subnet, owner.map(Owner::Request), true, table.into())
}
