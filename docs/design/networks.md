# [NETWORKS]

Zirbana creates a network where you declare a `vpc` with a `provider`. All other machines keep the network and the firewall they have.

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

Libraries for [virtual networks](../../crates/networking/virtual-networks/README.md) and [mesh networks](../../crates/networking/mesh-networks/README.md) offer more than a deployment uses.

## [01]-[OPEN_PORTS]

After an `apply`, these programs listen on a machine:

| [INDEX] | [PROGRAM]                         | [ADDRESS]                                                                 |
| :-----: | :-------------------------------- | :------------------------------------------------------------------------ |
|  [01]   | Proxy, port 80                    | Every address, once a public route has no tunnel                          |
|  [02]   | Proxy, port 443                   | Same, with `acme`                                                         |
|  [03]   | Proxy, port 8081                  | Addresses in a `vpc` or the mesh, with a private route                    |
|  [04]   | Process without a route           | `127.0.0.1`                                                               |
|  [05]   | Process or container with a route | Private address, if the proxy is on another machine                       |
|  [06]   | Database or other service         | `127.0.0.1`, and the private address if an app on another machine uses it |
|  [07]   | Daemon                            | What the program itself opens                                             |

SSH stays as the host has it. Zirbana writes no firewall rules on the machine itself, except that `firewalld` of a new server lets in its `connection.port`. `ufw` there does not guard ports 80 and 443, as Docker opens them ahead of its rules. Outside a created network, whoever reaches the machine reaches its SSH port and its daemons.

## [02]-[SSH_ACCESS]

In a network the engine creates, the supplier's firewall admits this traffic and refuses the rest:
- SSH from the ranges in `operators`, on the SSH port of each machine with a public login
- Ports 80 and 443 from everywhere, under the conditions above, while the ingress machine is in the network
- All traffic between machines of the network and from its `peers`

Machines with `connection: { private: true }` or without a public address need no `operators`. Zirbana then has to reach them over a `jump` machine or from inside the network.

Rules cover the network and not single machines. While ports 80 and 443 are open for the proxy, another program that listens on one of them on any machine there is open too.

New rules open before the engine prepares a machine. Old ones close at the end of an `apply` for the whole environment that read and finished everything, once no resolver holds a DNS answer that needs them. After a failed `apply`, or one for chosen apps, they stay open.

Rules somebody else made are never closed. `plan` lists each one, and says when one opens SSH to more than `operators`. Rules that deny, or that it cannot read, are printed with `It can change who reaches SSH`. When a denial shuts out a stated rule as a whole, `plan` reports the network as refused and names that denial. Delete such rules at the supplier.

At AWS, the network ACL of each subnet with a way to the internet gateway counts too. Its entry with the lowest number that matches decides, and the answer needs an outbound entry for ports 1024 to 65535. ACLs of private subnets are not read.

Old rules stay open when closing them would shut out the address this run logs in from. The plan names the address. `apply` opens the new rules and releases the apps, removes nothing, and ends with a failure until `operators` admits the address or somebody applies from one that it does. A new network gives no login to compare. If you leave yourself out there, the first `apply` cannot log in. State the right range and run `apply` again, which first opens SSH through the supplier's API and then connects.

EC2 machines with `securityGroups` are guarded by those groups alone. Zirbana neither changes nor reads them, and neither `operators` nor the ports of the proxy have an effect there. `plan` names each such machine with its groups. Networks under `existing` or `adopt` keep their firewall as it is, so open the ports for SSH and the proxy yourself.

## [03]-[PROVIDER_NETWORKS]

Networks exist at AWS, Azure, DigitalOcean and Google Cloud. You state all ranges, except that `ipv6: true` on a `vpc` at AWS takes a range AWS picks, and each subnet with `ipv6: true` a part of it. Zirbana refuses overlaps inside a network and between `peers`, but knows nothing of your office or VPN. Only AWS and Azure can add a range to `blocks` later, and none can be removed.

Servers join their subnet when they are created. If you declare a running server in a subnet, it has to be there already, as the engine does not move it.

`peers: [other]` on one network connects it with another of the same supplier. At AWS, Azure and Google Cloud they can be in different accounts. When AWS reports a peering as failed, `apply` ends with its reason, and a removal takes that peering as gone.

`staticRoute(to, via)` sends traffic of a subnet through a machine, and Zirbana turns on forwarding there. It adds no address translation, so a machine that leads others to the internet needs that rule from you.

Machines without a public address need an exit to the internet, as the engine installs Docker and pulls images on them. `nat()` on a subnet creates a NAT gateway at each of the four suppliers, with `addresses` you reserved or one the supplier picks. AWS needs `uplink`, the range of a subnet with its own way out, where the gateway stands. DigitalOcean needs `size` and takes one address, Azure up to 16. Subnets behind a gateway at AWS get no IPv6 route to the internet.

AWS networks get an internet gateway, and new machines in them a public IPv4 address unless `publicIp` is `false`. The route to that gateway stands in the main route table, so subnets that somebody else adds to the network reach the internet too.

## [04]-[PRIVATE_PATHS]

Apps reach databases and other services on another machine, and the proxy reaches the copies it routes to. These connections use private addresses alone: `10/8`, `172.16/12`, `192.168/16`, `100.64/10` and `fc00::/7`. Paths have to lead there and back:
- Subnets of one `vpc`, directly or through the machine of a `staticRoute`
- Networks that are `peers`
- Mesh of the backend, the only path that encrypts the traffic

`vpc` without `provider` describes a network you made, such as the one of your hosting company. State its ranges and which machines are in it, and the engine compares them with the addresses the machines have.

`network: tailscale.tailnet('example.com')` or `netbird.network(...)` on `backend` names the mesh. Zirbana reads its device list and changes nothing there. Join each machine yourself, and give the device the name of the declared `machine`. The mesh is used only where exactly one connected and approved device has that name. Its access rules have to admit the ports.

## [05]-[CHANGES_AND_REMOVAL]

- Subnets with another range are new subnets. The former one stays with its machines, unless the new range overlaps it
- Former subnets under a new range go first, with their route table and NAT gateway, and `plan` names them
- While somebody else stands in such a subnet, `plan` refuses. `apply` for chosen apps has to include its removal
- DigitalOcean never removes the default subnet of a network, so its range cannot move
- Machines keep forwarding while the route table of a subnet that left the definition leads to them
- Dropped `peers` and `staticRoute` entries are removed by the next `apply` for the whole environment
- Networks, subnets and NAT gateways that leave the definition stay, and cost money, until `zirbana destroy production --apply`
- `destroy` keeps a subnet, its routes and its network while somebody else has something in it, and names that
- That holds for the default subnet a supplier made too. At Google Cloud `destroy` sees machines and NAT gateways alone

## [06]-[NOT_BUILT]

- Firewall rules on a host go in Docker's `DOCKER-USER` chain. Rules elsewhere do not see traffic to published ports
- With plain WireGuard, each machine makes its own key pair, and the engine receives the public key alone. State that leaks then opens no tunnel
- Machines stay in the old mesh until every connection uses the new one, as the engine can otherwise lose its own way to them
