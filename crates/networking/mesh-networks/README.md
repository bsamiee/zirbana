# [MESH_NETWORKS]

`zirbana-mesh-networks` holds a machine's membership in a private encrypted network. It installs the client, joins the machine, says which address it has there, decides which members reach each other, and ends the membership again, also when the machine no longer answers.

Networks are WireGuard between machines you run, Tailscale tailnets, and NetBird accounts, hosted or on your own server. Each becomes a `Mesh`, so a program chooses one and keeps its code. [WireGuard](#06-wireguard) needs no account.

## [01]-[JOIN_AND_LEAVE]

```toml
[dependencies]
uuid = "1"
zirbana-machine = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>", features = ["ssh"] }
zirbana-mesh-networks = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>", features = ["tailscale"] }
```

Features are `wireguard`, `tailscale` and `netbird`. None is on by default. The package needs the nightly Rust of [`rust-toolchain.toml`](../../../rust-toolchain.toml).

```rust
use core::error::Error;
use core::time::Duration;
use std::collections::BTreeSet;

use uuid::Uuid;
use zirbana_machine::Machine;
use zirbana_mesh_networks::tailscale::{Client, Credential, Tailnet};
use zirbana_mesh_networks::{Enrollment, Membership, Mesh, MeshError};

pub fn tailnet(token: &str) -> Result<Mesh, Box<dyn Error>> {
    let network: Tailnet = Client::connect(Credential::AccessToken(token))?.tailnet("T1234CNTRL", BTreeSet::from(["tag:server".to_owned()]));
    Ok(network.into())
}

pub async fn join(network: &Mesh, machine: &Machine, request: Uuid) -> Result<Membership, MeshError> {
    network.join(machine, &Enrollment { request, name: "web-1", within: Duration::from_mins(5) }).await
}

pub async fn retire(network: &Mesh, request: Uuid, membership: Option<&Membership>, machine: Option<&Machine>) -> Result<(), MeshError> {
    let departure = network.leave(request, membership, machine).await?;
    departure.unheard.into_values().next().map_or(Ok(()), Err)
}
```

Store `request` before the first call, with a new one for each machine and network, and the `Membership` after it. Repeat `join` with the same request after any interruption. It ends with one member and no usable key.

- `join` returns once the addresses are on the interface, so a server can bind them
- `MeshError::Exposed` holds the membership of a machine that joined and could not be [isolated](#022-isolation). Store it and repeat `join`
- `MeshError::kind` says in the words of `std::io::ErrorKind` what a failure asks of you
- `HostUnreachable` is a member nobody could ask, never a refusal
- Members that somebody deleted at the control plane join again under their request, as new members with other addresses

`leave` takes what you still have. Repeat it after an interruption too.

| [INDEX] | [MEMBERSHIP] | [MACHINE] | [EFFECT]                                                                                                 |
| :-----: | :----------- | :-------- | :------------------------------------------------------------------------------------------------------- |
|  [01]   | Stored       | Answers   | Ends at the control plane. The client then stops, and its keys and state leave the disk                  |
|  [02]   | Stored       | Lost      | Ends at the control plane. Pass the machine if it returns later, which clears it                         |
|  [03]   | Not stored   | Answers   | Same as 01, for a `join` that was interrupted. The machine or the control plane says which member it was |
|  [04]   | Not stored   | Lost      | Ends at the control plane, which finds the member by its request                                         |

Programs that reach the machine through the network alone lose it at the first step of `leave`. Repeat the call without the machine then. A NetBird client that cannot reach its server does not learn that its peer is gone, so `leave` clears it.

Devices at Tailscale have the request in their host name, such as `web-1-0f8fad5bd9cb469fa16570867728950e`, and peers at NetBird are in a group of that name. In the admin console, the device is named `web-1` unless another one has that name, and renaming it there changes nothing for `leave`.

## [02]-[MEMBERSHIP]

`Membership::member` names the member at the control plane, with the request that enrolled it as `owner`. The client on the machine states its login, and the control plane confirms it. Names decide nothing.

`observe` gives the membership of a machine as it is now: the member, its addresses, its interface and the ranges of the network. Compare it with the stored one. A member whose addresses other interfaces still carry, as its tables are missing or changed, is `MeshError::Exposed`. Without an address to bind, `MeshError::Detached` gives the reason. Call `join` for each of these but `Elsewhere`:

| [INDEX] | [DETACHMENT] | [MEANING]                                                                               |
| :-----: | :----------- | :-------------------------------------------------------------------------------------- |
|  [01]   | `Absent`     | No client, one without a login, or one whose member was deleted                         |
|  [02]   | `Elsewhere`  | Client belongs to another tailnet or server, also while it is paused. `join` refuses it |
|  [03]   | `Starting`   | Client has not connected yet                                                            |
|  [04]   | `Stopped`    | Client stands still                                                                     |
|  [05]   | `Unlisted`   | Client has an address that the network does not list                                    |
|  [06]   | `Unapproved` | Member waits for approval                                                               |

Machines that somebody else joined are used as they are. Their `owner` is `None`. `leave` with your request then removes what your `join` added to the machine and leaves the membership alone.

Requests that join one machine to the same tailnet or NetBird server share its client and its membership, and `owner` is the first of them. `leave` ends the membership with the last request. Until then, `Departure::shared_by` lists the others, so withdraw your access rules for the machine. When you pass no machine, nobody can ask who else uses it, and the membership ends for all.

When the last request comes without its stored membership, `leave` first puts the membership of `owner` under that request, as the nickname of the login at Tailscale and the name of the group at NetBird. A repeated `leave` finds it there although the member is already gone.

Machines can be in more than one network at once, for example while one moves from Tailscale to WireGuard. Each client holds one login, so a move from one tailnet or NetBird server to another leaves the first one before it joins the next. A login that expired counts as none, and `join` replaces it.

### [02.1]-[MACHINE_CHANGES]

Machines need Linux with systemd and nftables, and APT or DNF where the client is missing.

- Clients come from the signed package repository of their supplier. One that already runs stays as it is
- Keys reach the client over standard input and stand in no command line. They are deleted once the machine joined
- `net.ipv4.ip_nonlocal_bind` and its IPv6 counterpart are set in a file per request
- Docker can then publish on the address before the client connects at boot
- Tailscale joins without source NAT for subnet routes and without automatic updates of its client
- To route a subnet, run `tailscale set --advertise-routes=<range> --snat-subnet-routes=true`
- Tags and groups added to the network value later reach a member of the request at the next `join`
- `netbird::Client::listening_on` selects a UDP port other than 51820, which plain WireGuard uses too

While `ip_nonlocal_bind` is on, any program of the host can listen on an address the host does not have, so a mistyped one no longer fails when it starts. No program can send from such an address. `leave` removes the file, and the setting ends with the next boot.

NetBird replaces a group as a whole and compares no version. `join` reads a group right before it adds a member, which happens only when you declare the group after the machine joined. An edit of somebody else between these requests is lost.

Packages stay installed after `leave`. NetBird opens other firewalls of the host for its interface, so its policies decide there.

### [02.2]-[ISOLATION]

Linux answers for each of its addresses on every interface. Without more, a neighbor on the local network reaches the address of a machine in the mesh past its encryption, and can claim to be a member. `join` closes that with an `Isolation` and `leave` opens it again. Its nftables tables are loaded by a systemd unit at boot, before the network.

Use `Isolation` yourself for a mesh that this library did not join:

```rust
use core::error::Error;
use core::time::Duration;

use ipnet::IpNet;
use uuid::Uuid;
use zirbana_machine::Machine;
use zirbana_mesh_networks::Membership;
use zirbana_mesh_networks::isolation::Isolation;

pub async fn isolate(machine: &Machine, membership: &Membership, owner: Uuid) -> Result<(), Box<dyn Error>> {
    let addresses = membership.addresses.iter().copied().map(IpNet::from).collect();
    let isolation = Isolation { interface: membership.interface.clone(), addresses, ranges: membership.ranges.clone() };
    Ok(isolation.install(machine, owner, Duration::from_mins(2)).await?)
}
```

- `addresses` are carried by the mesh alone. They neither arrive nor leave on another interface, also while the interface of the mesh is down
- `ranges` hold members beside other hosts, as `100.64.0.0/10` does. A source there is dropped elsewhere when this machine routes it into the mesh
- Neighbors behind a bridge do not reach the mesh address of the machine
- Containers and pods of the machine reach it, on a bridge or on a link of their own as with Calico and Cilium
- In a system container, the interface to the outside is such a link too. It is told apart by its address, so run `install` again after you add one
- Each `owner` has tables of its own, so one that calls `Isolation::remove` leaves those of the others

## [03]-[PREREQUISITES]

`prerequisites` names what the network still lacks before a machine joins. Show it in a plan.

- `Group` is a NetBird group nobody made. `in_groups` takes names, and `join` refuses an unknown one before it orders anything
- `TagOwner` is a tag without an entry under `tagOwners` in the policy file. A credential that cannot read the file gets no answer about tags
- `Tag` says that the tailnet value has none. Such a machine belongs to the user of the token, and its login expires

`tailscale::Client` takes an access token, or an OAuth client with the scopes `devices:core`, `devices:routes` and `auth_keys`. Keys of an OAuth client need at least one tag that this client owns. Access rules need `policy_file`, `feature_settings:read` and `devices:posture_attributes` too.

`netbird::Client` takes the token of a service user with the role `Admin` and the URL of the management API with its path, such as `https://api.netbird.io/api`.

## [04]-[ACCESS]

`Mesh::reconcile` takes the connections one owner declares and changes the rules at the control plane to match. It leaves rules of other owners and of your team alone. WireGuard has no control plane and no rules, so nothing is missing there.

```rust
use std::collections::BTreeSet;

use uuid::Uuid;
use zirbana_accounts::ProviderError;
use zirbana_mesh_networks::access::{Connection, Protocol, Rules};
use zirbana_mesh_networks::{Membership, Mesh};

pub async fn connect(network: &Mesh, owner: Uuid, web: &Membership, database: &Membership) -> Result<Rules, ProviderError> {
    let connection = Connection { from: web.member.identity.clone().into(), to: database.member.identity.clone(), protocol: Protocol::Tcp(5432.into()) };
    network.reconcile(owner, &BTreeSet::from([connection])).await
}
```

`compare` answers the same without a change, and `Rules::is_current` says that nothing is `missing`, `unlisted` or `obsolete`. At Tailscale it also lets the control plane check the edited policy file with the `tests` your team keeps in it:
- `missing` and `obsolete` are the rules to add and to remove. Both are empty after `reconcile`, unless the policy file is kept elsewhere
- `unlisted` holds connections with a device that somebody deleted. Their rules come once it joins again
- `wider` lists rules of your team that admit one of these members to another on a port nobody declared here
- `external` is set when rules differ and the tailnet keeps its policy file elsewhere, such as in Git. Nothing is written, so add `additions` there

`from` is a member or an address, for a caller whose membership another owner keeps. An address that no device of the network has is left out.

Your own rules count by what they open now: one member to one other, over one protocol and range of ports. One edited in the console to open more, less or something else is `obsolete`, and the declared one is `missing`.

| [INDEX] | [PROTOCOL]   | [TAILSCALE]              | [NETBIRD]                              |
| :-----: | :----------- | :----------------------- | :------------------------------------- |
|  [01]   | `Tcp`, `Udp` | `tcp:5432`, `tcp:80-443` | `port_ranges`, and none for every port |
|  [02]   | `Icmp`       | `icmp:*`                 | `icmp`                                 |
|  [03]   | `Any`        | `*`                      | `all`                                  |

Rules of your team that open ICMP alone are never `wider`. One in a form this library cannot read counts as open for everything.

| [INDEX] | [SUBJECT]      | [TAILSCALE]                                               | [NETBIRD]                           |
| :-----: | :------------- | :-------------------------------------------------------- | :---------------------------------- |
|  [01]   | One connection | Grant between `ipsets` with the addresses of each machine | Policy between the peers            |
|  [02]   | Mark of owner  | Suffix of the set names                                   | Description of the policy           |
|  [03]   | Foreign edit   | Read again and repeated. Comments and layout stay         | None, as each policy has its own ID |

New tailnets and accounts have a rule for everything. While it stands, the declared connections restrict nothing. At Tailscale, `wider` follows tags, users, groups, addresses, `hosts` and `ipsets`. Roles such as `autogroup:admin` count for every device without a tag, as the device list does not say who has them.

Declare the remaining connections before a machine leaves. Tailscale can give the address of a deleted device to another one, and NetBird deletes a policy with its peer.

## [05]-[PEERS]

Both networks are also a `Supplier<Peer>` of [`zirbana-accounts`](../../cloud/accounts/README.md), with `discover`, `read`, `change`, `settle` and `remove`. `Mesh::peers` gives it. Discovery includes every device of the tailnet or account.

Peers are ready for private paths when the control plane reports a connection, an address and approval without failures. Expired NetBird logins, expired Tailscale device keys, tailnet lock errors and blocked incoming connections rule out those paths. External Tailscale devices never count as ready, as shared machines can lack outbound access. [Tailscale sharing](https://tailscale.com/docs/features/sharing)

`Change::Approval` grants or revokes approval. `join` approves its own machine. NetBird requires a plan with peer approval.

`remove` refuses a NetBird peer that a policy of somebody else, an exit node or a service of the reverse proxy names, since NetBird would delete that policy or refuse halfway. Take the peer out of them first.

### [05.1]-[ROUTES]

`Peer::routes` holds the address ranges a peer offers (`advertised`) and those in use (`enabled`). `Change::Routes` takes a map of prefixes to `true` to enable or `false` to withdraw. Host bits are ignored. Conflicting changes for one prefix fail before writing. Other enabled ranges stay. Use `settle` to wait for the control plane to report the new selection.

- At Tailscale, a range carries traffic once the machine advertises it too
- At NetBird, a peer routes the resources of each network it is a router of, and its older routes. Domains among them are left out
- `change` switches a NetBird resource or route that this peer alone serves
- For other ranges, `change` adds a resource to the network named for the peer ID with description `Routes for peer <id>`
- Networks with the same name and another description block creation, and so does an own one with a disabled router
- NetBird changes enable new ranges before withdrawing old ones. A partial change can leave both enabled. Repeat the change to finish
- Added resources are in no group, so nobody reaches them until your policies admit them
- `change` refuses to withdraw a NetBird range that other peers route too
- `remove` deletes every marked network of the peer before deleting the peer. Move other routers, policies and unrelated resources out first

`Peer::routes` is `None` for external Tailscale devices, when a NetBird token cannot read networks and routes, or when the server is too old to have networks. Route changes are refused then.

If programs change the routes of one machine at the same moment, the later one can undo the other. Call `change` again.

## [06]-[WIREGUARD]

`wireguard::Network` connects declared machines directly. It has no control plane, so each machine is told about every other one, over the connections you pass. Private keys are made on the machine and never leave it.

```rust
#![feature(default_field_values)]

use core::net::Ipv4Addr;
use core::time::Duration;
use std::collections::BTreeMap;

use futures::future::join_all;
use ipnet::Ipv4Net;
use nonempty_collections::NEBTreeSet;
use uuid::Uuid;
use zirbana_machine::Machine;
use zirbana_mesh_networks::wireguard::{Member, Network, RangeFull, Settings};
use zirbana_mesh_networks::{Enrollment, Membership, Mesh, MeshError};

pub fn network(id: Uuid, range: Ipv4Net, members: Vec<Member>, reserved: &BTreeMap<String, NEBTreeSet<Ipv4Addr>>) -> Result<Network, RangeFull> {
    Network::new(Settings { id, ranges: NEBTreeSet::new(range), .. }, members, reserved)
}

pub async fn join(network: &Network, machines: &BTreeMap<String, (Machine, Uuid)>) -> BTreeMap<String, Result<Membership, MeshError>> {
    let mesh = Mesh::from(network.clone());
    let joining = machines.iter().map(async |(name, (machine, request))| (name.clone(), mesh.join(machine, &Enrollment { request: *request, name, within: Duration::from_mins(5) }).await));
    join_all(joining).await.into_iter().collect()
}
```

1. `Network::new` gives each member an address and keeps what `reserved` holds
2. Store `Network::addresses` before the first machine joins, and pass it in every later run. `Settings::assign` gives the same from the names alone
3. `join` gives a machine its key, address and interface, and leaves its connections alone. Store each `Membership`, also when another machine failed
4. `connect` tells every member about the others and returns those that have not heard, or have not joined
5. Repeat `connect` until that map is empty, and after each change of members or settings

Calling `connect` without a change interrupts nothing. It asks each machine for its key, so the order of runs and an interruption between them do not matter.

| [INDEX] | [FIELD]            | [HOLDS]                                                                                                             |
| :-----: | :----------------- | :------------------------------------------------------------------------------------------------------------------ |
|  [01]   | `Member::host`     | Networks of the machine, as in [`zirbana-reachability`](../reachability/README.md)                                  |
|  [02]   | `Member::public`   | Addresses at which the internet reaches it                                                                          |
|  [03]   | `Member::machine`  | Connection to it, or `None` for one that nothing connects to now                                                    |
|  [04]   | `Member::key`      | `PublicKey::try_from(&membership)` of its stored membership                                                         |
|  [05]   | `Member::relays`   | Forwards between members that have no address for each other. It can read that traffic                              |
|  [06]   | `Settings::ranges` | Private IPv4 ranges. A second one gives each member a second address, and the first one can go once nobody dials it |
|  [07]   | `Settings::mtu`    | 1280 by default, which passes every usual path                                                                      |

- Members drop a machine that neither answers nor has a `Member::key`
- State 1420 as `Settings::mtu` where all paths carry 1500 bytes, and up to 8921 inside a network with jumbo frames
- Machines in one private network use its addresses. Others dial a public one
- Each machine keeps the connections it dials open, with a packet every 25 seconds
- Machines that dial each other therefore meet although a firewall closes the port of both, as each lets answers in
- `prerequisites` names each pair where neither has an address for the other and no relay reaches both
- `relayed` lists which relay reads whose traffic
- `callers` names the members that a machine cannot dial itself
- Callers reach the machine only while its UDP port is open to them, so name them before anything joins
- `wireguard::admissions` lists who may reach the UDP port of each machine, from its members alone
- Open that port in the firewalls in front of the machine and on it
- `firewalld` and `ufw` close that port to a machine without an address of its own. They also decide what passes on the interface
- [`evidence`](#063-evidence) names the machines whose port is still closed
- `free_range` finds a range that overlaps nothing you pass
- Relays forward before the filter rules of the host, so neither Docker nor a firewall drops that traffic, and the machine needs no `ip_forward`

### [06.1]-[LEAVE]

`leave` drops the key of a machine at every other member, with or without the machine itself. `Departure::unheard` names those that did not answer and still admit it. Repeat `leave` until none is left. Until then, keep its entry in `reserved`, as a new machine at that address would get packets meant for the former one.

Each request has a key of its own. A machine that replaces a lost one under its name, or joins again later, gets the same address and another key, and `leave` with the former membership leaves it alone.

### [06.2]-[NEW_KEY]

```rust
use zirbana_mesh_networks::wireguard::{KeyChange, Network};
use zirbana_mesh_networks::{Membership, MeshError};

pub async fn change_key<'network>(network: &'network Network, membership: &Membership) -> Result<KeyChange<'network>, MeshError> { network.change_key(membership).await?.complete().await }
```

`change_key` makes the next key on the machine and tells the others. `KeyChange::unheard` names those that did not hear of it. `complete` puts the key into use, and these members lose the machine until `connect` reaches them. Drop the `KeyChange` to wait for them first.

Store the `membership` that `complete` gives. After an interruption anywhere, call `change_key` with the stored membership again. Connections stay open, and the machine is unreachable for less than a second.

### [06.3]-[EVIDENCE]

`contacts` reads what a machine knows about each key: its addresses, the endpoint in use, the time since the last handshake and the bytes both ways. A key that left no longer stands there. `Contact::is_current` says that packets passed both ways within the last 180 seconds, which holds for every open connection. Only a connection from the network of the caller proves more, as firewalls and listeners lie behind.

`evidence` compares that over all members:
- `Evidence::unreached` names each machine that others dial without an answer, with those that dial it
- `Evidence::outdated` names each machine that knows other keys than it should, or that did not say which. `connect` tells it

It returns at once when everybody hears everybody, and otherwise looks again until the time you give it is over. A first handshake takes up to 5 seconds. Pairs of machines without an address for each other stand in `prerequisites` instead.
