# [VIRTUAL_NETWORKS]

`zirbana-virtual-networks` creates and changes private networks at AWS, Azure, DigitalOcean and Google Cloud from one declaration. A `Topology` names networks with their subnets, firewall rules, peerings and routes. `reconcile` brings the accounts to that state.

Suppliers are features: `aws`, `azure`, `digitalocean` and `google`. No feature is on by default. The library needs a nightly Rust toolchain and a Tokio runtime.

## [01]-[USE]

```toml
[dependencies]
ipnet = "2"
uuid = "1"
zirbana-accounts = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>", features = ["aws"] }
zirbana-virtual-networks = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>", features = ["aws"] }
```

This function creates a network that answers HTTPS for everyone over IPv4 and SSH for one office. It prints each change before it makes any.

```rust
use core::error::Error;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use ipnet::IpNet;
use uuid::Uuid;
use zirbana_accounts::Location;
use zirbana_accounts::aws::{Account, Credential, connect};
use zirbana_virtual_networks::resources::{IngressRule, Protocol};
use zirbana_virtual_networks::topology::{NetworkSpec, Observed, Source, SubnetSpec};
use zirbana_virtual_networks::{Networks, Topology};

pub async fn create_shop(owner: Uuid, office: IpNet) -> Result<Observed, Box<dyn Error>> {
    let config = connect(Credential::Environment, Some("us-west-2")).await;
    let account = Account::new(&config, Location { region: Some("us-west-2".to_owned()), zone: None });
    let https = IngressRule { protocol: Protocol::Tcp(443.into()), source: "0.0.0.0/0".parse()? };
    let ssh = IngressRule { protocol: Protocol::Tcp(22.into()), source: office };
    let network = NetworkSpec {
        owner,
        source: Source::Create,
        prefixes: BTreeSet::from(["10.20.0.0/16".parse()?]),
        ipv6: false,
        subnets: BTreeMap::from([("10.20.1.0/24".parse()?, SubnetSpec { location: Some("us-west-2a".to_owned()), ..SubnetSpec::default() })]),
        peers: BTreeSet::new(),
        ingress: Some(BTreeSet::from([https, ssh])),
    };
    let topology = Topology::new([("shop".to_owned(), Arc::new(account) as Arc<dyn Networks>, network)], BTreeMap::new())?;
    let observed = topology.observe(topology.keys()).await?;
    for (key, action) in topology.changes("shop", &observed)? {
        println!("{action} {key}");
    }
    Ok(topology.reconcile(None, Duration::from_mins(5)).await?)
}
```

Store `owner` before the first call. It marks the network and everything made in it, and a later run finds them by it. `Networks` is implemented for each account of [`zirbana-accounts`](../../cloud/accounts/README.md), so another supplier takes another account there.

## [02]-[LATER_RUNS]

Change the declaration and call `reconcile` again. Pass the `Topology` of the last successful run as `previous`, or what you dropped stays and costs money. Before that run, `removals` returns what it removes, and `changes` what it creates or changes. `NetworkSpec` serializes: store the specifications, and replace them only after a run returned `Ok`.

Use `Network::covers` to compare observed ranges with the prefixes and IPv6 choice of a saved declaration. AWS and Azure must report each declared block. DigitalOcean reports the default subnet range, which must lie inside a declared block. Google Cloud assigns ranges to subnets and reports none on the network. Read `Observation::ready` separately for changes still in progress.

After an error, a lost reply or a stopped program, call it again with the same values. When one change fails, the others go on, and a single error is returned. Until the next run, old and new firewall rules can be open together, and at Azure and DigitalOcean a new network can stand without a firewall.

Let one process at a time reconcile a network, as nothing here holds a lock. Runs at the same time can create an AWS network twice.

## [03]-[DECLARATION]

