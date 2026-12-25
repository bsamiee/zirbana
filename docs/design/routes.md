# [ROUTES]

Routes give processes, containers and buckets addresses. Environments select DNS, certificates, ingress, edge and traffic protection independently.

Current [DNS](../../crates/networking/dns/README.md), [Traefik](../../crates/networking/reverse-proxy/README.md) and [Cloudflare edge](../../crates/networking/edge/README.md) operations are documented by their packages. Shared ingress, generalized traffic policy and engine-owned certificates follow the contract below.

## [01]-[ADDRESSES]

With a default zone, the only process that listens in an environment answers at the zone, under the environment label if there is one. It stops doing so once a route names it, or another route takes that hostname. With several listening processes, state a route for each one that the outside reaches, such as `route(web)` and `route(api, { subdomain: 'api' })`. A process without a route stays internal. An environment that states a zone, several listening processes and no route is refused.

Planned routing matches hostname, port, protocol, path and headers. Conflicts name both owners.

| [INDEX] | [PROTOCOL] | [ROUTING_INPUT]                    |
| :-----: | :--------- | :--------------------------------- |
|  [01]   | HTTP       | Host, path, headers and method     |
|  [02]   | TLS        | Server name and termination policy |
|  [03]   | TCP        | Listener address and port          |
|  [04]   | UDP        | Listener address and port          |

Private routes publish only to declared callers' networks. Names can survive backend, machine and supplier changes. Public and private endpoints have independent reachability and certificate requirements.

## [02]-[DNS]

| [INDEX] | [SUPPLIER]           | [UPDATE_BOUNDARY]                               |
| :-----: | :------------------- | :---------------------------------------------- |
|  [01]   | BIND, Knot, PowerDNS | RFC 2136 update and prerequisites where enabled |
|  [02]   | Route 53, Cloud DNS  | Provider record-set changes with prior values   |
|  [03]   | Azure DNS            | Conditional write per record set                |
|  [04]   | Cloudflare           | Batch transaction, distributed propagation      |
|  [05]   | DigitalOcean         | Resource operations by record                   |
|  [06]   | External DNS         | Expected records observed over DNS              |

Zone and record ownership are separate. Compare exact owned record sets, including TTL and routing policy, and preserve foreign records. A new zone becomes usable after parent delegation. Zone transfer copies applicable records, coordinates nameserver and DNSSEC delegation, and holds the old zone until cached answers can expire. Removal preserves externally owned or still-delegated zones.

Provider acceptance and authoritative DNS responses are separate outcomes. Recursive caches can serve prior data until TTL expiry. Cloudflare commits batches centrally while individual records can propagate independently. [Cloudflare DNS batch API](https://developers.cloudflare.com/api/dns/records/methods/bulk-apply/)

## [03]-[CERTIFICATES]

ACME orders record their URL and authorization state. DNS-01 publishes and observes challenge records at the appropriate authority. HTTP-01 publishes a reachable challenge path first. Wildcards use DNS-01. Issuance and renewal observe CA order status, retry advice and the ACME Renewal Information window when supplied. Install the full chain and use the certificate's names and expiration to determine readiness at every serving endpoint. Remove the operation's challenge records after use.

Choose a public CA, private ACME authority or certificates from an explicitly selected hosted termination service. A provider-issued certificate can be usable only at that provider's listener. CAA, ownership and delegation are independent of the machine account. A named route can use a private authority for partner or device clients, with separate trust and revocation from its public server certificate. [ACME](https://www.rfc-editor.org/rfc/rfc8555.html) and [ACME Renewal Information](https://www.rfc-editor.org/rfc/rfc9773.html)

## [04]-[TRAFFIC]

Traefik or Envoy on company machines, Gateway API implementations on clusters and load balancers from AWS, Google Cloud, Azure and DigitalOcean can serve routes. The chosen supplier states supported protocols, timeouts, matching, session affinity, weighting and health checks. Planning refuses a required behavior the combination cannot deliver.

- Stage routes with ready backends and observe the installed revision at each serving proxy before moving addresses
- Drain old backends after announcing the new revision, with an explicit deadline for remaining connections
- Preserve upgrades, streaming, WebSockets and gRPC where declared. Proxies drain connections and apps own graceful closure and reconnect state
- Retry only when request semantics and the downstream effect permit it. Distinguish connection failures from app responses
- Remove unreachable endpoints according to health evidence while retaining the last recoverable route configuration

## [05]-[EDGE_AND_SIGNED_ACCESS]

Environments can use an ingress proxy, public gateway into a private mesh, hosted tunnel or CDN. Cloudflare, CloudFront, Cloud CDN, Front Door, Fastly and Bunny have different origin, zone, TLS and signed-access requirements. Report them before selecting a route. Record tunnel connectors, origins and DNS records independently. Trust visitor headers only from configured proxies or edge networks.

Cache policies derive from origin headers and route rules. Preserve cache variance across representation and authorization boundaries. Use purge by path, tag or version where the supplier supports it. An unsupported purge has a visible expiry delay. [HTTP Caching](https://www.rfc-editor.org/rfc/rfc9111.html)

Signed playback grants an object or path prefix, for a stated expiration, without giving customers the origin credential. HLS and DASH manifests and their segments remain reachable under that grant. Verify access before serving cached content. Use the edge's native signed URLs or cookies when they match the declared behavior, or verify at the controlled gateway. During an edge move, let old grants finish or list the grants that need renewal. [CloudFront signed cookies](https://docs.aws.amazon.com/AmazonCloudFront/latest/DeveloperGuide/private-content-signed-cookies.html)

## [06]-[PROTECTION]

Routes can require client certificates, authorization, request budgets or web filtering. Count by declared key (client, customer or route) with stated scope and burst. Distributed enforcement reports its approximation and outage behavior. When a counter or WAF is unavailable, apply the declared fail-open or fail-closed policy and record affected requests.

Self-hosted filtering can use CrowdSec AppSec or Coraza with OWASP CRS. Hosted alternatives include AWS WAF, Cloud Armor, Azure WAF, Cloudflare WAF and Fastly. Rules specify scope, identity, action and exclusions. Detection and blocking report separate results. Volumetric protection is contingent on the network in front of the origin. [CrowdSec AppSec](https://docs.crowdsec.net/docs/next/appsec/intro/) and [OWASP Coraza](https://www.coraza.io/docs/)

## [07]-[CUTOVER_AND_REMOVAL]

Add or replace a route by staging backend, certificate and ingress before accepting production traffic, with challenge-specific DNS ordering. Changing DNS or the edge keeps both reachable through the previous TTL and connection drain. Removing a route withdraws its records, drains traffic and releases owned certificate or listener state after other routes stop referencing it. If a supplier cannot stage both paths, the plan states the interruption and recovery method.
