# [ROUTES]

Routes send requests for a hostname and path to a continuous app process or standalone container with a port. One `ingress` machine runs Traefik for the environment.

```ts
import { acme, app, backend, environment, ingress, machine, node, route, ssh } from 'zirbana';
import { cloudflare } from 'zirbana/cloudflare';

const shop = app('shop', node('./shop'), {
    processes: { web: { port: 3000 }, api: { entry: ['node', 'api.ts'], port: 4000 } },
});
const web = machine('web', ssh({ host: '203.0.113.7' }));

export default backend(
    'shop',
    shop,
    environment(
        'production',
        web,
        ingress(web, acme('ops@example.com')),
        route(shop.processes.web),
        route(shop.processes.api, { subdomain: 'api' }),
        { zone: cloudflare.zone('example.com') },
    ),
);
```

With the example host replaced and the zone delegated, `zirbana apply production` publishes `web` at `https://example.com` and `api` at `https://api.example.com`. Rust callers can operate the [proxy](../../crates/networking/reverse-proxy/README.md), [DNS](../../crates/networking/dns/README.md) and [edge](../../crates/networking/edge/README.md) separately.

## [01]-[HOSTNAMES]

Routes default to the environment's `zone` and accept a zone override. Set `subdomain` for a name below the apex. With `label: 'staging'`, the example serves `staging.example.com` and `staging-api.example.com`. Environments cannot share a hostname claim of the same visibility.

Zones with exactly one listening app process give it a public route unless a route already names that process or occupies its default hostname. If more than one process listens, declare which ones to publish. Every routed environment needs `ingress`. The definition accepts `identity` as a target and reserves its hostname, but planning refuses it because no identity provider runs there.

Public routes sharing a hostname must agree on zone and edge. They can differ by path. `/api` matches `/api` and `/api/users` and excludes `/apis`. The longest matching path wins. Traefik forwards the path with its prefix. Evaluation rejects duplicate decoded paths such as `/ab` and `/a%62`.

Routes carry HTTP and WebSockets. Traefik uses plain HTTP/1.1 upstream. Deployment offers no gRPC, raw TCP or UDP route. Set `timeout` to bound the wait for upstream response headers. Omission leaves that wait unbounded.

