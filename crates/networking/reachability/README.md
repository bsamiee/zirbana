# [REACHABILITY]

`zirbana-reachability` answers how a program on one machine reaches a server on another: which address to dial, over which network, what the server sees as the source, and whether anything on the way travels without encryption. It calculates from facts you pass and sends nothing.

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

fn database_paths(topology: &Topology<String>, web: &String, project: &String, database: &Server<String, String>) -> Result<NEVec<Path<String>>, Box<Unreachable<String>>> {
    topology.paths(&Caller { host: web, namespace: Namespace::Container, project }, database)
}
```

Every way there is in the answer. Encrypted ones come first, then follows the order of `Route`: the same machine, a mesh, a private network, a peering, a gateway, the internet. Among meshes, the one that stands first in `Host::interfaces` of the caller wins, once the server has an address there. `Path::endpoints` has the socket of each port by its name, and `Display` writes one line for an operator, such as `postgres at 10.20.1.4:5432 in main, without encryption`.

- `Admission::Open` marks ways the server lets the caller use now. Dial them in order, as a firewall in between can be unknown to the caller
- `Path::can_replace` says whether another way may stand in for the first one when that does not answer. One that gives up its encryption never does
- `Admission::Project` stands for a container of a project the server does not let in, and `Admission::Ranges` holds the addresses it has yet to admit
- `Admission::Private` stands for a host without a public address, and `Admission::Unreported` for one whose address nobody knows
- `Unreachable` names the callers and the server with their networks when nothing connects them
- `common_paths` answers for the nodes of a cluster at once, with one path for each node per listener
- Listeners that every node reaches over an encrypted way come first there
- `Route::identified` gives the machine a route leads through another name, for a report whose readers do not know the ID
- `Connection` joins the paths of a call through a proxy. Its encryption is that of the weakest path

## [02]-[SERVERS]

| [INDEX] | [BINDING]  | [REACHED_BY]                                                                       |
| :-----: | :--------- | :--------------------------------------------------------------------------------- |
|  [01]   | `Loopback` | Programs on the host itself                                                        |
|  [02]   | `Bridge`   | Containers of the listed projects on the same host                                 |
|  [03]   | `Address`  | Other hosts over a private network or mesh, and pods and programs of the same host |
|  [04]   | `Internet` | Everybody, or the listed ranges                                                    |

`Path::openings` lists what the firewall of a server has to let in for one caller: a source, the address it dials and the port. On a mesh, `device` names the interface the traffic arrives on. A neighbor on another interface can dial the address too, without encryption.

- `Audience::Networks` marks a listener for everybody in the networks of the host, their peers and its mesh. `Topology::visitors` lists its openings
- `admits` holds the ranges a firewall or an allowlist lets in now. `None` stands for a server without either
- `Listener::ports` names each port, and the endpoints of a path keep the names
- `Port::number` is `None` before somebody assigned it. Paths then say how the server will be reached
- `Port::hostname` is the name containers dial
- Clients that dial an address verify the certificate against that name, which `Endpoint::server_name` holds
- `Trust` says how a client verifies the server: by public authorities, by one that signs many servers, by one of this server alone, or by none
- Servers without a `host` are public. One that a supplier runs inside a network, such as a mount target, is a host with one interface
- Record the `Path` a caller got, so that its openings stay until the caller has moved

## [03]-[HOSTS_AND_NETWORKS]

- `Host::addresses` holds every address of the machine, so that no path leads to an address the caller has itself
- `Host::egress` holds the addresses the internet sees it call from, or the ranges they come from
- Behind a NAT gateway, `Host::egress` holds those of the gateway
- `None` there says that nobody knows the addresses, and an empty set that the host cannot call the internet
- `Interface::attachment` states the subnet, and the address once the machine reported it
- Without that address, a path is provisional and names the range
- `Interface::masquerade` is the address the host puts in place of these sources, as most clusters do for their pods
- `Interface::routes` holds static routes of that subnet. As in the network itself, the longest prefix wins
- `Interface::forwards` says whether the kernel passes on what arrives there. A route whose next hop does not forward leads nowhere
- `Network::prefixes` are the ranges the network routes without a static route
- `is_private` tells the addresses of private networks and meshes from public ones

| [INDEX] | [DECLARED_BY] | [IDENTITY]          | [JOINED_BY]                                      |
| :-----: | :------------ | :------------------ | :----------------------------------------------- |
|  [01]   | One side      | Any                 | Equal names, or a peering of both names          |
|  [02]   | Each side     | Known on both sides | Equal mesh or native network, or a peering       |
|  [03]   | Each side     | Unknown on one side | Ranges that contain the address of the other end |

`Topology::links` keeps the ways between each pair of machines for a scheduler that asks often. A way counts when both directions are open.
