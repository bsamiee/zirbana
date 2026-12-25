# [NETWORKS]

The engine creates a network where you declare a `vpc` with a `provider`. All other machines keep the network and the firewall they have.

```ts
import { app, backend, environment, machine, node, subnet, vpc } from 'zirbana';
import { digitalocean } from 'zirbana/digitalocean';

const image = 'ubuntu-26-04-x64';
const front = machine('front', digitalocean.droplet({ region: 'fra1', size: 's-1vcpu-1gb', image }));
const data = machine('data', digitalocean.droplet({ region: 'fra1', size: 's-2vcpu-4gb', image }));
const main = vpc('main', ['10.20.0.0/16'], subnet('10.20.1.0/24', { machines: [front, data] }), {
    provider: digitalocean.vpc('fra1'),
    operators: ['198.51.100.0/24'],
});

export default backend('shop', app('shop', node('./shop')), environment('production', front, data, main));
```

The [virtual networks](../../crates/networking/virtual-networks/README.md) and [mesh networks](../../crates/networking/mesh-networks/README.md) packages offer more than a deployment uses.

## [01]-[OPEN_PORTS]

After an `apply`, these programs listen on a machine:

| [INDEX] | [PROGRAM]                       | [ADDRESS]                                               |
| :-----: | :------------------------------ | :------------------------------------------------------ |
|  [01]   | Proxy, port 80                  | Every address, once a public route has no tunnel        |
|  [02]   | Proxy, port 443                 | The same, with `acme`                                   |
|  [03]   | Proxy, port 8081                | Private addresses in subnets of a `vpc`                 |
|  [04]   | Process                         | `127.0.0.1`                                             |
|  [05]   | Database or other service       | `127.0.0.1`                                             |
|  [06]   | Process, container with a route | Private address too, if the proxy is on another machine |
|  [07]   | Service with a caller elsewhere | Private address too                                     |
|  [08]   | Daemon                          | What the program itself opens                           |

SSH stays as the host has it. The engine writes no firewall rules on the machine itself. A `ufw` there does not guard ports 80 and 443, as Docker opens them ahead of its rules. Outside a created network, whoever reaches the machine reaches its SSH port and its daemons.

## [02]-[SSH_ACCESS]

In a network the engine creates, the supplier's firewall admits this traffic and refuses the rest:
- SSH from the ranges in `operators`, on the SSH port of each machine with a public login
- Ports 80 and 443 from everywhere, under the conditions above, while the ingress machine is in the network
- All traffic between machines of the network and from its `peers`

The definition is refused when a machine has a public login and `operators` is empty. Machines with `connection: { private: true }` or without a public address need none. The engine then has to reach them over a `jump` machine or from inside the network.

The rules cover the network and not single machines. While ports 80 and 443 are open for the proxy, another program that listens on one of them on any machine there is open too. An SSH port 80 or 443 beside a public ingress is therefore refused, unless `operators` admits the whole internet.

New rules open before the engine prepares a machine. Old ones close at the end of an `apply` for the whole environment that read and finished everything. A failed `apply`, or one for chosen apps, leaves them open. `plan` prints `SSH answers <ranges>` with each rule it will `open`, `close` or `keep`.

Rules somebody else made are never closed. `plan` lists each one, and says when one opens SSH to more than `operators`. A rule it cannot read is printed with `It may reach SSH`. Delete such rules at the supplier.

The engine does not compare `operators` with your own address. If you leave yourself out, the next `apply` cannot log in. State the right range and run `apply` again. When a machine does not answer and its network does not admit `operators`, `apply` first opens SSH through the supplier's API and then connects. `plan` opens nothing.

An EC2 machine with `securityGroups` is guarded by those groups alone. The engine neither changes nor reads them, and `operators` has no effect there. A network under `existing` or `adopt` keeps its firewall as it is. `operators` is refused on it, and you open the ports for SSH and the proxy yourself.

## [03]-[PROVIDER_NETWORKS]

