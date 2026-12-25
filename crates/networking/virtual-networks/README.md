# [VIRTUAL_NETWORKS]

`zirbana-virtual-networks` creates and changes private networks at AWS, Azure, DigitalOcean and Google Cloud from one declaration. A `Topology` names networks with their subnets, firewall rules, peerings and routes. `reconcile` brings the accounts to that state.

Suppliers are features: `aws`, `azure`, `digitalocean` and `google`. No feature is on by default. The library needs a nightly Rust toolchain and a Tokio runtime.

## [01]-[USE]

```toml
[dependencies]
ipnet = "2"
uuid = "1"
zirbana-accounts = { version = "0.0.0", features = ["aws"] }
zirbana-virtual-networks = { version = "0.0.0", features = ["aws"] }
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

After an error, a lost reply or a stopped program, call it again with the same values. When one change fails, the others go on, and a single error is returned. Until the next run, old and new firewall rules can be open together, and at Azure and DigitalOcean a new network can stand without a firewall.

Let one process at a time reconcile a network, as nothing here holds a lock. Runs at the same time can create an AWS network twice.

## [03]-[DECLARATION]

- `prefixes`: ranges of the network. AWS and Azure can add one later, and none can be removed or changed
- `ipv6`: at AWS alone, one more range that AWS picks. Each subnet with an `ipv6` of its own gets a part of it, and new machines there an address. A subnet with `nat` gets no IPv6 route to the internet
- `subnets`: each with its range, its zone or region, and the names of its `machines`
- `routes` of a subnet: destination and the machine that leads there, or `None` to remove the route. Pass the identity of that machine to `Topology::new`. Until you do, the route is skipped without an error. The run lets the machine forward at its supplier, and you turn on forwarding in its operating system
- `peers`: other networks of the `Topology` at the same supplier. At AWS, only subnets that name a machine get the routes of a peering. If AWS fails a peering, runs return its reason for up to 2 hours
- `nat` of a subnet: NAT gateway, through which its machines without a public address reach the internet
- `nat` at AWS: a gateway in the subnet you state as `uplink`, which leads to the internet itself. It takes no `size` or `timeouts`, and a new network needs `ingress` for it. Without `addresses` it gets an Elastic IP that is released with it. If AWS cannot create it, runs return the reason until AWS drops the failed gateway, after about an hour
- `nat` at Google Cloud: a Cloud Router with Cloud NAT for that subnet alone, without `size` or `uplink`. It takes the reserved addresses you state, or automatic ones, which `observe` does not list. Changed addresses end open connections. Google allows five Cloud Routers for each network and region. The gateway needs the default route to the internet, which a new network has
- `nat` at Azure: a NAT gateway with the public IP addresses you state, or a new one that is deleted with it. It takes no `size` or `uplink`
- `timeouts` of `nat` at Azure: for TCP alone, 4 to 120 whole minutes
- `source` of `nat` at Azure: with `Read`, more than one subnet can use a gateway. A subnet attached to a gateway of somebody else is refused
- `ingress`: traffic that may enter, below

`source` says how a network or subnet comes into the declaration. `Create` makes it. `Read` uses the one with a native ID and never deletes it, but writes the rules and routes you state. `Adopt` takes it over, and deletes it when it later leaves the declaration.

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
- On AWS, any `ingress`, even an empty set, attaches an internet gateway and gives new instances in the declared subnets a public IPv4 address. Its route also applies to subnets you did not declare

Rules of others are never changed. `Firewall`, which `observe` returns, holds them in `unmanaged` and `undecoded`. `reconcile` refuses a rule of yours that a denial shuts out as a whole. At Azure, a denial from the service tag `Internet` counts for every address, so it also refuses a stated private range. Denials of a part, or of single machines, are in `undecoded` alone. Some are never read: network ACLs of private subnets at AWS, firewall policies at Google Cloud, and security groups of network interfaces at Azure.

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
