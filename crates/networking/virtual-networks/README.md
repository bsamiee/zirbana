# [VIRTUAL_NETWORKS]

`zirbana-virtual-networks` creates and changes private networks at AWS, Azure, DigitalOcean and Google Cloud from one declaration. A `Topology` names networks with their subnets, firewall rules, peerings and routes. `reconcile` brings the accounts to that state, and runs again after an interruption.

Suppliers are features: `aws`, `azure`, `digitalocean` and `google`. No feature is on by default. The library needs a nightly Rust toolchain and a Tokio runtime. Implement `Networks` for a type of your own to add a supplier. What a Zirbana deployment does with networks stands in [its design](../../../docs/design/networks.md).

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

Store `owner` before the first call. It marks the network and everything made in it, and a later run finds them by it.

## [02]-[RUNS]

`reconcile` reads the accounts, works out all changes and makes them in this order:
1. Networks, then their subnets and peerings
2. NAT gateways, forwarding on machines and new firewall rules, once their subnets stand
3. Route tables, and the end of firewall rules you no longer state, once the new rules stand
4. Removal of what left the declaration, once every other change succeeded

Independent changes run at the same time, and `limit` bounds each one, not the whole run. When one fails, the others go on without those that need it. `reconcile` then returns a single error, which says nothing about the rest.

Pass the `Topology` of the last successful run as `previous`. The library keeps no record of its own, so without it, networks, subnets, gateways and peerings you dropped stay. `NetworkSpec` serializes: store the specifications, and replace them only after a run returned `Ok`.

After an error, a lost reply or a stopped program, call `reconcile` again with the same values. It reads what exists and continues. Until then, this stands:

| [INDEX] | [CUT_AFTER]                | [STATE]                                                                                        |
| :-----: | :------------------------- | :--------------------------------------------------------------------------------------------- |
|  [01]   | Network and subnets        | AWS and Google Cloud admit nothing from outside, Azure and DigitalOcean have no firewall there |
|  [02]   | Firewall, not yet attached | Subnets at Azure or Droplets at DigitalOcean without a firewall                                |
|  [03]   | New rules                  | Old and new rules open together                                                                |
|  [04]   | All changes                | Dropped networks, subnets and gateways that still exist and cost money                         |

Let one process at a time reconcile a network, as nothing here holds a lock. Simultaneous runs can create an AWS network twice. Later runs then stop with `more than one resource`, until you delete one of them at AWS.

## [03]-[OWNERSHIP]

`Source` says how a network, subnet or NAT gateway comes into the declaration:
- `Create` makes it, and finds it again by its owner
- `Read` uses the one with this native ID and never deletes it. State all ranges it has
- `Adopt` takes over the one with this native ID. When it later leaves the declaration, it is deleted

Firewall rules, routes and peerings you state for a `Read` network are written all the same. To keep a network and stop managing it, leave it out of `previous` too. Names and `Source` can change between runs, as long as the owner stays.

Owners are recorded in tags on AWS and Azure, in descriptions on Google Cloud and in names on DigitalOcean. Rules on AWS and Azure hold them in their description. Do not edit these, since the library then takes the resource for somebody else's. DigitalOcean, Google Cloud and Azure subnets keep no mark of an adoption, so nothing stops a second program from adopting the same one.

## [04]-[FIREWALLS]

`NetworkSpec::ingress` lists the traffic that may enter. Outgoing traffic is not restricted.

| [INDEX] | [SUPPLIER]   | [WRITES]                                                           | [GUARDS]                                        |
| :-----: | :----------- | :----------------------------------------------------------------- | :---------------------------------------------- |
|  [01]   | AWS          | Rules in the default security group                                | Instances launched without another group        |
|  [02]   | Azure        | One security group, attached to each declared subnet               | Every machine in these subnets                  |
|  [03]   | DigitalOcean | One cloud firewall for the tag `vpc:<ID>`                          | Every Droplet in the network, tagged by the run |
|  [04]   | Google Cloud | One rule per protocol, port range and IP version, with all sources | Every instance in the network                   |

You can lock yourself out or open too much:
- Nothing compares the rules with your own address. Before a run, look for a rule in `Topology::ingress` that `covers` it
- New rules open before old ones close, but the old ones do close, even when the new ones do not admit you
- `0.0.0.0/0` admits IPv4 alone. Add `::/0` for IPv6
- Azure and DigitalOcean refuse all other traffic from outside once the firewall is attached, also to machines that already run
- Droplets somebody creates by hand in the network have no firewall of this library until the next run
- `ingress: None` closes the rules that `previous` stated, and leaves the rest alone. Without `previous`, your old rules stay open
- `Some` with an empty set closes all your rules and admits only traffic inside the network and from `peers`

On AWS, `Some` also connects the network to the internet, even with an empty set. The run attaches an internet gateway unless there is one, and gives new instances in the declared subnets a public IPv4 address. It leads `0.0.0.0/0` of the main route table to the gateway, which also applies to subnets you did not declare. Declared subnets with a default route through a machine stay private.

With `Some`, machines of a network and of its `peers` reach each other. The library writes rules for that at DigitalOcean and Google Cloud, and on AWS for the peers. Otherwise it relies on what the supplier made: the default security group's rule for itself on AWS, and `AllowVnetInBound` at Azure. Google Cloud networks created with `None` admit nothing, not even between their machines.

Rules somebody else made are never changed or closed. `Firewall` reports them beside yours, which are in `ingress`:
- `unmanaged` holds those that apply to the whole network
- `undecoded` describes the others: rules for single machines or other security groups, those that a denial cuts into, and all that deny
- `blocked` holds those of your rules that denials of somebody else shut out as a whole, each with these denials. `admits` is false for them