- `prefixes`: ranges of the network. AWS and Azure can add one later, and none can be removed or changed
- `ipv6`: at AWS alone, one more range that AWS picks. Subnets with an `ipv6` of their own get a part of it, and new machines there an address
- `subnets`: each with its range, its zone or region, and the names of its `machines`
- `routes` of a subnet: destination and the machine that leads there, or `None` to remove the route
- `peers`: other networks of the `Topology` at the same supplier
- `nat` of a subnet: [NAT gateway](#031-nat_gateways), through which its machines without a public address reach the internet
- `ingress`: traffic that can enter through the [firewall](#04-firewalls)

Pass the identity of each machine in `routes` to `Topology::new`. A missing identity defers only the routes through that machine. Runs let that machine forward at its supplier, and you turn on forwarding in its operating system. At AWS, only subnets that name a machine get the routes of a peering, and runs return the reason of a failed peering for up to 2 hours.

`source` says how a network or subnet comes into the declaration. `Create` makes it. `Read` uses the one with a native ID and never deletes it, but writes the rules and routes you state. `Adopt` names the native `id` and the ownership `mark` you expect, if any. Once adopted, the resource is deleted when it leaves the declaration.

### [03.1]-[NAT_GATEWAYS]

`addresses` states the reserved public addresses of a gateway. Without them, it gets one that goes with it.

| [INDEX] | [SUPPLIER]   | [GATEWAY]                                         | [TAKES]            |
| :-----: | :----------- | :------------------------------------------------ | :----------------- |
|  [01]   | AWS          | NAT gateway in the subnet you state as `uplink`   | `uplink`           |
|  [02]   | Azure        | NAT Gateway                                       | `timeouts` for TCP |
|  [03]   | DigitalOcean | NAT gateway                                       | `size`, `timeouts` |
|  [04]   | Google Cloud | Cloud NAT on a Cloud Router for that subnet alone | `timeouts`         |

- AWS: `uplink` has to lead to the internet itself, for which a new network needs `ingress`
- AWS: subnets with `nat` get no IPv6 route to the internet
- AWS: when a gateway fails, runs return the reason until AWS drops it, after about an hour
- Azure: `timeouts` are 4 to 120 whole minutes
- Azure: with `Read` as `source`, more than one subnet can use a gateway. Subnets attached to a gateway of somebody else are refused
- Google Cloud: `observe` does not list automatic addresses, and changed ones end open connections
- Google Cloud: each network and region holds five Cloud Routers. The gateway needs the default route to the internet, which a new network has

## [04]-[FIREWALLS]

`ingress` lists the traffic that may enter from outside. Machines of a network and of its `peers` reach each other, and outgoing traffic is free. An empty set closes all of yours. `None` closes the rules that `previous` stated and opens none, so a denial by somebody else does not stop that run. What lets the machines reach each other stays.

| [INDEX] | [SUPPLIER]   | [GUARDS]                                          |
| :-----: | :----------- | :------------------------------------------------ |
|  [01]   | AWS          | Instances launched without another security group |
|  [02]   | Azure        | Every machine in the declared subnets             |
|  [03]   | DigitalOcean | Droplets in the network at the time of the run    |
|  [04]   | Google Cloud | Every instance in the network                     |

You can lock yourself out or open too much:
- Nothing compares the rules with your own address. Before a run, look for a rule in `Topology::ingress` that `covers` it
- Azure and DigitalOcean refuse all other traffic once the firewall is attached, also to machines that already run
- `0.0.0.0/0` admits IPv4 alone. Add `::/0` for IPv6
- On AWS, `ingress`, even empty, routes each declared public subnet through the internet gateway using a separate table for each subnet
- New instances in those public subnets then get a public IPv4 address

`Firewall` lists other owners' rules in `unmanaged` and `undecoded`. When an unmanaged rule covers a request, `reconcile` leaves that rule with its owner and skips creating a duplicate. If the owner withdraws access, the next run opens the requested rule.

Provider implementations pass the requested rules and a priority allocator to `Firewall::new`. Only missing rules need a priority. Azure keeps the priorities of existing rules and assigns free priorities in request order, including when a subnet needs to rejoin its security group.

`reconcile` refuses a rule that a denial blocks in full. At Azure, a denial from the service tag `Internet` counts for every address, including private ranges. Partial denials and denials for individual machines appear in `undecoded`. Reads exclude network ACLs of private subnets at AWS, firewall policies at Google Cloud and security groups of network interfaces at Azure.

## [05]-[REMOVAL]

Remove the machines first, as suppliers refuse to delete a network in use. Then drop the network from the declaration and pass the former one as `previous`. A network that holds a subnet, peering or gateway of somebody else, or anything in its default subnet, is refused with their names. `occupants` lists who is in one subnet, yours too: machines, NAT gateways and anything else by its ID. At Google Cloud it lists machines and NAT gateways alone.

To keep a network and stop managing it, leave it out of `previous` too.

To move a subnet to another range, declare the new range and pass the former declaration as `previous`. Where the ranges overlap, the run opens your new rules and changes the routes of the other subnets, then removes the old subnet and creates the new one. If somebody still uses the old one, the run names them and writes nothing. DigitalOcean never removes the default subnet of a network, which has the lowest range you declared at first.

Keep the owner marks: tags on AWS and Azure, descriptions on Google Cloud, names on DigitalOcean. A resource without its mark counts as somebody else's.

## [06]-[PERMISSIONS]

- AWS: `ec2:Describe*`, `ec2:CreateTags`, and the EC2 actions that create, change and delete what you declare
- AWS with `ingress`: `ec2:ModifySubnetAttribute` and the actions for internet gateways and routes
- AWS with `nat`: `ec2:AllocateAddress` and `ec2:ReleaseAddress`
- AWS with `ipv6`: `ec2:ModifySubnetAttribute`
- AWS with a route through a machine: `ec2:ModifyNetworkInterfaceAttribute`
- Azure: `Network Contributor` on the resource group, and `Microsoft.Compute/virtualMachines/read` for a route through a machine
- DigitalOcean: `vpc`, `firewall`, `tag` and `droplet:read`, with `vpc_peering` for peerings and `nat_gateway` for NAT gateways
- Google Cloud: `roles/compute.networkAdmin`, and `roles/compute.securityAdmin` for firewall rules
- Google Cloud with a route through a machine: `roles/compute.instanceAdmin.v1`
