# Connectivity and names

A process needs an address from the place where it runs. A developer on a laptop, a container in a bridge, a supervised host process and a client in another region can reach the same logical service through different addresses.

## Current behavior

A Docker project uses its own bridges and service names. Inspect existing network membership before attaching or replacing a container. Preserve attachments that belong to a different owner. Publish a host port when the consumer is outside the bridge. The detached guestbook publishes its HTTP listener on the target's loopback address. It has no public ingress.

SSH connects to the selected machine independently of the network provider. A reserved port is held until the service can bind it. A local forward gives the controller a temporary endpoint for remote administration. Close the relay and listener when the operation ends. A machine shell, an exec in a running process and a database client each need their own target and exit status.

The definition accepts IPv4 and IPv6 networks, subnets and static routes. Tailscale and NetBird can supply peer observations. The engine can inspect DNS authority through Cloudflare, DigitalOcean, Route 53, Google Cloud DNS, Azure public DNS and external DNS. Observing a zone, a peer or a declared route does not provision a network. A configured Traefik service can route supported internal traffic. Named apply still refuses public route and virtual network deployment.

## What a public or cross-host service requires

1. Derive the address families, source and destination scopes, port ownership and allowed traffic from the consuming workloads. Report overlaps, unreachable gateways and missing paths. Choose physical links, a provider network or an overlay according to the deployment. No particular DNS or mesh vendor is required.
2. Own the relevant VPC or virtual network, prefixes, subnets, routes, peering, private endpoints, firewall rules, NAT and fixed outbound addresses. Distinguish advertised routes from working paths. Reconcile overlay enrollment, peer removal and policy separately from cloud routing.
3. Resolve zones and delegation. Match records by owner, name, type and value set. Preserve unrelated records. Keep the provider's update receipt and observe authoritative propagation. Handle split public and private authority, proxies and conflicting ownership.
4. Issue and renew certificates. Carry challenge ownership, key placement, chain distribution and expiry through proxy replacement. Distinguish TLS at the edge from TLS to the origin and partner mutual authentication.
5. Bind a public hostname to healthy backends. Coordinate load balancing, health, request limits, traffic cutover, connection draining and rollback. Route private traffic independently. Signed media playback needs origin protection, expiry, caching and key rotation.
6. Preserve a client's logical endpoint across a move. Change the destination only after the new service is ready and its data position permits the switch. Respect DNS caching and the lifetime of established connections.
