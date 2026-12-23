# [ROUTES]

Paths from a name to a process, container or bucket: DNS, certificates, proxies, load balancers, edges, tunnels, signed access and protection.

## [01]-[DEFINITION]

```ts
environment('production', {
    domain: 'studio.dev',
    machines: [one, two],
    services: {
        dns: google.cloudDns(),
        certificates: letsEncrypt({ email: 'ops@studio.dev' }),
        ingress: traefik(),
        edge: fastly.cdn(),
        waf: crowdsec(),
    },
    routes: [
        route(api.processes.web, { subdomain: 'api', timeout: '60s', limit: { requests: 100, per: '1s' } }),
        route(partner.processes.web, { subdomain: 'partners', clientCertificate: './partner-ca.pem' }),
        route(ingest.processes.tcp, { subdomain: 'ingest', protocol: 'tls' }),
        route(videos, { subdomain: 'media', access: 'signed' }),
    ],
});
```

- Apps with one listening process receive a route at `domain`. Every other route is stated, and routes sharing one address are refused
- `path`, `headers` and `redirect` match as Gateway API's `HTTPRoute` does. `protocol` is `http`, `tls` by server name, `tcp` or `udp`
- Labels under another environment's domain take its prefix (`staging-api.studio.dev`)

## [02]-[DNS]

| [INDEX] | [SUPPLIER]         | [CHANGE]                           | [CONDITION]                                |
| :-----: | :----------------- | :--------------------------------- | :----------------------------------------- |
|  [01]   | `rfc2136.zone`     | One update message, atomic         | Prerequisite section. PowerDNS, Knot, BIND |
|  [02]   | `aws.route53`      | `ChangeResourceRecordSets`, atomic | Deletes name exact prior values            |
|  [03]   | `google.cloudDns`  | `changes.create`, atomic           | Deletes name exact prior values            |
|  [04]   | `azure.dns`        | One call per record set            | `If-Match`, `If-None-Match: *`             |
|  [05]   | `cloudflare.dns`   | Batch, atomic                      | Read before write                          |
|  [06]   | `digitalocean.dns` | One call per record                | Read before write                          |
|  [07]   | `external.dns`     | Printed for a person               | Read from authoritative servers            |

- Zones are adopted or created and never deleted. New zones print their name servers, and dependents wait for delegation
- Records the engine did not write stay. One occupying a wanted name is refused by name
- Changes finish when every authoritative server answers them. Plans name the gap where a provider has no batch

## [03]-[CERTIFICATES]

1. Account key and certificate key are sealed, then the order is placed and its URL recorded
2. DNS-01 records are written, read at every authoritative server, then the challenge is answered
3. Certificate goes to every proxy as a file or a Kubernetes `Secret`, and challenge records are deleted

- ACME suppliers are `letsEncrypt`, `googleTrust`, `zeroSsl` and `acme({ directory })` for step-ca or OpenBao
- Certificates managed by AWS, Google Cloud, Azure or Cloudflare serve that provider's load balancer or CDN alone
- Zones without an API delegate `_acme-challenge` by CNAME to one with an API, or use HTTP-01
- HTTP-01 orders follow address records confirmed at every authoritative server, as their challenge arrives through them
- Controllers renew inside the window of ACME Renewal Information (RFC 9773), exempt from Let's Encrypt's rate limits
- Let's Encrypt issues 50 certificates per registered domain and 5 per identical name set in 7 days. Previews share one wildcard

## [04]-[INGRESS]

| [INDEX] | [SUPPLIER]                                               | [RUNS]                                                             |
| :-----: | :------------------------------------------------------- | :----------------------------------------------------------------- |
|  [01]   | `traefik`                                                | Catalog default. Every machine with a public address, or a cluster |
|  [02]   | `envoy`                                                  | Same places, with Envoy Gateway on a cluster                       |
|  [03]   | `aws.applicationLoadBalancer`, `aws.networkLoadBalancer` | HTTP, or TCP and UDP                                               |
|  [04]   | `google.loadBalancer`, `azure.applicationGateway`        | Global or regional HTTP, regional HTTP                             |
|  [05]   | `digitalocean.loadBalancer`                              | Regional or global                                                 |

