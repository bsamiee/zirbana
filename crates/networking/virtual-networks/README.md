# [VIRTUAL_NETWORKS]

`zirbana-virtual-networks` finds, adopts, creates, changes and removes private networks at cloud providers: networks, subnets, firewalls, peerings, NAT gateways, IP forwarding and route tables.

Each provider is a feature: `aws`, `azure`, `digitalocean` and `google`. No feature is on by default. A feature makes the account type of `zirbana-accounts` a `Supplier` of every resource in the table, and `Networks` joins those suppliers. Implement them for a type of your own to add another provider. `Networks::nat_gateways` returns a supplier where the provider has the resource.

| [INDEX] | [RESOURCE]    | [AWS] | [AZURE] | [DIGITALOCEAN] | [GOOGLE_CLOUD] |
| :-----: | :------------ | :---: | :-----: | :------------: | :------------: |
|  [01]   | Network       |  Yes  |   Yes   |      Yes       |      Yes       |
|  [02]   | Subnet        |  Yes  |   Yes   |      Yes       |      Yes       |
|  [03]   | Firewall      |  Yes  |   Yes   |      Yes       |      Yes       |
|  [04]   | Peering       |  Yes  |   Yes   |      Yes       |      Yes       |
|  [05]   | NAT gateway   |  No   |   No    |      Yes       |       No       |
|  [06]   | IP forwarding |  Yes  |   Yes   |     Always     |      Yes       |
|  [07]   | Route table   |  Yes  |   Yes   |     Routes     | Tagged routes  |

## [01]-[USE]

```toml
[dependencies]
ipnet = "2"
uuid = "1"
zirbana-accounts = { version = "0.0.0", features = ["aws"] }
zirbana-virtual-networks = { version = "0.0.0", features = ["aws"] }
```

```rust
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use ipnet::IpNet;
use uuid::Uuid;
use zirbana_accounts::ProviderError;
use zirbana_accounts::aws::Account;
use zirbana_virtual_networks::Topology;
use zirbana_virtual_networks::resources::{IngressRule, Protocol};
use zirbana_virtual_networks::topology::{NetworkSpec, Observed, Source, SubnetSpec};

pub async fn shop(account: Account, owner: Uuid, office: IpNet) -> Result<Observed, ProviderError> {
    let range = |text: &str| text.parse::<IpNet>().map_err(ProviderError::sdk(zirbana_accounts::Provider::Aws, "read the range"));
    let web = IngressRule { protocol: Protocol::Tcp(443.into()), source: range("0.0.0.0/0")? };
    let ssh = IngressRule { protocol: Protocol::Tcp(22.into()), source: office };
    let network = NetworkSpec {
        owner,
        source: Source::Create,
        prefixes: BTreeSet::from([range("10.20.0.0/16")?]),
        subnets: BTreeMap::from([(range("10.20.1.0/24")?, SubnetSpec { location: Some("us-west-2a".to_owned()), ..SubnetSpec::default() })]),
        peers: BTreeSet::new(),
        ingress: Some(BTreeSet::from([web, ssh])),
    };
    let topology = Topology::new([("shop".to_owned(), Arc::new(account) as _, network)], BTreeMap::new())?;
    topology.reconcile(None, Duration::from_mins(5)).await
}
```

`reconcile` is the one way to run a `Topology`. It reads the account and refuses what cannot be done before it changes anything. It then creates what is missing, opens rules before it closes others, and removes what `previous` holds and the new `Topology` no longer names. Resources that do not depend on each other change at the same time. Call it again with the same values after an interruption.

Networks can change their name, supplier account or `Source` between `previous` and the new `Topology`. Resources found again under their native ID stay. Drop a subnet in one run and declare another over its range in the next, because removals come last.

## [02]-[OWNERSHIP]

- `NetworkSpec::owner` identifies one network and everything made in it. Each network of a `Topology` has its own
- Tags record the owner on AWS and Azure, descriptions on Google Cloud and names on DigitalOcean
- Names also record it on Azure subnets and on Azure and Google Cloud peerings
- `Source::Create` makes the resource, `Source::Read` uses one that exists and `Source::Adopt` takes over its management
- DigitalOcean, Google Cloud and Azure subnets keep no mark on an adopted resource. Record the adoption yourself
- Every change and removal refuses a resource with another owner
- `discover` on `dyn Networks` streams every resource of the account and location, including those of other owners

## [03]-[STEPS]

Callers that record each step run it through [`zirbana-provisioning`](../../infrastructure/provisioning/README.md):
- `keys` lists the resources of the `Topology`, and `dependencies` names what each one needs first
- `observe` reads a set of keys with the resources they refer to, and `changes` returns what remains to do for one network
- `Group` is a `Supplier` over the keys that one recorded request covers, such as both sides of a peering
- `Step::create`, `change` and `remove` of `zirbana-provisioning` take a `Group`
- `Goal::Stated` brings the keys to their declaration, `Goal::Usable` stops once they serve, and `Goal::Absent` removes them with what they enclose
- `ProviderError::rejected` is false after a lost reply. The next read decides what is left to do

## [04]-[FIREWALLS]

- New firewalls hold every stated rule before they filter traffic
- `Part::Firewall` opens rules, and `Part::Ingress` then closes those of the owner that are no longer stated
- Traffic inside the network and from its peers is admitted. `Topology::ingress` returns the stated rules with the ranges a provider needs for it
- `Firewall::ingress` holds rules of the owner, and `unmanaged` holds rules of others that reach every machine
- Wider rules of another owner satisfy a request
- `undecoded` describes each rule the package cannot compare. It can open or close more than the listed rules
- `ingress: None` leaves the firewall alone. After a declaration that had rules, it closes them and keeps the firewall in place
- AWS writes to the default security group and attaches an internet gateway. Public subnets get a route to it and public addresses
- AWS subnets with a default route of their own get the rules alone
- Azure writes to one network security group and attaches it to subnets that have none
- Google Cloud writes one firewall rule per protocol and IP family, which lists every source
- DigitalOcean writes to a cloud firewall on the tag `vpc:<ID>`. Droplets take the tag from it, or at creation from `zirbana-compute`
- DigitalOcean firewalls stay while a Droplet would stand without one, and their removal is refused

## [05]-[ROUTES]

- `SubnetSpec::routes` maps a destination to the machine that forwards it, and `None` removes the route to that destination
- Pass each forwarding machine to `Topology::new` once it exists. Until then `reconcile` skips route tables that lead to it
- NAT gateways and peerings route themselves where the provider needs a route
- Forwarding of a running machine is turned on at AWS, Azure and Google Cloud. Azure records who did it in the tag `ip-forwarding` of the interface
- Google Cloud keeps the earlier route for a minute after its replacement was made, until every machine follows the new one
- DigitalOcean records no owner on a route. State a dropped destination as `None`, or pass the previous `Topology` to `reconcile`
