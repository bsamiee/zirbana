# [NETWORKS]

Private paths between machines, services and people: provider networks, meshes, private names, firewalls and outbound addresses.

## [01]-[DEFINITION]

```ts
environment('production', {
    machines: [web, worker],
    services: { network: wireguard() },
});

environment('regulated', {
    accounts: [aws.account('live', { id: '222222222222', region: 'eu-central-1' })],
    services: {
        network: aws.vpc({ range: '10.20.0.0/16', zones: 3, egress: 'fixed', peers: [existing('vpc-0a1b2c3d')] }),
    },
    routes: [route(admin.processes.web, { subdomain: 'admin', access: 'private' })],
});
```

`network` is optional. Omitted, it follows from `machines`:
- One machine -> none
- Machines of one account and region -> provider network
- Machines spread further -> `wireguard`

| [INDEX] | [FIELD]      | [HOLDS]                                                      | [DEFAULT]                  |
| :-----: | :----------- | :----------------------------------------------------------- | :------------------------- |
|  [01]   | `range`      | IPv4 range, with `range6` for IPv6                           | Free /16 of `10.0.0.0/8`   |
|  [02]   | `containers` | Range container networks draw a /24 per machine from         | `10.192.0.0/10`            |
|  [03]   | `peers`      | Networks to peer with                                        | None                       |
|  [04]   | `egress`     | `fixed` sends outbound traffic from reserved addresses       | Each machine's own address |
|  [05]   | `endpoints`  | Provider services reached privately (`s3`, `secretsmanager`) | None                       |
|  [06]   | `allow`      | Ranges admitted to a process no route serves                 | None                       |
|  [07]   | `operators`  | Ranges reaching SSH on machines outside the network          | This computer's address    |

## [02]-[PROVIDER_NETWORKS]

| [INDEX] | [SUPPLIER]             | [FIREWALL]             | [NAT]                   | [PRIVATE_ENDPOINT]      |
| :-----: | :--------------------- | :--------------------- | :---------------------- | :---------------------- |
|  [01]   | `aws.vpc`              | Security group         | NAT gateway, Elastic IP | PrivateLink             |
|  [02]   | `google.vpc`           | VPC firewall rule      | Cloud NAT               | Private Service Connect |
|  [03]   | `azure.virtualNetwork` | Network security group | NAT Gateway             | Private Link            |
|  [04]   | `digitalocean.vpc`     | Cloud firewall         | NAT gateway             | Service's VPC address   |

- AWS networks receive an internet gateway, a `0.0.0.0/0` route and one subnet per zone
- Google Cloud networks are custom mode with one subnet per region. Its default network opens port 22 to every address and stays unused
- Azure machines receive a network interface and a security group. Subnets hold no tags, and a tag on their network names each
- DigitalOcean filters at each machine. Its cloud firewall follows the network's tag, given at creation, and admits private addresses
- Peering needs ranges without overlap and routes on both sides. Traffic never passes through it to a third network

## [03]-[MESHES]

| [INDEX] | [SUPPLIER]    | [RUN_BY]  | [JOIN]                         | [BEHIND_NAT]                         | [POLICY]                     |
| :-----: | :------------ | :-------- | :----------------------------- | :----------------------------------- | :--------------------------- |
|  [01]   | `wireguard()` | Company   | Engine writes keys and peers   | Through a peer with a public address | `nftables` on each machine   |
|  [02]   | `headscale()` | Company   | One-use pre-authentication key | DERP relay                           | Policy file                  |
|  [03]   | `netbird()`   | Either    | One-use setup key              | NetBird relay                        | Groups and policies          |
|  [04]   | `tailscale()` | Tailscale | One-use tagged auth key        | DERP relay                           | Policy file under `If-Match` |