`blocked` also holds stated rules that no run has written yet. `reconcile` refuses a stated rule in it and names the denials, before it writes anything. Denials of a part, such as single addresses of a wider range, stop no run. Neither do those for single machines, so read `undecoded` before you rely on the rest.

Your rules have priority 1000 at Google Cloud. At Azure, each takes the lowest free priority from 100 up and keeps it. At DigitalOcean, a denial wins over every rule. Some denials are never read: network ACLs at AWS, firewall policies at Google Cloud, and security groups of network interfaces at Azure.

If an unmanaged rule covers one of yours, yours is not written. When its owner deletes it, that traffic is shut out until your next run.

## [05]-[ROUTES_AND_PEERINGS]

`SubnetSpec::routes` leads a destination through a machine, and `None` removes the route. The machine must be in the `machines` of one subnet. Pass its identity to `Topology::new` once it exists. Until then `reconcile` skips the route table and returns `Ok`, while `changes` keeps listing it.

At AWS, Azure and Google Cloud the run allows the machine to forward. Its operating system has to forward too, which you configure yourself.

- AWS and Azure give the subnet a route table. AWS loses routes that others add to that table, and Azure keeps them
- DigitalOcean records no owner on routes. Pass `previous`, or state a dropped destination as `None`
- Google Cloud applies routes by a network tag. The run tags only machines of the subnet that you passed to `Topology::new`
- Google Cloud keeps a replaced route for a minute beside the new one, so set `limit` well above that

`peers` connects networks of one `Topology` at the same supplier, and it is enough when one of them names the other. AWS also needs routes for a peering. The run writes them only between subnets that name a machine in `machines`.

`SubnetSpec::nat` gives a DigitalOcean subnet a NAT gateway and the route to it.

## [06]-[REFUSALS]

`Topology::new` sends no request. It refuses networks that share an owner, new subnets outside their network, repeated destinations of routes, and peers with overlapping ranges or at different suppliers. It does not compare the subnets of a network with each other. What the run creates also has to meet these limits:

| [INDEX] | [SUPPLIER]   | [NETWORK]                                  | [SUBNET]                         | [REFUSED_BESIDES]                         |
| :-----: | :----------- | :----------------------------------------- | :------------------------------- | :---------------------------------------- |
|  [01]   | AWS          | IPv4, `/16` to `/28`, one private block    | Same, or IPv6 `/44` to `/64`     | NAT gateway                               |
|  [02]   | Azure        | At least one IPv4 range                    | IPv4, `/2` to `/29`              | NAT gateway, ICMP from an IPv6 source     |
|  [03]   | DigitalOcean | Private IPv4, `/16` to `/28`               | Same                             | IPv6 routes, NAT gateway without `size`   |
|  [04]   | Google Cloud | Not compared, as subnets alone hold ranges | IPv4, `/4` to `/29`, in a region | NAT gateway, route into a declared subnet |

`reconcile` stops before the first change when a resource has another owner, is outside the selected region, or would lose a range or move. Networks can gain ranges at AWS and Azure. With `ingress`, it also stops for these subnets:
- Azure subnet with a security group of somebody else
- AWS subnet with a default route that leads elsewhere than to the internet gateway, or with a route table of somebody else that has none

Some conflicts show only during the run, when other changes are already made:
- Azure subnet with a route table of somebody else
- AWS subnet that needs its own route table, while the main one holds routes you do not state

Resolve the conflict at the supplier or change the declaration, and run again.

## [07]-[REMOVAL]

Remove the machines first. Suppliers refuse to delete a network in use, and the DigitalOcean firewall stays while a Droplet would be left without any. Forwarding stays on while a route leads to the machine.

`reconcile` refuses to drop a network that holds a subnet, peering or NAT gateway of somebody else. It names them and changes nothing. `contents` on `dyn Networks` lists everything inside a network, also yours. Azure would delete unused subnets with their network, so removing one through its `Supplier` is refused there until the network is empty.

DigitalOcean's default networks are never deleted. On AWS, the internet gateway the run made goes with the network.

To replace a subnet by another over the same addresses, drop the old one in one run and declare the new one in the next, because removals come last.

## [08]-[RECORDED_STEPS]

`reconcile` keeps no history. To record each step, run a `Group` through [`zirbana-provisioning`](../../infrastructure/provisioning/README.md). It stands for the parts one record covers, such as both sides of a peering, and works with `create`, `change` and `remove` of `Step`. `Topology::keys` lists the parts, and `dependencies` what each needs first. `Part::Ingress` closes the old rules, so give it a step of its own.

## [09]-[PERMISSIONS]

- AWS: `ec2:Describe*`, `ec2:CreateTags`, and the EC2 actions that create, change and delete what you declare
- AWS with `ingress`: `ec2:ModifySubnetAttribute` and the actions for internet gateways and routes
- AWS with a route through a machine: `ec2:ModifyNetworkInterfaceAttribute`
- Azure: `Network Contributor` on the resource group, and `Microsoft.Compute/virtualMachines/read` for a route through a machine
- DigitalOcean: `vpc`, `firewall`, `tag` and `droplet:read`, with `vpc_peering` for peerings and `nat_gateway` for NAT gateways
- Google Cloud: `roles/compute.networkAdmin`, and `roles/compute.securityAdmin` for firewall rules
- Google Cloud with a route through a machine: `roles/compute.instanceAdmin.v1`