| [INDEX] | [PROVIDER]             | [RANGES]                | [SUBNET_LOCATION] | [FIREWALL]                      |
| :-----: | :--------------------- | :---------------------- | :---------------- | :------------------------------ |
|  [01]   | `aws.vpc`              | IPv4, `/16` to `/28`    | Zone, optional    | Default security group          |
|  [02]   | `azure.virtualNetwork` | IPv4, subnets to `/29`  | None              | Security group on every subnet  |
|  [03]   | `digitalocean.vpc`     | Private, `/16` to `/28` | None              | Cloud firewall for all Droplets |
|  [04]   | `google.vpc`           | IPv4, subnets to `/29`  | Region, required  | Rules per port and IP version   |

You state all ranges. The engine refuses overlaps inside a network and between `peers`, but knows nothing of your office or VPN.

A server joins its subnet when it is created. If you declare a running server in a subnet, it has to be there already, as the engine does not move it. One machine can belong to one created network.

`peers: [other]` on one network connects it with another of the same supplier. At DigitalOcean both need the same `credential`. At AWS, Azure and Google Cloud they can be in different accounts.

`staticRoute(to, via)` sends traffic of a subnet through a machine. The engine turns on forwarding at the supplier and in the kernel of that machine. It adds no address translation, so a machine that leads others to the internet needs that rule from you. A server under `existing` or `adopt` has to forward already.

`nat({ size, address })` gives a DigitalOcean subnet its way out. With `address`, an unassigned IPv4 address of your account, others always see that one. The plan shows its cost as unknown.

AWS networks get an internet gateway, and new machines in them a public IPv4 address unless `publicIp` is `false`. Only DigitalOcean has a NAT gateway here. At the others, a machine without a public address needs an exit of your own, as the engine installs Docker and pulls images on it.

## [04]-[PRIVATE_PATHS]

Apps reach databases and other services on another machine, and the proxy reaches the copies it routes to. A process that calls a process of another app is always placed on the same machine.

The engine uses private addresses alone: `10/8`, `172.16/12`, `192.168/16`, `100.64/10` and `fc00::/7`. A path has to lead there and back:
- Subnets of one `vpc`, directly or through the machine of a `staticRoute`
- Networks that are `peers`
- The mesh of the backend

A `vpc` without `provider` describes a network you made, such as the one of your hosting company. State its ranges and which machines are in it, and the engine compares them with the addresses the machines have.

`network: tailscale.tailnet('example.com')` or `netbird.network(...)` on `backend` names the mesh. The engine reads its device list and changes nothing there. Join each machine yourself, and give the device the name of the declared `machine`. Unless exactly one device has that name, the plan says so and uses no mesh path for the machine. Access rules of the mesh have to admit the ports.

Without a path the plan refuses the app with `no open path joins <process> on <machine> and <service>`. With one, `apply` connects to each service from the app's Docker network before it starts a process, and a blocked port fails that app.

## [05]-[CHANGES_AND_REMOVAL]

- `blocks` can gain ranges at AWS and Azure. Removing a range is refused
- A subnet with another range is a new subnet. The former one stays with its machines, and `location` cannot change
- Dropped `peers` and `staticRoute` entries are removed by the next `apply` for the whole environment
- Networks, subnets and NAT gateways that leave the definition stay, and cost money, until `zirbana destroy production --apply`

`destroy` keeps a network while a machine or another recorded object needs it. It also keeps one that holds something nobody named, and prints what that is. A DigitalOcean firewall stays while a Droplet would stand without any.

After an interruption, run `apply` again. It reads the network at the supplier and creates only what is missing. A rule of the engine that somebody deleted is opened again the same way.

## [06]-[NOT_BUILT]

- Firewall rules on a host go in Docker's `DOCKER-USER` chain. Rules elsewhere do not see traffic to published ports
- With plain WireGuard, each machine makes its own key pair, and the engine receives the public key alone. State that leaks then opens no tunnel
- Machines stay in the old mesh until every connection uses the new one, as the engine can otherwise lose its own way to them
