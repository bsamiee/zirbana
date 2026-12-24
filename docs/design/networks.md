# [NETWORKS]

Private connectivity and public reachability have separate owners. Network choices cover address ranges, routes, mesh peers, firewall policy, private service endpoints and outbound addresses.

See [virtual networks](../../crates/networking/virtual-networks/README.md) and [mesh networks](../../crates/networking/mesh-networks/README.md) for available provider operations. Address allocation and end-to-end network reconciliation below describe the target.

## [01]-[ADDRESS_SPACE]

One machine can use a local bridge. A fleet uses a self-managed network unless the definition selects a hosted or external network. A provider-required subnet is part of machine placement and appears in the plan. It does not select a paid NAT service, mesh, address or DNS supplier.

Ranges and subnet placement stay explicit when they matter to a peer or a customer. Automatic allocation derives free ranges from observed host, provider, overlay and container routes and records them. IP families, MTU and required reachability are endpoint capabilities. One reservation remains associated with its logical network across applies.

| [INDEX] | [NETWORK]    | [FIREWALL]             | [EGRESS]        | [PRIVATE_ENDPOINT]       |
| :-----: | :----------- | :--------------------- | :-------------- | :----------------------- |
|  [01]   | AWS VPC      | Security group         | NAT gateway     | PrivateLink              |
|  [02]   | Google VPC   | VPC firewall           | Cloud NAT       | Private Service Connect  |
|  [03]   | Azure VNet   | Network security group | NAT Gateway     | Private Link             |
|  [04]   | DigitalOcean | Cloud firewall         | VPC NAT gateway | Provider private address |

Provider modules state available location, IP, peering and routing operations. Peering resolves both owners, route directions and name resolution. Transit requires a selected gateway or native transit service. Observe usable egress from each subnet.

## [02]-[MESHES]

| [INDEX] | [SUPPLIER] | [CONTROL]                    | [CONNECTIVITY]                     |
| :-----: | :--------- | :--------------------------- | :--------------------------------- |
|  [01]   | WireGuard  | Engine manages peers         | Direct or declared forwarding peer |
|  [02]   | Headscale  | Company-operated control API | Direct overlay and DERP relay      |
|  [03]   | NetBird    | Company or hosted control    | Direct overlay and relay           |
|  [04]   | Tailscale  | Hosted control               | Direct overlay and DERP relay      |

WireGuard keys are generated per peer and remain with their owner. Advertised subnets, peer permissions, relays and addresses belong to the selected scope. Enrollment issues a bounded credential and records the enrolled peer ID before retiring it. A policy update on a shared control plane changes owned groups or entries under a native condition. A route change names both affected directions. A mesh change can attach peers to both networks while names and connections move.

## [03]-[SERVICE_DISCOVERY]

Local service names resolve only in their intended environment or shared network. A host process receives a reachable published address. A container or pod receives an internal name and port. Proxies balance across ready copies. DNS supplies endpoints with declared staleness bounds. Hosted endpoints retain the server names expected by their TLS certificates.

Generated paths include cross-host forwarding, IPv4 and IPv6 support, search domains and service routes. Record the target address and family from each calling network. An address that can be resolved but cannot be reached is reported independently of service readiness. MTU follows the actual routed link and encapsulation. Container bridge and cluster ranges remain disjoint from attached networks and peers.

## [04]-[FIREWALL_AND_EGRESS]

When an environment creates a provider network, list the source ranges for public SSH in `operators`. The grant applies to every public SSH port on that network. A direct public route opens HTTP to IPv4 and IPv6 clients, and certificates also open HTTPS. Those rules reach every subnet, so the engine refuses an SSH port that would admit clients outside the declared ranges. Choose another SSH port or place the gateway on a separate network. Private routes and tunnels need no public listener.

Rules derive from declared public listeners, private service dependencies, operators, probes and explicit allowances. Compare provider and host policy, including existing foreign grants. A declared private service exposed by an independent rule is reported as exposed. Rules remain scoped to source, destination, protocol and family. Published Docker ports need equivalent host filtering using Docker's supported firewall integration.

Preserve operator reachability through changes to SSH, addresses and routing. Recover network changes through the machine access path. Shared provider rules and policies remain under their current owners unless adopted. [Machine preparation](machines.md)

Fixed egress allocates addresses to the declared NAT service or forwarding machines. Plans show the externally visible addresses, availability of each path and charges. Observe each exit from the networks that use it. Reply routes preserve valid connection paths. AWS, Google Cloud, Azure, DigitalOcean and company-operated gateways report their own location, supported protocol and failover boundaries.

## [05]-[CHANGES]

Changing address space adds or replaces subnets according to native capability. A new supplier receives policy, routes and reachable endpoints before callers leave the old path. Hold native IDs and connection details until DNS caches and connection drains finish. Unreachable peers lose eligible backend copies and retain their ownership records for recovery. Removal releases dependent endpoints, routes and gateways before networks. Reserved addresses serving retained or external consumers remain recorded.
