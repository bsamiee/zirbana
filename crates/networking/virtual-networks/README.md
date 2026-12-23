# Virtual networks

`zirbana-virtual-networks` manages private networks at cloud providers: networks and subnets, route tables and routes, peerings, NAT gateways and firewalls. Every resource it creates carries its owner, so a lost reply is answered by reading the resource back, and a change or deletion refuses a resource that another owner holds or that changed since it was read.

Each provider is a feature: `aws`, `azure`, `digitalocean` and `google`. No feature is on by default.

| Resource       | AWS | Azure | DigitalOcean | Google Cloud |
| :------------- | :-: | :---: | :----------: | :----------: |
| Network        |  ●  |   ●   |      ●       |      ●       |
| Subnet         |  ●  |   ●   |      ●       |      ●       |
| Route table    |  ●  |   ●   |              |              |
| Route          |  ●  |   ●   |      ●       |      ●       |
| Peering        |  ●  |   ●   |      ●       |      ●       |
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

## Changes

- `Outcome::Pending` holds the provider's operation. Store it, then pass it to `status` to learn whether the change is pending, finished or expired
- Requests take an ID chosen by the caller. Sending the same ID again continues the same change at AWS, Azure and Google Cloud
- `routes::Routes` covers route tables on AWS and Azure and tagged static routes on Google Cloud. `routes::digitalocean` covers routes of a DigitalOcean subnet
- `peerings::Peerings::between` connects two networks of one provider across accounts and regions, and requests, accepts and removes both sides
