# [NETWORKS]

Declare a `vpc` with a `provider` to manage a cloud network. Omit `provider` to describe private connections between machines you already operate.

```ts
import { app, backend, environment, machine, node, subnet, vpc } from 'zirbana';
import { digitalocean } from 'zirbana/digitalocean';

const launch = { image: 'ubuntu-26-04-x64' };
const front = machine('front', digitalocean.droplet({ region: 'fra1', size: 's-1vcpu-1gb', launch }), { connection: { user: 'deploy' } });
const data = machine('data', digitalocean.droplet({ region: 'fra1', size: 's-2vcpu-4gb', launch }), { connection: { user: 'deploy' } });
const main = vpc('main', ['10.20.0.0/16'], subnet('10.20.1.0/24', { machines: [front, data] }), {
    provider: digitalocean.vpc('fra1'),
    operators: ['198.51.100.0/24'],
});

export default backend('shop', app('shop', node('./shop')), environment('production', front, data, main));
```

Replace `operators` with the SSH source ranges of your deployment clients before `zirbana apply production`. Use [virtual networks](../../crates/networking/virtual-networks/README.md) to reconcile cloud networks from Rust and [mesh networks](../../crates/networking/mesh-networks/README.md) to join machines to a mesh, admit connections between them and end their membership.

## [01]-[OPEN_PORTS]

Docker publishes listeners on host addresses according to placement and [routes](routes.md).

| [INDEX] | [LISTENER]                                         | [HOST_ADDRESS]                                               |
| :-----: | :------------------------------------------------- | :----------------------------------------------------------- |
|  [01]   | Direct HTTP, port 80                               | All IPv4 addresses and, with public IPv6, all IPv6 addresses |
|  [02]   | HTTPS, port 443                                    | Same as HTTP, with `acme`                                    |
|  [03]   | Private routes, port 8443 and its redirect at 8081 | Private addresses in declared subnets or mesh                |
|  [04]   | Process                                            | Loopback and private addresses                               |
|  [05]   | Routed container                                   | Private addresses, for a proxy on another machine            |
|  [06]   | Self-hosted data service                           | Loopback and private addresses                               |

