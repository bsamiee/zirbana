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
#![feature(default_field_values)]

use core::error::Error;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use ipnet::IpNet;
use uuid::Uuid;
use zirbana_accounts::aws::{Account, Credential};
use zirbana_virtual_networks::networks::Networks;
use zirbana_virtual_networks::resources::{IngressRule, Protocol};
use zirbana_virtual_networks::topology::{NetworkSpec, Observed, SubnetSpec, Topology};

pub async fn create_shop(owner: Uuid, office: IpNet) -> Result<Observed, Box<dyn Error>> {
    let account = Account::connect(Credential::Environment, Some("us-west-2")).await;
    let https = IngressRule { protocol: Protocol::Tcp(443.into()), source: "0.0.0.0/0".parse()? };
    let ssh = IngressRule { protocol: Protocol::Tcp(22.into()), source: office };
    let network = NetworkSpec {
        owner,
        prefixes: BTreeSet::from(["10.20.0.0/16".parse()?]),
        subnets: BTreeMap::from([("10.20.1.0/24".parse()?, SubnetSpec { location: Some("us-west-2a".to_owned()), ..SubnetSpec::default() })]),
        ingress: Some(BTreeSet::from([https, ssh])),
        ..
    };
    let topology = Topology::new([("shop".to_owned(), Arc::new(account) as Arc<dyn Networks>, network)], BTreeMap::new());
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

### [02.1]-[OWN_SCHEDULE]

Programs that keep a record of each request run the parts one by one.

- `Topology::keys` lists the parts of all networks, and `dependencies` what each one needs first
- `Topology::part` returns what is declared about a part. `PartSpec` serializes, so a record can keep the declaration a request had
- `Topology::outline` answers the same without an account, from the capabilities of the supplier. Use it to plan before anybody signs in
- `Topology::refusals` names each part of a network that its supplier cannot make as declared, without a request
- `reconcile`, `settle` and `reconcile_part` create and change nothing of a network with such a part, and can still remove it
- `Topology::settle` brings parts to a `Goal`, in a step of [provisioning](../../infrastructure/provisioning/README.md)
- `Goal::Declared` creates, adopts or reads each part by its `origin`
- `Goal::Absent` deletes a part with what it encloses, and `Goal::Released` takes your mark off it
- Pass both ends of a peering to one `settle`, as the second end answers the first. Parts go in the order you state
- `settle` takes the reference that your record holds, or `None`
- `settle` returns the reference to record, and `None` where nothing stands, as after a removal or for a table whose routes all wait for a machine
- `Provenance::Recovered` marks a network or subnet that stood under your mark already, `Provenance::Default` one that came with its network
- `Topology::recorded` returns what a removal would find
- `Topology::compare` gives the differences of each part, and `interruption` whether a change breaks connections
- `Topology::with_parts` puts recorded parts in place of the declared ones. What `compare` names of these has changed since you recorded it
- `compare` accepts for the declared blocks what a supplier reports: AWS and Azure each block, DigitalOcean the range of its default subnet
- Google Cloud reports no IPv4 block of a network, as its subnets have them
- `Topology::reconcile_part` brings one part to a `Goal` without a record, and returns what stands then

## [03]-[DECLARATION]

- `prefixes`: ranges of the network. AWS and Azure can add one later, and none can be removed or changed
- `ipv6`: at AWS and Google Cloud, one more range that the supplier picks
- `ipv6` of a subnet: `External` addresses are reached from the internet, and `Internal` ones from the network and its peers alone
- `subnets`: each with its range, its zone or region, and the names of its `machines`
- `routes` of a subnet: destination and the machine that leads there, or `None` to remove the route
- Routes to gateways and peers follow from the rest of the declaration. `part` of a route table lists them all
- `peers`: other networks of the `Topology` at the same supplier
- `nat` of a subnet: [NAT gateway](#033-nat_gateways), through which its machines without a public address reach the internet
- `ingress`: traffic that can enter through the [firewall](#04-firewalls)

Pass the identity of each machine in `routes` to `Topology::new`. A missing identity defers only the routes through that machine. Runs let that machine forward at its supplier, and you turn on forwarding in its operating system. At AWS, only subnets that name a machine get the routes of a peering, and runs return the reason of a failed peering for up to 2 hours.

### [03.1]-[IPV6]

| [INDEX] | [SUPPLIER]   | [EXTERNAL]                             | [INTERNAL]                             |
| :-----: | :----------- | :------------------------------------- | :------------------------------------- |
|  [01]   | AWS          | /64 of the network, which needs `ipv6` |                                        |
|  [02]   | Google Cloud | /64 of Google, with or without `ipv6`  | /64 of the network, which needs `ipv6` |

Subnets that are there already take an IPv6 range in a later run. When you drop `ipv6`, AWS keeps the range and gives new machines no address of it. Google Cloud neither takes the range back nor changes who reaches it, so a run refuses both. Subnets with `Existing` as `origin` keep what they have. Internal ranges at Google Cloud lie inside `fd20::/20`, which the firewall admits between machines of the network and its peers.

### [03.2]-[ORIGINS]

`origin` says how a network or subnet comes into the declaration. `Create` makes it. `Existing` uses the one with a native ID and never deletes it, but writes the rules and routes you state. `Adopt` names the native `id` and the ownership `mark` you expect, if any. Once adopted, the resource is deleted when it leaves the declaration.

### [03.3]-[NAT_GATEWAYS]

`addresses` states the reserved public addresses of a gateway. Without them, it gets one that goes with it.

| [INDEX] | [SUPPLIER]   | [GATEWAY]                                                    | [TAKES]            |
| :-----: | :----------- | :----------------------------------------------------------- | :----------------- |
|  [01]   | AWS          | Regional NAT gateway for the Availability Zone of the subnet | `uplink`           |
|  [02]   | Azure        | NAT Gateway                                                  | `timeouts` for TCP |
|  [03]   | DigitalOcean | NAT gateway                                                  | `size`, `timeouts` |
|  [04]   | Google Cloud | Cloud NAT on a Cloud Router for that subnet alone            | `timeouts`         |

- AWS: no public subnet is needed. A new network needs `ingress`, even empty, which gives it the internet gateway the NAT gateway leads through
- AWS: the subnet has to report its Availability Zone. Without one, the gateway is refused before an address is reserved
- AWS: a constrained Availability Zone takes no NAT gateway. `reconcile` refuses one before its first change and names zones that have one
- AWS: ask `Topology::check_gateways` for that yourself when you run the parts one by one
- AWS: name a subnet in one of these zones as `uplink`, and a zonal gateway stands there
- AWS: the uplink is an IPv4 subnet of the network that leads to the internet by itself. The gateway waits for its route table, and leaves before it
- AWS: a gateway never moves. `compare` names `uplink` and refuses another one, so remove `nat` in one run and state it in the next
- AWS: with `Existing` or `Adopt` as `origin`, the gateway can be zonal and stand in any subnet of the network. State `uplink` to insist on one
- AWS: a refused gateway leaves no Elastic IP behind
- AWS: where that release fails, or a later run finds the address of a gateway that ended, the error names it. Removing `nat` releases it
- AWS: subnets with `nat` get no IPv6 route to the internet
- AWS: when a gateway fails, runs return the reason until AWS drops it, after about an hour
- AWS: after a lost answer to the order of a gateway on stated `addresses`, a run can order a second one while AWS does not list the first
- AWS: that second gateway fails, as its address is taken, and runs refuse both as `more than one resource`
- AWS: delete the failed one then, or wait the hour until AWS drops it
- Azure: `timeouts` are 4 to 120 whole minutes
- `recorded` still names a gateway whose network somebody deleted, by its mark, and a removal takes it with its address
- Azure: with `Existing` as `origin`, more than one subnet can use a gateway. Subnets attached to a gateway of somebody else are refused
- Google Cloud: `observe` does not list automatic addresses, and changed ones end open connections
- Google Cloud: each network and region holds five Cloud Routers. The gateway needs the default route to the internet, which a new network has
- Google Cloud: a change sends every gateway of its router, and Google gives a router no fingerprint to refuse an outdated one by
- Google Cloud: when somebody else changes the router at the same moment, the later change stands
- Google Cloud: `compare` then names each setting of yours that was undone, for `reconcile` to state again
- Google Cloud: it refuses a gateway that is gone from its router, so put that one on the router again

## [04]-[FIREWALLS]

`ingress` lists the traffic that may enter from outside. Machines of a network and of its `peers` reach each other, and outgoing traffic is free. An empty set closes all of yours. `None` closes the rules that `previous` stated and opens none, so a denial by somebody else does not stop that run. What lets the machines reach each other stays.

| [INDEX] | [SUPPLIER]   | [GUARDS]                                          |
| :-----: | :----------- | :------------------------------------------------ |
|  [01]   | AWS          | Instances launched without another security group |
|  [02]   | Azure        | Every machine in the declared subnets             |
|  [03]   | DigitalOcean | Droplets in the network at the time of the run    |
|  [04]   | Google Cloud | Every instance in the network                     |

You can lock yourself out or open too much:
- `reconcile` does not know your address. Pass what `observe` returned to `Topology::internet_access`, and ask `shuts_out` before a run
- Azure and DigitalOcean refuse all other traffic once the firewall is attached, also to machines that already run
- `0.0.0.0/0` admits IPv4 alone. Add `::/0` for IPv6
- On AWS, `ingress`, even empty, routes each declared public subnet through the internet gateway using a separate table for each subnet
- New instances in those public subnets then get a public IPv4 address

`InternetAccess` compares what is open with what you declare. `admits_operators` tells whether the logins you name can enter now, and its text lists what a run keeps, opens and closes.

`Firewall` lists other owners' rules in `unmanaged` and `undecoded`. When an unmanaged rule covers a request, `reconcile` leaves that rule with its owner and skips creating a duplicate. If the owner withdraws access, the next run opens the requested rule.

To read the packet filter of another supplier, state each native rule as a `NativeRule`:
- `Firewall::read` tells which rules are open and which a denial closes. It asks you for the priority of each requested rule that is missing
- `NativeRule::evaluated` leaves each rule the traffic that reaches it, where the first match decides, as in network ACLs and firewall policies
- Traffic that a rule passes on for some machines alone, or sends to an inspection, counts as unread
- `Firewall::across` joins the filters in front of parts of a network. Another owner's rule counts when every part has it

Azure keeps the priorities of existing rules and assigns free ones in request order, also when a subnet has to rejoin its security group. The group and a route table there outlive a network that somebody deleted, and so does a firewall at DigitalOcean. `recorded` and `discover` still name them, and a removal takes them.

`reconcile` refuses a rule that a denial blocks in full. At Azure, it also refuses a denial that somebody adds between its read and its write. There, a denial from the service tag `Internet` counts for every address, including private ranges. Partial denials and denials for individual machines appear in `undecoded`. At Google Cloud, firewall policies of the organization, the network and the regions of its subnets count in their order of evaluation, and what a policy admits before the rules of the network needs no rule. They count as soon as the network exists, in the region of each subnet you declare. A run that creates the network meets their refusal after its subnets. Reads exclude network ACLs of private subnets at AWS and security groups of network interfaces at Azure. `discover` lists Google Cloud firewalls without policies.

## [05]-[REMOVAL]

Remove the machines first, as suppliers refuse to delete a network in use. Then drop the network from the declaration and pass the former one as `previous`. A network that holds a subnet, peering or gateway of somebody else, or anything in its default subnet, is refused with their names. `contents` lists all of these in one network, and `occupants` who is in one subnet, yours too: machines, NAT gateways and anything else by its ID. At Google Cloud `occupants` lists machines and NAT gateways alone.

To keep a network and stop managing it, leave it out of `previous` too.

To move a subnet to another range, declare the new range and pass the former declaration as `previous`. `NetworkSpec::takes_over` tells whether a former range has to leave for it. Where the ranges overlap, the run changes the routes of the other subnets, removes the old subnet, creates the new one and then opens your new rules. Former rules stay open until all of that is done. If somebody still uses the old one, the run names them and writes nothing. DigitalOcean never removes the default subnet of a network, which has the lowest range you declared at first.

Keep the owner marks: tags on AWS, also on each firewall rule, and on Azure, descriptions on Google Cloud, names on DigitalOcean. The description of an AWS rule is yours to change. A resource without its mark counts as somebody else's.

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
