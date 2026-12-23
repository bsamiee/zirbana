# Virtual networks

`zirbana-virtual-networks` manages private networks at cloud providers: networks and subnets, route tables and routes, peerings, NAT gateways and firewalls. Every resource it creates carries its owner (a subnet at Azure through a tag on its network), so a lost reply is answered by reading the resource back, and a change or deletion refuses a resource that another owner holds or that changed since it was read.

Each provider is a feature: `aws`, `azure`, `digitalocean` and `google`. No feature is on by default.

| Resource       | AWS | Azure | DigitalOcean | Google Cloud |
| :------------- | :-: | :---: | :----------: | :----------: |
| Network        |  ●  |   ●   |      ●       |      ●       |
| Subnet         |  ●  |   ●   |      ●       |      ●       |
| Route table    |  ●  |   ●   |              |              |
| Route          |  ●  |   ●   |      ●       |      ●       |
| Peering        |  ●  |   ●   |      ●       |      ●       |
| Ingress        |  ●  |   ●   |              |      ●       |
| NAT gateway    |     |       |      ●       |              |
| Cloud firewall |     |       |      ●       |              |

## Use

```toml
[dependencies]
uuid = { version = "1", features = ["v4"] }
zirbana-accounts = { version = "0.0.0", features = ["digitalocean"] }
zirbana-virtual-networks = { version = "0.0.0", features = ["digitalocean"] }
```

```rust
use uuid::Uuid;
use zirbana_accounts::ProviderError;
use zirbana_accounts::digitalocean::Client;
use zirbana_virtual_networks::Outcome;
use zirbana_virtual_networks::networks::{Lookup, Network, NetworkSpec, Networks, digitalocean};

pub async fn network(token: &str, request: Uuid) -> Result<Option<Network>, ProviderError> {
    let networks = Networks::Digitalocean(digitalocean::Networks { client: Client::connect(token)?, region: "fra1".to_owned() });
    let spec = NetworkSpec { prefixes: vec!["10.20.0.0/16".parse().map_err(ProviderError::sdk(networks.provider(), "read the range"))?], subnets: Vec::new() };
    match networks.read(Lookup::Owner("shop")).await? {
        Some(found) => Ok(Some(found)),
        None => match networks.create(&spec, "shop", request).await? {
            Outcome::Ready(created) => Ok(Some(created)),
            Outcome::Pending { .. } => Ok(None),
        },
    }
}
```

## Internet access

New networks at AWS, Azure and Google Cloud refuse traffic from outside, and AWS gives them no gateway. Call `Networks::enable_internet_access` after creating the subnets, and again until it returns no operation:

```rust
use std::collections::BTreeSet;

use uuid::Uuid;
use zirbana_accounts::ProviderError;
use zirbana_virtual_networks::Operation;
use zirbana_virtual_networks::internet_access::Ingress;
use zirbana_virtual_networks::networks::{Network, NetworkSpec, Networks};

pub async fn open(networks: &Networks, network: &Network, spec: &NetworkSpec) -> Result<Option<Operation>, ProviderError> {
    let ingress = Ingress { sources: BTreeSet::from([ipnet::Ipv4Net::default()]), tcp_ports: [22, 80, 443].into(), udp_ports: [443].into() };
    networks.enable_internet_access(network, spec, &ingress, "shop", Uuid::new_v4()).await
}
```

- AWS attaches an internet gateway with a `0.0.0.0/0` route, admits the ingress in the default security group and gives every subnet public addresses
- Azure admits the ingress in a network security group of every subnet that has none
- Google Cloud admits the ingress and traffic between machines of the network through firewall rules
- Each call compares before it writes, so changed ingress replaces the rules of the earlier call. `Networks::delete` removes what it made

## Changes

- `Outcome::Pending` holds the provider's operation. Store it, then pass it to `status` to learn whether the change is pending, finished or expired
- Requests take an ID chosen by the caller. Sending the same ID again continues the same change at AWS, Azure and Google Cloud
- `routes::Routes` covers route tables on AWS and Azure and tagged static routes on Google Cloud. `routes::digitalocean` covers routes of a DigitalOcean subnet
- `peerings::Peerings::between` connects two networks of one provider across accounts and regions, and requests, accepts and removes both sides
