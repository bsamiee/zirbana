# [REACHABILITY]

`zirbana-reachability` answers how a program on one machine reaches a server on another: which address to dial, over which network, what the server sees as the source, and whether anything on the way travels without encryption. It calculates from facts you pass and sends nothing itself.

## [01]-[FIND_A_PATH]

```toml
[dependencies]
zirbana-reachability = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>" }
```

Describe the hosts and what the server listens on. Hosts are identified by any ordered type, such as a name or an SSH host key.

```rust
use nonempty_collections::NEVec;
use zirbana_reachability::networks::Topology;
use zirbana_reachability::paths::{Caller, Namespace, Path, Server, Unreachable};

fn database_paths(topology: &Topology<String>, web: String, project: String, database: &Server<String, String>) -> Result<NEVec<Path<String>>, Unreachable> {
    topology.paths(&Caller { host: web, namespace: Namespace::Container, project }, database)
}
```

Every way there is in the answer. Encrypted ones come first, then follows this order: the same machine, a mesh, a private network, a peering, another machine that passes the traffic on, the internet. Among meshes, the one that stands first in `Host::interfaces` of the caller wins, once the server has an address there. `Path::endpoints` has the socket of each port by its name, and `Display` writes one line for an operator, such as `postgres at 10.20.1.4:5432 in main, without encryption`.

- `Path::is_admitted` marks ways the server lets the caller use now. Let `select` try them, as a firewall in between can be unknown to the caller
- On the other ways, `Route::from` holds the addresses the server has yet to admit
- It is empty for a host that cannot call the internet, and `None` when nobody knows the addresses
- Over the bridge, the server has yet to admit the project of the container
- `select` chooses among the ways to a set of servers. You dial the sockets it hands you, and it takes the first way of each server that answered
- `Path::can_replace` says whether another way may stand in for the first one when that does not answer. One that gives up its encryption never does
- `Unreachable` names the callers and the server with their networks when nothing connects them
- `common_paths` answers for the nodes of a cluster at once, with one path for each node per listener
- Listeners that every node reaches over an encrypted way come first there
- `Route` says what carries the connection, `through` which machine it goes, the address it dials (`to`) and the sources the server sees (`from`)
- `Route::identified` gives the machine a route leads through another name, for a report whose readers do not know the ID
- `Encryption` is ordered from the safest to the weakest. A call through a proxy is as safe as the greatest among its paths

## [02]-[SERVERS]

| [INDEX] | [BINDING]  | [REACHED_BY]                                                                       |
| :-----: | :--------- | :--------------------------------------------------------------------------------- |
|  [01]   | `Loopback` | Programs on the host itself                                                        |
|  [02]   | `Bridge`   | Containers of the listed projects on the same host                                 |
|  [03]   | `Address`  | Other hosts over a private network or mesh, and pods and programs of the same host |
|  [04]   | `Internet` | Everybody, or the listed ranges                                                    |

`Path::openings` lists what the firewall of a server has to let in for one caller: the socket it dials and a `Source`. On a mesh, `Source::interface` names the interface the traffic arrives on. A neighbor on another interface can dial the address too, without encryption. `Policy::publishing([], path.openings())` of [`zirbana-firewall`](../../hosts/firewall/README.md) makes a policy of them.

- `Interface::visitors` lists the same for a port and everybody in its network, the peers of that network or its mesh
- `admits` holds the ranges a firewall or an allowlist lets in now. `None` stands for a server without either
- `Listener::new` takes the ports of a server by name, each with its `transport`, `port` and the `host` containers dial
- It puts the address of the binding in place of that host
- Clients that dial an address verify the certificate against the former host, which `Endpoint::server_name` holds
- `Endpoint::port` is `None` before somebody assigned it. Paths then say how the server will be reached
- `Server::listening` gives every binding the same ports
- `Binding::from(&interface)` binds a listener to the address of an interface
- `Trust` says how a client verifies the server: by public authorities, by one that signs many servers, by one of this server alone, or by none
- `Login` is the user and password a client signs in with. The packages for PostgreSQL and Valkey take it, `Transport` and `Trust` from here
- `unbracketed` writes a host as a socket or a certificate names it. `ip_address` and `ip_host` convert between a host and an IP address
- Servers without a `host` are public. One that a supplier runs inside a network, such as a mount target, is a host with one interface
- Record the `Path` a caller got, so that its openings stay until the caller has moved

## [03]-[HOSTS_AND_NETWORKS]

- `Host::addresses` holds what the machine has beside the addresses of its interfaces, so that no path leads to an address the caller has itself
- `Host::public` holds the addresses at which the internet reaches it
- `Host::egress` holds the addresses the internet sees it call from, or the ranges they come from
- Behind a NAT gateway, `Host::egress` holds those of the gateway
- `None` there says that nobody knows the addresses, and an empty set that the host cannot call the internet
- `Interface::attachment` states the subnet, and the address once the machine reported it
- Without that address, a path is provisional and names the range
- `Interface::routes` holds static routes of that subnet. As in the network itself, the longest prefix wins
- `Interface::forwards` says whether the kernel passes on what arrives there. A route whose next hop does not forward leads nowhere
- `Network::prefixes` are the ranges the network routes without a static route
- `Host { id, .. }`, `Network { name, declared_by, .. }` and `Interface::new` take what each needs. Everything else starts empty
- `is_private` tells the addresses of private networks and meshes from public ones

| [INDEX] | [DECLARED_BY] | [IDENTITY]          | [JOINED_BY]                                      |
| :-----: | :------------ | :------------------ | :----------------------------------------------- |
|  [01]   | One side      | Any                 | Equal names, or a peering of both names          |
|  [02]   | Each side     | Known on both sides | Equal mesh or native network, or a peering       |
|  [03]   | Each side     | Unknown on one side | Ranges that contain the address of the other end |

`Topology::between` lists the ways from one machine to another, and `Topology::joined` holds every pair with a way between them, for a scheduler that asks often. A way counts when both directions are open.

`Topology::underlay` is the way on which one machine dials another outside every mesh, at an address of a network both have or at a public one. WireGuard meshes connect their members over it, and `Host::underlay` leaves the meshes out of a host. `Topology::underlay_sources` lists the addresses from which all others arrive at one of them, for its firewall.

## [04]-[RULES]

`rules::IngressRule` says who may arrive over which protocol and ports. Filters of [suppliers](../virtual-networks/README.md), the [firewall](../../hosts/firewall/README.md) of a host and connections of a [mesh](../mesh-networks/README.md) are stated with it.

```rust
use ipnet::IpNet;
use zirbana_reachability::rules::{IngressRule, Protocol};

fn is_closed_by(rule: IngressRule, denials: &[IngressRule]) -> bool { rule.without(denials).next().is_none() }

fn https(source: IpNet) -> IngressRule { IngressRule { protocol: Protocol::Tcp(443.into()), source } }
```

| [INDEX] | [PROTOCOL]   | [MEANS]                                     |
| :-----: | :----------- | :------------------------------------------ |
|  [01]   | `Tcp`, `Udp` | `Ports` of that protocol, a port or a range |
|  [02]   | `Icmp`       | ICMP of the address family of the source    |
|  [03]   | `Any`        | Every protocol and port                     |

- `covers` says whether one rule or protocol admits all that another one does, and `without` what others leave of it together
- `Protocol::read` and `IngressRule::read` take the names, numbers and lists that suppliers write. `None` is one they cannot express
- `Ports` reads `22`, `8000-8100` and `*`, and `range` an address as the range of that address alone
- `INTERNET` holds the range of everybody for each address family