- WireGuard peers listen on UDP 51820. Private keys are generated on their machine, and `PersistentKeepalive` is 25 seconds behind NAT
- Key rotation adds a second interface, moves routes to it, then removes the first
- Auth keys are used once and expire after the `apply` creating them. Removing a machine deletes its device at the supplier
- Policy documents are shared by a whole tailnet. Engine writes only entries naming the environment's tag, and a lost `ETag` race is planned again
- `endpoint` on `tailscale` and `netbird` names a self-hosted control server

## [04]-[NAMES]

| [INDEX] | [THING]         | [NAME]                     | [ANSWERS]                             |
| :-----: | :-------------- | :------------------------- | :------------------------------------ |
|  [01]   | App process     | `<process>.<app>.internal` | Caller's own proxy, over ready copies |
|  [02]   | App's resource  | `<key>.<app>.internal`     | Service's private address             |
|  [03]   | Shared resource | `<name>.internal`          | Service's private address             |
|  [04]   | Hosted service  | Provider's host name       | Provider                              |

- ICANN reserves `internal` for private use. Hosted services keep their provider's name, which `verify-full` compares with the certificate
- CoreDNS answers on every machine from a hosts file with a 5-second TTL. K3s clusters answer the same names from their own CoreDNS
- Containers receive that resolver, search domain `internal` and `ndots:1` at creation, and later growth recreates none
- Proxies balance calls between apps, never DNS: glibc sorts answers, and a dropped address holds a client through TCP retries
- On a laptop `HOST` is `127.0.0.1`. Node resolves `localhost` to `::1` first, which a Mac guest does not forward

## [05]-[CONTAINER_NETWORKS]

- Each machine has one bridge per environment on its own /24, drawn clear of provider routes, mesh routes and interface ranges
- `com.docker.network.bridge.enable_ip_masquerade` is `false`, which shows peers the caller's address
- Internet traffic is masqueraded by an engine rule
- Bridges take the mesh interface's MTU: 1420 for WireGuard, 1280 for Tailscale. MSS clamping covers TCP alone
- Rules are a systemd unit ordered before `docker.service`, which restores containers during its own start
- Containers publish on loopback or a private address. Ports on `0.0.0.0` bypass `ufw`

## [06]-[FIREWALLS]

- Routes, resource use, operator access and probes derive every rule. Rules apply at the provider and in each host's `nftables`
- Public inbound is 80 and 443 on machines serving routes, and each TCP route's port
- SSH accepts `operators` until a machine joins its network, then that network alone
- Unstated, `operators` is the public address of the computer applying, read from the RIPE NCC
- Plans list each rule they open, keep or close. Rules of another owner stay, and plans list them
- Applying from another address opens SSH to it first, then plans the machines behind it
- Machines from a provider without a firewall have host rules alone, which the plan states
- `allow: [{ from: '198.51.100.0/24', to: api.processes.sync }]` admits a partner to a port with no route

## [07]-[FIXED_EGRESS]

- `egress: 'fixed'` reserves addresses at the network's NAT gateway. Plans print them for a partner's allowlist, with gateway and traffic price
- Meshes choose a pair of machines per location, each with a reserved address, to forward for the others. Either serves alone
- Probes run through the exit in use, since a gateway answering ping can drop traffic
- Replies to inbound connections leave by the interface they arrived on, through a connection mark

## [08]-[CHANGES]

| [INDEX] | [EVENT]               | [ENGINE]                                                                                                 |
| :-----: | :-------------------- | :------------------------------------------------------------------------------------------------------- |
|  [01]   | Create                | Refuses overlapping ranges, naming both owners, then proves each path from its source                    |
|  [02]   | `range` changed       | Adds a range where the provider can, otherwise plans a second network and a move                         |
|  [03]   | Supplier changed      | Joins machines to both networks, moves names, waits for old connections to end, leaves the first         |
|  [04]   | Rule or route changed | Applies it under the rollback timer in [machines](machines.md)                                           |
|  [05]   | Peer unreachable      | Keeps its last configuration, removes its copies from every proxy, reports the path                      |
|  [06]   | Removed               | Deletes endpoints, NAT, routes, subnets, then the network. Reserved egress addresses stay until released |