Processes and data services take every private and mesh address of their machine once the environment has a second machine or [lends](#041-other_backends) a server. None of them is replaced because a first caller appears on another machine. Who reaches these ports follows from [declared connections](#021-host_firewall).

Tunnel routes need no public listener at origin. Direct [previews](releases.md#061-previews) of the same backend on one machine [share a proxy](routes.md#04-new_versions) and its public ports. Hostnames distinguish previews. Arrange access on the template machine because previews omit provider networks and host upkeep.

Daemons open their own sockets. New servers open SSH in `firewalld` where installed. Docker processes published traffic before host `ufw` rules.

## [02]-[SSH_ACCESS]

On a provider network it creates, `apply` opens public SSH ports to `operators`. Nonempty network ranges override environment ranges. Public logins need explicit ranges. Use `connection: { private: true, jump: front }` to reach a provider machine through another machine, or omit `jump` when clients can reach it directly. Private logins need no public SSH rule.

Provider rules allow traffic inside a network and from its peers. Direct public ingress opens HTTP and, with ACME, HTTPS to all sources. The UDP port of a WireGuard [mesh](#042-meshes) is open to all of them too once one of its machines stands outside the network, as WireGuard answers nobody without a key. Rules cover other listeners on those ports within their scope. Narrowing SSH sources requires a port distinct from public ingress.

| [INDEX] | [PROVIDER]   | [SCOPE]                                     |
| :-----: | :----------- | :------------------------------------------ |
|  [01]   | AWS          | Instances using the network's default group |
|  [02]   | Azure        | Machines in declared subnets                |
|  [03]   | DigitalOcean | Droplets in the network when `apply` runs   |
|  [04]   | Google Cloud | Instances in the network                    |

Manage access yourself for networks declared with `existing` or `adopt` and for EC2 instances with explicit `launch.securityGroups`. Declaring a subnet, route or gateway in such a network can manage that part independently. In a network with a managed firewall, `plan` names each instance that has security groups of its own.

`plan` reports other owners' rules, wider SSH access and rules it cannot interpret. A denial covering an entire requested rule blocks the change. Partial denials can prevent access. AWS checks include network ACLs of subnets with an internet gateway route. Lowest matching rule number wins and replies need outbound ports 1024 through 65535. At Google Cloud, firewall policies of the organization, the network and the regions of its subnets count in the order in which Google Cloud evaluates them, once the network exists. An `apply` that creates it reads them after its subnets. Private AWS subnet ACLs and Azure interface groups are outside the read.

`apply` opens new provider rules before preparing machines. Closing former rules requires a complete environment apply and expiry of prior DNS answers. Failed or selected-app runs can leave both sets open.

`drift` compares observed access with the rules recorded by `apply`, including private access for the network and its peers. Another owner's rule can satisfy a recorded request when it covers the protocol, ports and source range. Losing that coverage counts as drift. Editing `operators` alone changes the declaration.

When closing a managed rule would exclude an observed SSH caller, `plan` names the address. New rules and releases can proceed, but closure fails. Add the address to `operators` or apply from an allowed address. New networks have no observed caller. If the initial login fails, correct `operators` and rerun `apply` to open access before reconnecting.

### [02.1]-[HOST_FIREWALL]

Set `upkeep: { firewall: true }` on a machine to install one host-wide nftables table under systemd. The table admits traffic allowed by any participating environment across all projects on that host. If one project opens port 80 to everyone, that applies to every listener on that port, including daemons and projects without a policy. Other firewalls can further restrict access.

- Host input drops traffic except established and related connections, loopback, ICMP, DHCP replies, allowed SSH and proxy traffic
- `connection.private: true` also admits SSH from the networks of the machine and their peers
- Machines can omit `operators` only with `connection.private: true` in a declared subnet
- Public proxy ports accept all sources
- New forwarded connections with destination NAT require a public proxy port or an opening for their source, address and port

Ports that the engine publishes at private addresses have rules on every machine, also without `upkeep.firewall`. The table then concerns these ports alone, and every other port stays as it was.

- Processes and data services admit machines whose programs declare a connection to them, and entrances that route to them
- Rules for these callers name each source, address and port
- Queue databases also admit each machine whose [relay](jobs-and-streams.md#023-between_machines) delivers to them
- Proxies for private routes admit the networks of their machine, the peers of these and its mesh at ports 8443 and 8081
- Private routes have these rules also on a machine that is alone in its environment
- Machines of [another backend](#041-other_backends) reach the port of a server they hold a grant for, and no other
- On a mesh, traffic has to arrive on the interface of the mesh
- Rules of a process with copies open before a copy starts, and close with its last copy or connection
- After a [rename](definition.md#021-aliases) of the process, the same holds
- Rules of such a process change while a deployment of the environment runs

When the new policy would refuse the next SSH connection from the address a run comes from, `plan` names the machine and that address. Add it to `operators`, or apply from an allowed one. Until then `apply` leaves the firewall as it is, with everything that needs this machine prepared. It is enough when the policy of another project on the host admits the address.

Recorded rules count for the installation that has them. `apply` installs them again when somebody removed them, or when the machine presents a new host key that the definition names.

On a host that runs `firewalld` or `ufw`, each packet has to pass both firewalls, so ports that a policy opens would stay closed. `plan` refuses `upkeep.firewall` there. It names the machine and the command that turns the other one off. Run that command, or leave out `upkeep.firewall`.

Every SSH connection that is open stays open, also those that jump through the machine. For that, the table always lets TCP packets with `ack` through at the SSH port. Nobody gets in by it, as a new connection begins with a packet without `ack`. Include jump hosts and controllers in the sources for future logins.

`apply` opens the new policy alongside the previous one. A partial or interrupted run can leave both policies active across reboots.

Whole-environment applies withdraw the former policy after deployment finishes. They read the table itself, so rules that somebody removed come back, and those of a run that ended before it could record them go. To withdraw all rules for this environment, set `upkeep.firewall` to `false` and apply while the machine remains declared. Other projects keep their rules. Removing the last policy removes the table and its boot service.

Rules of the table `inet host-firewall` stand in `/etc/nftables.d/host-firewall.nft`. They load through `host-firewall.service`, and again after each start, reload and stop of `nftables.service`, which flushes all tables. [`zirbana-firewall`](../../crates/hosts/firewall/README.md) offers the same to other programs.

NetBird's client lets all traffic of its interface into this table, and puts that rule back when it is gone. On such a machine, the policies of NetBird decide who in the mesh reaches it. Drift reports the interface when the environment has no NetBird network.

## [03]-[PROVIDER_NETWORKS]

Declare nonoverlapping CIDR blocks and subnets. Blocks of peered networks must be disjoint. DigitalOcean subnet ranges must be disjoint across networks using the same credential. Reserve ranges outside your office and VPN networks. AWS and Azure can add blocks. Existing blocks stay for the network's lifetime.

One plan names everything a supplier does not take of your networks and servers, each at its line of the definition, before anything is ordered:
- AWS takes private blocks from one of `10.0.0.0/8`, `172.16.0.0/12` and `192.168.0.0/16`, and none of `198.19.0.0/16` beside them
- AWS takes one block of `10.0.0.0/16` at most, and none of `172.31.0.0/16` with another one of `172.16.0.0/12`
- AWS excludes `0.0.0.0/8`, `127.0.0.0/8`, `169.254.0.0/16` and `224.0.0.0/4`
- AWS has the [whole table](https://docs.aws.amazon.com/vpc/latest/userguide/vpc-cidr-blocks.html) in its guide
- Azure needs an IPv4 block, and takes an IPv6 one beside it. New subnets there have an IPv4 `cidr`
- DigitalOcean keeps `10.229.0.0/16`, `10.244.0.0/15` and `10.246.0.0/24` for itself

Declare each machine in one provider subnet within its account and location, or supply an existing interface, network or subnet in its launch settings. A plan refuses both at once. A [pool](machines.md#06-placement) in `machines` stands for all its members. New AWS subnets need an Availability Zone and Google Cloud subnets a region. New machines join at launch. Listing an existing machine describes its attachment and never moves it. [Inventory](providers.md#031-inventory) lists native networks and subnets in configured scopes.

With `ipv6: true`, AWS and Google Cloud assign the network an IPv6 range. `ipv6` of a subnet says who can reach its addresses, `external` for the internet and `internal` for the network and its peers. AWS has external ranges alone, and takes them from the one of the network. Google Cloud takes internal ranges from the one of the network, and never takes a range back from a subnet. Plans refuse to drop or change it there. Servers ordered into the subnet get an address from its range, and those that exist already keep the addresses they have. The firewall still decides which connections pass.

For each declared public AWS subnet, the engine puts the internet gateway route in a table for that subnet. The VPC’s main table stays unchanged. Set `launch.publicIp: false` to omit a public IPv4 address. Google Cloud assigns one only with `launch.externalIp: true`.

Declare `peers: [other]` once to connect networks of one supplier in both directions. AWS, Azure and Google Cloud allow different accounts. DigitalOcean requires one. When AWS reports a failed peering, `apply` reports its reason and removal treats it as gone.

Declare `staticRoute(to, via)` on a provider subnet to enable forwarding through a machine. DigitalOcean requires a next hop in that subnet. Other suppliers require another subnet of the same network. Configure address translation yourself on a machine providing internet access. A machine under `existing` has to forward at its supplier already, as its operator decides there. Otherwise the plan refuses its route before anything runs. `adopt` lets `apply` switch it on.

`apply` lets the machine forward at its supplier, sets `ip_forward` in its kernel and keeps the setting across restarts. Docker drops what a machine forwards for others when it started before that setting, so `apply` also sets the policy of the `FORWARD` chain to accept. Plans read the interface and the kernel setting, and plan the step again when either changed or nobody reached the machine. When the last route through the machine leaves, `apply` removes the setting and has Docker's chains drop what it forwards for others, unless another file in `/etc/sysctl.d` asks for forwarding. `destroy` does the same on a machine that stays.

Private machines need outbound access for packages and images. Add `nat` to an IPv4 subnet without another default route. Supply unassigned public IPv4 addresses in `addresses` or let the supplier allocate them.

| [INDEX] | [PROVIDER]   | [GATEWAY]                                        |
| :-----: | :----------- | :----------------------------------------------- |
|  [01]   | AWS          | `nat()` for the Availability Zone of that subnet |
|  [02]   | Azure        | `nat()` or up to 16 addresses                    |
|  [03]   | DigitalOcean | `nat({ size: 1 })` with at most one address      |
|  [04]   | Google Cloud | `nat()` on a Cloud Router for that subnet        |

AWS needs no public subnet for the gateway, and its subnets behind one get no IPv6 internet route.

AWS supports no NAT gateway in a constrained Availability Zone. `plan` refuses one there and names the zones that have one. State a subnet in one of these as `uplink`, and the gateway stands there:

```ts
const main = vpc('main', ['10.20.0.0/16'], [
    subnet('10.20.1.0/24', { location: 'us-east-1a' }),
    subnet('10.20.2.0/24', { location: 'us-east-1e', machines: [data], nat: nat({ uplink: '10.20.1.0/24' }) }),
], { provider: aws.vpc('us-east-1') });
```

- `uplink` is an IPv4 subnet of the same network without `nat` and without a default route of its own
- Traffic crosses zones, which AWS charges for, and it stops when the zone of the uplink fails
- Gateways stay in their subnet. To change `uplink`, remove `nat`, run `apply`, and state it again
- Gateways stated again get another address, unless you supply `addresses`
- When AWS refuses a gateway, the Elastic IP reserved for it is released. Where that fails too, the error names the address

## [04]-[PRIVATE_PATHS]

Placement needs a path in both directions between machines for app connections to self-hosted services and proxy connections to backends. Both ends must use the same address family. Eligible addresses belong to `10.0.0.0/8`, `172.16.0.0/12`, `192.168.0.0/16`, `100.64.0.0/10` or `fc00::/7`.

Processes and the programs that call them can run on different machines. In an environment with more than one machine or cluster, each machine where a caller may run has a proxy for the processes called there, also before its first copy, and the caller gets the address of that proxy:
- Each called process has a port of its own, which `apply` records before the caller starts
- After the last call, the port stays until the calls of that machine change again, so the former version of a caller reaches the process to its end
- Containers dial the proxy by name, and programs on the host dial `127.0.0.1`
- Calls spread over the copies on all machines, with the checks and shares that [entrances](routes.md#04-new_versions) use
- Proxies change in one step with the entrances, so the address stays the same through a release, a move, a rename or another number of copies
- Proxies take HTTP/1.1, HTTP/2, gRPC and WebSocket, and pass headers on as the caller sent them
- `Host` names the proxy, so a process must not judge a call by it
- `drift` names a route that somebody changed in such a proxy, with the machine and the process it leads to. The next `apply` puts it back
- Calls get status 404 until the first copy is released, and 503 while no copy is healthy
- Traefik opens its ports when it starts, so an `apply` that brings the first call to a process on a machine replaces the proxy there
- Plans show that as `fronts` of the proxy
- Its successor starts beside it with every recorded route, and the former proxy ends its calls before it leaves
- Where programs of the host call a process, or the machine serves buckets, the proxy holds ports of the machine
- Replacing such a proxy interrupts the calls and buckets behind it for seconds, and the plan says so

One calculation answers which ways lead from a program to a server. Placement, connections, grants, published ports and firewalls ask it, and [`zirbana-reachability`](../../crates/networking/reachability/README.md) offers it to other programs.

- Ways rank in this order: the same machine, a mesh, a network of both, a peering, then a static route through another machine
- Such a route counts while its machine forwards. A lost machine forwards nothing
- Plans list how each program, route and standby reaches its server: both machines, the address, the network and whether the way is encrypted
- Plans leave out ways within one machine
- Servers that get their certificate in the same `apply` count as encrypted
- Notes name each pair of machines between which nothing encrypts, what crosses there, and the `mesh` that would encrypt it
- Notes also say when a declared mesh waits for a complete `apply`, and that a managed cluster joins none

For a VPC, the calculation uses declared subnets, peerings and static routes. Plans can use subnet ranges provisionally for new machines. Deployment needs an observed address in the declared subnet. A declaration alone establishes no connectivity.

In a mesh, a machine has the addresses of its recorded [membership](#043-members_of_a_mesh). Until it has joined, plans count on the mesh without naming an address there.

Before supplying a remote service address to a container, deployment tries its ports from the source machine's application network. For services of the host, such as the `outbox-relay`, it tries them over SSH, and an `sshd` with `AllowTcpForwarding no` fails that step. It selects the first way that reaches all required ports. A way without encryption never stands in for an encrypted one, so a mesh that does not answer fails the step, which names the address. The nodes of a cluster of K3s dial one address in common, and take the one at which the way of every node is encrypted. The proxy uses Docker DNS on its own machine and private port bindings on others.

PostgreSQL, PgBouncer, Valkey, Redis and buckets answer with TLS at private addresses once a program reaches them only outside their machine and every mesh. The [certificate](processes.md#012-files) comes from an authority of the environment. On loopback, in Docker networks and on a mesh they answer without it. Valkey and Redis have a port for each form, and the others take both at one port. Programs dial TLS once the server has loaded its certificate. Until then, the firewall lets them in at the ports of both forms.

Servers at a supplier admit a machine by the address the internet sees. Behind a declared NAT gateway, that is the address of the gateway, at AWS and Azure also for a machine with a public address of its own. When a machine without one leaves its network through a gateway the definition does not state, state the address it connects from in `admits` of the server.

Programs that read `url` of a [private route](routes.md#013-private_routes) reach it without any setup:

| [INDEX] | [PROGRAM]                                       | [FINDS_THE_HOSTNAME_BY]                           |
| :-----: | :---------------------------------------------- | :------------------------------------------------ |
|  [01]   | In a container on the machine of an entrance    | Docker's DNS, which leads to the proxy there      |
|  [02]   | In another container or pod, zone at a provider | Records of the engine                             |
|  [03]   | In another container or pod, `externalZone`     | Its hosts file, with the address of each entrance |
|  [04]   | Outside containers, `externalZone`              | Record you add. `plan` names it with its address  |

- When the certificate comes from the environment's own authority, the program starts once it is there and gets the authority as files
- `SSL_CERT_DIR` and `NODE_EXTRA_CA_CERTS` name these files beside the authorities of the image. Variables that the program states itself win
- Node, Go, .NET, OpenSSL, Python's `ssl` and Rust clients that load the roots of the system read these variables
- Clients with a list of their own take the file at `/etc/ssl/authorities/environment.crt`
    - Examples are a JVM, `requests` in Python and an image that sets `CURL_CA_BUNDLE`
- Hosts files leave out withdrawn entrances. When the entrances change, `apply` starts these programs again before a former entrance closes
- Entrances that a controller withdraws stay in the file until the next `apply`, and clients go on to the next address
- Hostnames that also have a public route lead there, and `url` names that one

### [04.1]-[OTHER_BACKENDS]

Each grant opens a path to the database server beside its login. Neither definition states an address. Each environment reports the SSH host key and the private addresses of its machines, and the plan of the other side selects a path for each machine from them.

| [INDEX] | [SERVER_ON]                     | [PATH]                        | [OPEN_TO]                         |
| :-----: | :------------------------------ | :---------------------------- | :-------------------------------- |
|  [01]   | Machine both backends deploy to | Docker network of both        | Containers of apps with the grant |
|  [02]   | Machine on a network of both    | Its private address, with TLS | Private addresses of the consumer |
|  [03]   | Supplier                        | Its public endpoint, with TLS | Public addresses of the consumer  |

- Machines are the same for both backends when these recorded the same SSH host key. Programs outside containers reach the server there over loopback
- Networks are common when both name the same mesh or supplier network, or when either side declares a peering between their networks
- For a network without `provider`, the blocks each side declares have to contain the address of the other
- Unrelated networks with equal blocks look common that way, and `provider` tells them apart
- At its private address, the server answers the machines of the consumer and those of its own environment that declare a connection

With the first grant to an environment on another machine, the server gets a private address, which restarts its container. The plan lists the new address without naming the restart. Joining a Docker network leaves the container running. A server that got a private address keeps it after the grant ends, and the rules of its machine then close the port.

Plans of the consumer list the path of each program under the import, with the machine of the server and whether the way is encrypted. Where nothing encrypts it, a note asks for one mesh at both backends.

When the server has not opened a path yet, the consumer's plan names the machine and the `apply` to run in the other backend. When no path can exist, it lists the networks of both machines and what would connect them.

### [04.2]-[MESHES]

Meshes connect machines across suppliers and encrypt what passes. State one as `mesh` on the backend, or on an environment in place of the one of the backend.

```ts
import { backend, environment } from 'zirbana';
import { netbird } from 'zirbana/netbird';
import { tailscale } from 'zirbana/tailscale';
import { wireguard } from 'zirbana/wireguard';

const between = wireguard.network({ range: '10.77.0.0/24', relay: web });
const office = tailscale.tailnet('example.com', { tags: ['tag:shop'] });
const trial = netbird.network('https://netbird.example.com/api', { groups: ['shop'] });

const production = environment('production', web, data, { mesh: between });
export default backend('shop', shop, production, environment('staging', test, { mesh: trial }), environment('office', desk), { mesh: office });
```

| [INDEX] | [SUBJECT]           | [WIREGUARD]                                   | [TAILSCALE]            | [NETBIRD]                  |
| :-----: | :------------------ | :-------------------------------------------- | :--------------------- | :------------------------- |
|  [01]   | Account             | None                                          | Tailnet                | Hosted, or your own server |
|  [02]   | Address of machines | From `range`, by name                         | Given by the supplier  | Given by the supplier      |
|  [03]   | Machines join with  | Key each one makes                            | `tags`                 | `groups`, by name          |
|  [04]   | Access is decided   | By the firewall of each machine               | In the policy file     | In policies                |
|  [05]   | No direct way       | `relay`, a machine that reads what it carries | Relays of the supplier | Relays of the supplier     |

- Machines of a WireGuard network dial each other at a private address both have, otherwise at a public one
- Machines without a public address keep connections open
- `apply` opens `port` in the provider networks it creates and, with `upkeep.firewall`, on each machine for the others alone
- Machines that dial each other also meet through closed ports, as each keeps its connections open
- Without a [managed firewall](#021-host_firewall), every member of a WireGuard network reaches each port that another one opens at its mesh address
- `range` is a private IPv4 range, as containers have no IPv6 network. It has to fit the machines and overlap no declared network
- Ranges the engine picked change by themselves when a network or cluster declared later takes them
- `port` is UDP 51820 by default. `mtu` is 1280 bytes, which passes every usual path. State more where all paths between the machines carry it
- Each environment has a WireGuard network of its own, also when the backend declares it for all
- Relays forward in nftables before every filter rule, so neither Docker nor a firewall of the host stops them
- Relays find their members again within a second after a restart
- Linux answers for all its addresses on every interface, so the library drops what arrives for a mesh address elsewhere or claims a mesh source there
- Containers and pods of the machine itself still reach its mesh address

[`zirbana-mesh-networks`](../../crates/networking/mesh-networks/README.md) offers the same to other programs.

### [04.3]-[MEMBERS_OF_A_MESH]

Each complete `apply` joins every declared machine to the mesh of its environment, before Docker or a program there needs a way through it. Nobody enrolls a machine by hand, and an `apply` for selected apps joins nobody.

| [INDEX] | [STEP]                  | [EFFECT]                                                                                    |
| :-----: | :---------------------- | :------------------------------------------------------------------------------------------ |
|  [01]   | `machine:web/mesh:<id>` | `web` joins, or leaves                                                                      |
|  [02]   | `mesh:<id>`             | Members of a WireGuard network hear of each other. At a supplier, the access rules are open |
|  [03]   | `mesh:<id>/release`     | WireGuard network gives up its former range                                                 |

- State records which member a machine is. A device of the same name that somebody else enrolled is another one and stays as it is
- When a run ends between joining and recording, the next one joins under the same request and finds the same member
- New servers behind the same name join as new members
- Machines that already belong to another network stay there, and their step fails with the name of that network
- Machines whose client was stopped or removed join again in the next complete `apply`
- [`rotate`](security.md#044-mesh_keys) exchanges the private keys of a WireGuard network while its connections stay open
- `mesh:<id>` goes on without a machine that does not answer, and the next `apply` that reaches it tells it
- Machines leave a WireGuard network once every member that runs was told, so their step fails and is tried again while one does not answer
- Members that leave in the same run need no word, so silent machines that `destroy` gives up together do not wait for each other
- Members that are lost or switched off hear of a removal before they serve again
- Whoever changes the members of a mesh claims `mesh:<id>`, and memberships end one after the other, so no list of peers brings a machine back
- Environments that share a machine and a tailnet or NetBird server share its client and membership, which ends with the last one to leave
- Until then, the rules of those that left no longer admit the machine. One that does not answer leaves for all, and each joins it again later
- Devices at Tailscale have their request in the host name and peers at NetBird in a group, so a machine lost during its first join is found

At Tailscale and NetBird, the engine opens between the machines of an environment SSH, ports 10000 to 32767, from which it draws every port it publishes, and each fixed port that a declared connection leads to, such as the one of the proxy for private routes. Members of a [K3s cluster](clusters.md) reach the ports of K3s on each other as soon as the cluster is declared, so that it can start in the mesh. Machines of [another backend](#041-other_backends) with a grant reach that range on the machine of the server. It reads the ports of programs from the rules it installed on the machines, so a host opens first and its mesh second, also where a copy or a mount moves from one apply to the next. A mount waits while the supplier does not answer. On each machine, those rules admit to a published port only the programs that declared a connection to it. What else listens in that range is open to these machines unless `upkeep.firewall` [closes it](#021-host_firewall). Rules that a team wrote stay. Rules of the engine count by what they open now, so `plan` finds one that somebody changed at the supplier, and the next `apply` puts it back.

Plans say what the engine cannot do itself. The report of an `apply` has in `notes` which UDP ports are closed and which rules to add, as the run found them:
- Tags, groups and relays that the mesh still needs, before anything joins
- Machines that others dial without an answer, with the UDP port to open and `firewalld` or `ufw` where one of them runs there
- Pairs of machines whose traffic a relay forwards and can read
- Rules of the team that open more between the machines than their connections need
- Rules to add yourself when the policy file of a tailnet is kept elsewhere, such as in Git
- Ranges of a K3s cluster that Tailscale or NetBird numbers machines in

`apply` writes these rules and joins machines, so a key that only reads is not enough. A run also needs the key of a former mesh until its last membership has ended:
- At Tailscale, an access token has every right it needs, and an OAuth client owns at least one tag of the mesh
- OAuth clients need the scopes `devices:core`, `devices:routes`, `devices:posture_attributes`, `auth_keys`, `policy_file` and `feature_settings:read`
- At NetBird, the token belongs to a service user with the role `Admin`

When the mesh of an environment changes, the machines join the new one first. Data services and programs then restart with addresses there, so a program loses its services from their restart until its own. The former membership ends in the same `apply` once no program has a path through it.

- While a server has an address in both, programs dial the one in the declared mesh first
- Paths that are still in use keep the membership, and the step names the programs. The next complete `apply` goes on
- When SSH reaches a machine through the former mesh alone, that machine stays in it, and the step says so
- Give such a machine a public or private address, or a `jump` host that has one
- Machines have one client of Tailscale and one of NetBird, and each client is in one network at a time
- Machines that change between networks of one supplier leave the former one before they join the next
- Programs lose what they reach through the former network until they restart
- Changing `range` keeps the network. Its machines have an address in both ranges until every program has moved and each switched-off machine is back
- For a machine that left the definition, the supplier or the other members end the membership first, and then the machine itself if it answers
- `destroy` does the same before it gives up a host or deletes a server, and takes the access rules back once no machine is left in the mesh
- Lost machines stay in their mesh when they are proven to be off. Otherwise the mesh shuts them out, and they join again when they come back
- When SSH reaches a lost machine through its mesh alone, it stays there, as nothing could bring it back otherwise. `machine status` says so
- Programs of such a machine can still call others until it answers or somebody switches it off
- Nothing that writes data starts elsewhere before that

## [05]-[CHANGES_AND_REMOVAL]

Changing a subnet range declares a new subnet. A disjoint former subnet stays with its machines until removal. An overlapping replacement must remove the former subnet, its route table and NAT gateway first. Plans refuse replacement of protected, borrowed, adopted, occupied or unfinished resources. DigitalOcean's default subnet cannot change range.

Removing a peering between declared networks or a static route takes effect on a complete `apply`. Forwarding stays active while a retained route table needs it. Undeclared networks, subnets and NAT gateways can incur charges until `zirbana destroy production --apply`.

Review `zirbana destroy production` for remaining occupants before removal. Destroy keeps occupied networks and subnets with their route tables, including supplier-created default subnets. At Google Cloud the occupancy read covers machines and NAT gateways alone.

## [06]-[NOT_BUILT]

- Call a process on another machine that speaks neither HTTP nor gRPC
    - Definitions cannot say so, and the proxy would have to pass its connections on unread
- Encrypt traffic between instances of a cloud network. A mesh does so at every supplier alike
    - Google Cloud encrypts it already, and DigitalOcean has no such setting
    - AWS charges per VPC and hour to enforce it, and needs an exception for each gateway
    - Azure lets pass what stays unencrypted
- Close the private port of a declared container to everyone but the proxies that route to it
    - Docker picks that port at the start, and a fixed one would keep a `keepRunning` container from starting beside its former version
    - Until then, the networks of the machine reach such a container, and with `upkeep.firewall` nobody does
- Lead containers on a machine without an entrance to private routes through the proxy of their own machine, in place of a hosts file
    - No container would then hold the address of an entrance or start again when the entrances change
    - That proxy has to pass TLS on by hostname, which its library does not offer yet
- Let data services answer at their addresses in the former and the new mesh while programs move
    - Docker binds the port of a container to addresses when it starts, so that costs a second restart
    - Containers bound to an address that is gone do not start again after a reboot