`visibility: 'private'` serves HTTP on port 8081 at ingress addresses in declared subnets or the [mesh](networks.md#04-private_paths). Planning refuses a private route without such an address. Configure your resolver to supply the hostname. Private routes publish neither DNS records nor TLS certificates and cannot use a tunnel.

## [02]-[CERTIFICATES]

Direct public routes serve HTTP on port 80. With `acme(...)`, Traefik redirects HTTP to HTTPS on port 443. Set `directory` to select another ACME server. Open port 80 for HTTP-01 and point the hostname at ingress. The definition accepts neither wildcard orders nor your own certificate files.

When publishing a direct HTTPS hostname, the engine looks for a current certificate and orders one if needed. Traefik handles renewal. Visitors can see a self-signed certificate until the order completes. DNS publication and ordering share a 15-minute budget per hostname. If ordering fails after a DNS change, the engine tries to restore prior recorded answers. A new record can remain when there are none to restore. Correct the reported error and rerun `apply`.

## [03]-[DNS_RECORDS]

Declare an existing zone and grant access to its records. Deployment finds the zone by domain or provider ID. [Adoption](definition.md#03-existing_objects) gives it responsibility for the zone itself. Direct routes publish `A` or `AAAA` records. With `externalZone`, write the answers yourself. `apply` waits for authoritative name servers to serve the expected change. Recursive resolvers can still hold older answers.

Set `ingress.ttl` in seconds for managed direct records at Route 53, Cloud DNS, Azure DNS and DigitalOcean. Cloudflare also accepts an automatic TTL. For explicit values it accepts 60 through 86,400 seconds, or 30 through 86,400 on Enterprise. Before the first publication, `plan` reports a missing required TTL or a value outside the limits of DNS or the zone.

Plans show public addresses from the host and supplier or SSH connection. Assigned reserved addresses take precedence within each address family. Set `ingress.addresses` to override discovery, for example behind address translation. A direct public route needs at least one address.

Records of other names and types stay. An old `AAAA` can still attract IPv6 visitors. Cloudflare proxies all addresses of one name together. Publication refuses to proxy one family when the other would stay direct. Foreign records at the same name and type or a conflicting `CNAME` can block publication even when values match. If a recorded set changed outside the engine, restore its previous value or delete it to let the engine publish it again.

DNS publication records its intended answers before sending them. After an interruption, `apply` can finish an earlier publication before changing it again. A failed confirmation can leave records in service. `state repair` can confirm a completed publication.

## [04]-[NEW_VERSIONS]

Traefik distributes requests across healthy copies with equal weights. A route has no setting for sticky sessions or traffic shares. Each new backend must first pass [startup readiness](processes.md#02-readiness). Its address depends on where it runs.

- On the ingress machine, Traefik uses the container's short ID and project network as its Docker DNS name
- On another machine, it uses a fixed TCP port on that machine's [private address](networks.md#04-private_paths)

Same-machine routes follow containers across address changes on restart. They stay with the specific copy when the internal process name starts reaching a replacement. Docker keeps a remote binding for the container's lifetime. Planning requires a private path from ingress to every remote copy. Run `apply` again if a host's private address changes.

Before publication, the engine sends an HTTP request from the proxy's network with the route hostname. It can reuse recorded health settings for unchanged backends. Each new request must receive a complete response within 2 seconds. A stalled or truncated body fails the request even after a successful status.

| [INDEX] | [PATH]                                                              | [REQUIRED_RESPONSE]                |
| :-----: | :------------------------------------------------------------------ | :--------------------------------- |
|  [01]   | All copies declare the same HTTP readiness path on the serving port | 2xx or 3xx on that path            |
|  [02]   | Otherwise, the route prefix or `/`                                  | 2xx, 3xx or 4xx except 408 and 429 |

Traefik probes the backends every five seconds without following redirects. It skips unhealthy copies until they recover. An initial 4xx on a fallback path makes that exact status the expected response for that backend. Use an explicit HTTP readiness path when success has a narrower meaning or the route streams a response.

For restart decisions, the [liveness daemon](processes.md#021-liveness) uses each copy's own probe settings.

After [host maintenance](machines.md#031-upkeep), the engine restores the recorded routes on each affected gateway and probes their backends from the proxy's network. Maintenance waits for Traefik to serve those routes and report each backend healthy. When its time ends first, it names each backend that is not ready.

Proxy publication records previous routes and new backend IDs before switching. A failed publication can return all routes of that app to the earlier version. When a public entrance changes, rollback can send traffic from the new entrance to the previous public backend. A private route with the same hostname and path stays private.

Routing alone cannot keep a standalone container serving while its replacement takes over a writable volume. [Handover](processes.md#03-handover) covers connection draining and when `keepRunning` refuses a replacement.

Unchanged proxy services retain the release ID of their last change. In [telemetry queries](observability.md#02-history), use `--route` for the exact path and `--deployment` for that release. `route.up` reports proxy configuration. Use [probes](observability.md#04-probes_and_alerts) to measure visitor access. With no other observer available, the monitor can probe from ingress itself.

Changing Traefik's ports, ACME settings or image can replace the proxy. Its volume and ports require stopping the previous proxy first. All routes through it can go down. Plans report this interruption at the ingress machine. Adding the first direct or private route or removing the last one can change those bindings.

[Previews](releases.md#061-previews) for one backend on the same machine share a Traefik proxy. Direct previews use port 80 for HTTP and 443 for HTTPS. Traefik distinguishes them by hostname, joins each preview's Docker network and loads separate route files. Keep ports and ACME settings compatible. The engine refuses to replace a proxy while other previews still use it.

## [05]-[TUNNELS]

One Cloudflare tunnel per zone carries public routes through a `cloudflared` connector beside Traefik. It uses a proxied `CNAME` and needs no public port at the origin.

```ts
route(shop.processes.web, { edge: cloudflare.tunnel({ cache: true }) })
```

Routes in that zone share the tunnel's credential and ownership settings. The tunnel and zone must belong to the same account. Cloudflare terminates visitor TLS. Its base certificate covers the zone and one label below it. For a deeper name, give the token `SSL and Certificates Read`. Deployment looks for coverage in active certificate packs and uploaded certificates. See [Cloudflare access](../../crates/networking/edge/README.md).

Deployment obtains the connector credentials before changing routes. Before publishing the name it waits for every connected replica to report the current configuration. A replica waiting to reconnect cannot confirm a route. If the wait expires, the tunnel and its connectors can still serve traffic. Run `apply` again to continue.

`cache: true` follows the app's `Cache-Control` for that hostname and leaves responses without that header uncached. Apps can read the visitor's address from `CF-Connecting-IP`. The connector sends HTTP to Traefik, so redirecting on `X-Forwarded-Proto: http` can loop.

When a route moves between a tunnel and direct ingress, both entrances serve until the prior DNS answers expire. The former record's TTL applies after a direct route. After a tunnel, the five-minute Cloudflare cache window starts once authoritative name servers give the new answers. For an IPv4-only destination, the old `AAAA` answers must also disappear. For IPv6 only, the old `A` answers must disappear.

After that window, `apply` closes the former entrance when it runs for the whole environment. An interruption or an apply for selected apps can leave both entrances open. The next whole-environment apply continues. Changes to proxy ports can still interrupt traffic.

When moving off a tunnel with ACME enabled, the engine first attempts the HTTP challenge through the tunnel. If the challenge cannot pass there, the order follows the DNS change, and visitors can see a browser warning until it succeeds.

## [06]-[MOVES_AND_REMOVAL]

Changing the `ingress` machine starts a proxy at the new location and publishes its DNS records. Keep the former machine in the definition through that apply. The engine can copy its ACME state and keep its routes serving until prior DNS answers expire. To change a hostname's zone, first remove the route and withdraw its records, then declare it in the new zone.

Removing a route withdraws it from the proxy on `apply`. Removing the last explicit route can expose an implicit one. Check the resulting hostnames in `plan`.

Review `zirbana destroy production` and add `--apply` to withdraw obsolete managed records, cache rules and unused engine-created tunnels. An unfinished DNS publication or an unread declared ingress can block withdrawal. Remove external records yourself. Adopted tunnels and zones require explicit [deletion](releases.md#07-removal).

## [07]-[NOT_BUILT]

- Track changes to private machine addresses between releases so remote backends stay reachable when the host network changes
- Use DNS challenges for wildcard, private and prepublication certificates, where HTTP-01 cannot prove the intended name
- Move a DNS zone between suppliers with both zones serving through the old delegation's TTL
- Choose per route whether to pass traffic if a request counter or filter fails. Routes differ in how much interruption they can tolerate
- Trust forwarded visitor identity from a declared edge alone so other clients cannot supply it
- Retry model calls at another supplier only before the caller receives an answer or tool call it could act on
- Reserve the maximum cost of a model call until the supplier confirms usage, as unanswered requests can still incur charges
- An `apply` that turns certificates on or off for a direct route and then fails can leave visitors with a 404 until one succeeds. After turning them on, the proxy already redirects to port 443, and the former routes answer at port 80 alone
