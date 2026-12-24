# [VIRTUAL_NETWORKS]

`zirbana-virtual-networks` manages private networks at cloud providers: networks and subnets, route tables and routes, peerings, NAT gateways and firewalls. Every resource it creates carries its owner (a subnet at Azure through a tag on its network). A change or deletion refuses a resource that another owner holds or that changed since it was read.

Each provider is a feature: `aws`, `azure`, `digitalocean` and `google`. No feature is on by default. `Networks` also holds any other `NetworkProvider`.

| [INDEX] | [RESOURCE]  | [AWS] | [AZURE] | [DIGITALOCEAN] | [GOOGLE_CLOUD] |
| :-----: | :---------- | :---: | :-----: | :------------: | :------------: |
|  [01]   | Network     |   ●   |    ●    |       ●        |       ●        |
|  [02]   | Subnet      |   ●   |    ●    |       ●        |       ●        |
|  [03]   | Route table |   ●   |    ●    |                |                |
|  [04]   | Route       |   ●   |    ●    |       ●        |       ●        |
|  [05]   | Peering     |   ●   |    ●    |       ●        |       ●        |
|  [06]   | Ingress     |   ●   |    ●    |       ●        |       ●        |
|  [07]   | NAT gateway |       |         |       ●        |                |

## [01]-[USE]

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
use zirbana_virtual_networks::networks::{Network, NetworkSpec, Networks, digitalocean};

pub async fn network(token: &str, request: Uuid) -> Result<Outcome<Network>, ProviderError> {
    let networks = Networks::from(digitalocean::Networks { client: Client::connect(token)?, region: "fra1".to_owned() });
    let spec = NetworkSpec { prefixes: vec!["10.20.0.0/16".parse().map_err(ProviderError::sdk(networks.provider(), "read the range"))?], subnets: Vec::new() };
    networks.create(&spec, "shop", request).await
}
```

## [02]-[INTERNET_ACCESS]

New networks at AWS, Azure and Google Cloud refuse traffic from outside, and AWS gives them no gateway. DigitalOcean admits every address until the first call below. Read what a network admits with `Networks::internet_access`, then call `Networks::enable_internet_access` with every rule it should admit, and again until it returns no operation:

```rust
use std::collections::BTreeSet;

use uuid::Uuid;
use zirbana_accounts::{Operation, ProviderError};
use zirbana_virtual_networks::internet_access::{IngressRule, Protocol};
use zirbana_virtual_networks::networks::{Network, NetworkSpec, Networks};

pub async fn open(networks: &Networks, network: &Network, spec: &NetworkSpec, office: ipnet::IpNet) -> Result<Option<Operation>, ProviderError> {
    let everyone = ipnet::IpNet::V4(ipnet::Ipv4Net::default());
    let ingress = BTreeSet::from([(22, office), (443, everyone)].map(|(port, source)| IngressRule { protocol: Protocol::Tcp, port, source }));
    match networks.internet_access(Some(network), spec, "shop").await?.matches(&ingress) {
        true => Ok(None),
        false => networks.enable_internet_access(network, spec, &ingress, "shop", Uuid::new_v4()).await,
    }
}
```

- AWS attaches an internet gateway with a `0.0.0.0/0` route, admits the rules in the default security group and gives every subnet public addresses
- Azure admits the rules in a network security group of every subnet that has none
- Google Cloud admits the rules and traffic between machines of the network through firewall rules, one per source
- DigitalOcean admits the rules, private addresses and all outbound traffic through a cloud firewall on the tag `vpc:<ID>`
- Droplets take that tag from `enable_internet_access`, or at creation from `zirbana-compute`
- `unmanaged` holds rules of another owner, which every change leaves in place. `Networks::delete` removes what `enable_internet_access` made

## [03]-[CHANGES]

- `Outcome::Pending` holds the provider's operation. Store it, then pass it to `status` to learn whether the change is pending, finished or expired
- `create`, `create_subnet` and `create_table` return what their owner already holds. A held network or subnet of another address range is refused
- After Azure reports an asynchronous subnet deletion complete, `forget_subnet` removes its ownership tag from the virtual network
- `ProviderError::rejected` is false after a lost reply. Read the resource by its owner before creating it again
- Google Cloud changes and AWS route tables also continue under the same request ID
- AWS has no request ID for networks or subnets, and a new one can take time to appear under its owner
- `routes::Routes` covers route tables on AWS and Azure, tagged static routes on Google Cloud and routes of a DigitalOcean subnet
- `peerings::Peerings::between` connects a pair of networks of one provider across accounts and regions, and requests, accepts and removes both sides