- One proxy per machine serves every project on it. Routes are files staged and renamed, never container labels
- Copies pass `ready` before any proxy lists them, and the engine reads each proxy's routes back before removing an old copy
- Proxies run each process's `ready` check at its own interval, with a dial timeout of 1 second
- Idempotent requests retry on 502 and 504 at another copy, in the caller's location first
- Each public machine has an address record. Losing one removes its record, or gives its reserved address to a peer. Last records stay

### [04.1]-[DRAIN]

- `stop.drain` is the longest `timeout` of routes reaching a process unless stated, else 30 seconds
- Proxies send a leaving copy no request, and wait for its open ones
- Long connections close by protocol: WebSocket code 1001, HTTP/2 `GOAWAY`
- Connections left at the deadline are cut and counted, and their release finishes

## [05]-[EDGE]

| [INDEX] | [SUPPLIER]                           | [IN_FRONT]                 | [SIGNATURE_CHECK]              | [BOUND]                             |
| :-----: | :----------------------------------- | :------------------------- | :----------------------------- | :---------------------------------- |
|  [01]   | None                                 | Proxy itself               | Proxy's forward authentication | Response cache by RFC 9111          |
|  [02]   | `gateway({ on })`                    | Public machine on the mesh | Same                           | Machines with no public address     |
|  [03]   | `cloudflare.cdn`                     | Proxied record             | Worker                         | 100 MB request body on Free and Pro |
|  [04]   | `cloudflare.tunnel`                  | `cloudflared`, port 7844   | Worker                         | Zone at Cloudflare, 25 connectors   |
|  [05]   | `aws.cloudfront`                     | Distribution               | Function with a KeyValueStore  | ACM certificate in `us-east-1`      |
|  [06]   | `google.cloudCdn`, `azure.frontDoor` | Global load balancer       | Origin proxy                   | Provider's load balancer            |
|  [07]   | `fastly.cdn`, `bunny.cdn`            | Service version, pull zone | Private dictionary, zone key   | Bunny holds one key per zone        |

- Origins accept the edge's address ranges or a client certificate alone, and read visitor addresses from its header
- Responses follow origin `Cache-Control`. Releases purge by path or tag, and `private` responses are never kept
- Hosts an edge cannot serve use the environment's proxy, and plans print why

## [06]-[SIGNED_ACCESS]

- URLs hold their grant ahead of the key, `<url>/<token>/<key>`. One prefix signs a whole HLS or DASH set, and relative segments inherit it
- Tokens hold expiry, key ID, prefix and an HMAC-SHA256. Edges verify and strip them before the cache key
- Apps send a key or prefix and a lifetime to `VIDEOS_SIGN_URL` and hold no signing key. Lifetimes stop at 7 days, S3's presigned URL limit
- New keys sign beside the old one, which retires after its longest signed lifetime

## [07]-[PROTECTION]

- `limit` counts per client address, IPv6 by /64, across every machine, and answers 429 with `Retry-After`. Private addresses are exempt
- Client address counters have their own Valkey server with `volatile-ttl`, so a flood evicts no customer's limit
- `crowdsec` runs the OWASP Core Rule Set at paranoia level 1, threshold 5, and writes bans to `nftables`
- `aws.waf`, `google.cloudArmor`, `azure.waf`, `cloudflare.waf` and `fastly.waf` filter at their edge
- New rules detect during one release, then block with 403 and a request ID. `waf: { exclude: ['942100'] }` on a route drops one
- Failed firewalls and limit counters pass requests and alert. Held bans stay
- Flood protection needs an edge network. Plans say when none stands in front

## [08]-[CHANGES]

| [INDEX] | [EVENT]                 | [ENGINE]                                                                     |
| :-----: | :---------------------- | :--------------------------------------------------------------------------- |
|  [01]   | Route added             | Orders its certificate, publishes at every proxy, then writes DNS            |
|  [02]   | Ingress or edge changed | Serves on both paths, moves records, keeps the old path for twice their TTL  |
|  [03]   | DNS supplier changed    | Copies its zone, lowers TTLs, prints name servers, keeps the old zone        |
|  [04]   | Route removed           | Deletes its records, then its proxy entry after the TTL. Certificates expire |
