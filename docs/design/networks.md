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

Replace `operators` with the SSH source ranges of your deployment clients before `zirbana apply production`. Use [virtual networks](../../crates/networking/virtual-networks/README.md) to reconcile cloud networks from Rust and [mesh networks](../../crates/networking/mesh-networks/README.md) to enroll and remove peers.

## [01]-[OPEN_PORTS]

Docker publishes listeners on host addresses according to placement and [routes](routes.md).

| [INDEX] | [LISTENER]               | [HOST_ADDRESS]                                                       |
| :-----: | :----------------------- | :------------------------------------------------------------------- |
|  [01]   | Direct HTTP, port 80     | All IPv4 addresses and, with public IPv6, all IPv6 addresses         |
|  [02]   | HTTPS, port 443          | Same as HTTP, with `acme`                                            |
|  [03]   | Private HTTP, port 8081  | Private addresses in declared subnets or mesh                        |
|  [04]   | Process                  | Loopback and, for a remote proxy, a private address                  |
|  [05]   | Routed container         | Private address for a remote proxy, Docker network for a local proxy |
|  [06]   | Self-hosted data service | Loopback and private addresses for consumers on other machines       |

Tunnel routes need no public listener at origin. Direct [previews](releases.md#061-previews) of the same backend on one machine [share a proxy](routes.md#04-new_versions) and its public ports. Hostnames distinguish previews. Arrange access on the template machine because previews omit provider networks and host upkeep.

Daemons open their own sockets. New servers open SSH in `firewalld` where installed. Docker processes published traffic before host `ufw` rules.

## [02]-[SSH_ACCESS]

On a provider network it creates, `apply` opens public SSH ports to `operators`. Nonempty network ranges override environment ranges. Public logins need explicit ranges. Use `connection: { private: true, jump: front }` to reach a provider machine through another machine, or omit `jump` when clients can reach it directly. Private logins need no public SSH rule.

Provider rules allow traffic inside a network and from its peers. Direct public ingress opens HTTP and, with ACME, HTTPS to all sources. Rules cover other listeners on those ports within their scope. Narrowing SSH sources requires a port distinct from public ingress.

| [INDEX] | [PROVIDER]   | [SCOPE]                                     |
| :-----: | :----------- | :------------------------------------------ |
|  [01]   | AWS          | Instances using the network's default group |
|  [02]   | Azure        | Machines in declared subnets                |
|  [03]   | DigitalOcean | Droplets in the network when `apply` runs   |
|  [04]   | Google Cloud | Instances in the network                    |

Manage access yourself for networks declared with `existing` or `adopt` and for EC2 instances with explicit `launch.securityGroups`. Declaring a subnet, route or gateway in such a network can manage that part independently.

`plan` reports other owners' rules, wider SSH access and rules it cannot interpret. A denial covering an entire requested rule blocks the change. Partial denials can prevent access. AWS checks include network ACLs of subnets with an internet gateway route. Lowest matching rule number wins and replies need outbound ports 1024 through 65535. Private AWS subnet ACLs, Google Cloud firewall policies and Azure interface groups are outside the read.

`apply` opens new provider rules before preparing machines. Closing former rules requires a complete environment apply and expiry of prior DNS answers. Failed or selected-app runs can leave both sets open.

`drift` compares observed access with the rules recorded by `apply`, including private access for the network and its peers. Another owner's rule can satisfy a recorded request when it covers the protocol, ports and source range. Losing that coverage counts as drift. Editing `operators` alone changes the declaration.

When closing a managed rule would exclude an observed SSH caller, `plan` names the address. New rules and releases can proceed, but closure fails. Add the address to `operators` or apply from an allowed address. New networks have no observed caller. If the initial login fails, correct `operators` and rerun `apply` to open access before reconnecting.

### [02.1]-[HOST_FIREWALL]

Set `upkeep: { firewall: true }` on a machine to install one host-wide nftables table under systemd. The table admits traffic allowed by any participating environment across all projects on that host. If one project opens port 80 to everyone, that applies to every listener on that port, including daemons and projects without a policy. Other firewalls can further restrict access.

- Host input drops traffic except established and related connections, loopback, ICMP, DHCP replies, allowed SSH and proxy traffic
- Private sources include attached and peered network ranges and [mesh addresses](#04-private_paths) that match the environment's machines
- `connection.private: true` also admits SSH from private sources. Only machines with this setting in a declared subnet can omit `operators`
- Private proxy access requires a private source and destination. Public proxy ports accept all sources
- New forwarded connections with destination NAT require a public proxy port or a private source and destination
- Machines of [another backend](#041-other_backends) reach the port of a database server they hold a grant for, and no other

Live rules preserve the applying SSH session. Include jump hosts and controllers in the sources for future logins. `apply` opens the new policy alongside the previous one. A partial or interrupted run can leave both policies active across reboots.

Whole-environment applies withdraw the former policy after deployment finishes. To withdraw all rules for this environment, set `upkeep.firewall` to `false` and apply while the machine remains declared. Other projects keep their rules. Removing the last policy removes the table and its boot service.

## [03]-[PROVIDER_NETWORKS]

Declare nonoverlapping CIDR blocks and subnets. Blocks of peered networks must be disjoint. DigitalOcean subnet ranges must be disjoint across networks using the same credential. Reserve ranges outside your office and VPN networks. AWS and Azure can add blocks. Existing blocks stay for the network's lifetime.

Declare each machine in one provider subnet within its account and location, or supply an existing interface or subnet in launch settings. New AWS subnets need an Availability Zone and Google Cloud subnets a region. New machines join at launch. Listing an existing machine describes its attachment and never moves it. [Inventory](providers.md#031-inventory) lists native networks and subnets in configured scopes.

AWS `ipv6: true` requests a provider-assigned range on a VPC and part of that range on a subnet. For each declared public subnet, the engine puts the internet gateway route in a table for that subnet. The VPC’s main table stays unchanged. Set `launch.publicIp: false` to omit a public IPv4 address. Google Cloud assigns one only with `launch.externalIp: true`.

Declare `peers: [other]` once to connect networks of one supplier in both directions. AWS, Azure and Google Cloud allow different accounts. DigitalOcean requires one. When AWS reports a failed peering, `apply` reports its reason and removal treats it as gone.

Declare `staticRoute(to, via)` on a provider subnet to enable forwarding through a machine. DigitalOcean requires a next hop in that subnet. Other suppliers require another subnet of the same network. Configure address translation yourself on a machine providing internet access.

Private machines need outbound access for packages and images. Add `nat` to an IPv4 subnet without another default route. Supply unassigned public IPv4 addresses in `addresses` or let the supplier allocate them.

| [INDEX] | [PROVIDER]   | [GATEWAY]                                                                   |
| :-----: | :----------- | :-------------------------------------------------------------------------- |
|  [01]   | AWS          | `nat({ uplink: '10.20.1.0/24' })` names another subnet with internet access |
|  [02]   | Azure        | `nat()` or up to 16 addresses                                               |
|  [03]   | DigitalOcean | `nat({ size: 1 })` with at most one address                                 |
|  [04]   | Google Cloud | `nat()` on a Cloud Router for that subnet                                   |

AWS subnets behind a NAT gateway get no IPv6 internet route.

## [04]-[PRIVATE_PATHS]

Placement needs a path in both directions between machines for app connections to self-hosted services and proxy connections to backends. Both ends must use the same address family. Eligible addresses belong to `10.0.0.0/8`, `172.16.0.0/12`, `192.168.0.0/16`, `100.64.0.0/10` or `fc00::/7`. References between processes require one machine.

For a VPC, placement uses declared subnets, peerings and static routes. Plans can use subnet ranges provisionally for new machines. Deployment needs an observed address in the declared subnet. A declaration alone establishes no connectivity.

Set `network: tailscale.tailnet('example.com')` or `network: netbird.network('https://api.netbird.io/api')` on the backend for an encrypted mesh. Enroll machines under their declaration names and configure mesh access yourself. Placement and the host firewall use only private addresses reported by both the host and its peer. Exactly one ready peer must have the machine's name. A matching address cannot resolve duplicate names. An unread mesh supplies no path.

Before supplying a remote service address to a container, deployment tries its ports from the source machine's application network. It selects an address that reaches all required ports. The proxy uses Docker DNS on its own machine and fixed private port bindings on others.

### [04.1]-[OTHER_BACKENDS]

A grant opens a path to the database server beside its login. Neither definition states an address. Each environment reports the SSH host key and the private addresses of its machines, and the plan of the other side selects a path for each machine from them.

| [INDEX] | [SERVER_ON]                     | [PATH]                           | [OPEN_TO]                         |
| :-----: | :------------------------------ | :------------------------------- | :-------------------------------- |
|  [01]   | Machine both backends deploy to | Docker network of both           | Containers of apps with the grant |
|  [02]   | Machine on a network of both    | Its private address, without TLS | Private addresses of the consumer |

- A machine is the same for both when they recorded the same SSH host key
- A network is common when both name the same mesh or supplier network, or when either side declares a peering between their networks
- For a network without `provider`, the blocks each side declares have to contain the address of the other. Unrelated networks with equal blocks look common that way, and `provider` tells them apart
- Without a managed firewall on its machine, a server with a private address answers every machine on that network

The first grant to an environment on another machine gives the server a private address, which restarts its container. The plan lists the new address without naming the restart. Joining a Docker network leaves the container running. A server that got a private address keeps it after the grant ends, and the managed firewall then closes its port.

When the server has not opened a path yet, the consumer's plan names the machine and the `apply` to run in the other backend. When no path can exist, it lists the networks of both machines and what would connect them.

## [05]-[CHANGES_AND_REMOVAL]

Changing a subnet range declares a new subnet. A disjoint former subnet stays with its machines until removal. An overlapping replacement must remove the former subnet, its route table and NAT gateway first. Plans refuse replacement of protected, borrowed, adopted, occupied or unfinished resources. DigitalOcean's default subnet cannot change range.

Removing a peering between declared networks or a static route takes effect on a complete `apply`. Forwarding stays active while a retained route table needs it. Undeclared networks, subnets and NAT gateways can incur charges until `zirbana destroy production --apply`.

Review `zirbana destroy production` for remaining occupants before removal. Destroy keeps occupied networks and subnets with their route tables, including supplier-created default subnets. At Google Cloud the occupancy read covers machines and NAT gateways alone.

## [06]-[NOT_BUILT]

- Enroll and remove mesh peers during deployment to connect newly ordered machines without manual enrollment
- Generate WireGuard keys on each machine to keep private keys out of deployment state
- Keep former mesh paths through a move until clients and workloads reach their destinations, as deployment itself can use those paths
- Grant a database at a supplier. Its allowlist then needs the public addresses of the consumer's machines, or those of their NAT gateway. Plans refuse such a grant until then
- Supply a granted database to programs outside containers, which reach it over loopback on the same machine
