# [ROUTES]

Routes give processes and containers a hostname. One machine, which `ingress` names, receives the requests of an environment, and a Traefik proxy in a container there passes them on.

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

After `zirbana apply production`, `web` answers at `https://example.com` and `api` at `https://api.example.com`. Libraries for the [proxy](../../crates/networking/reverse-proxy/README.md), [DNS](../../crates/networking/dns/README.md) and [edge](../../crates/networking/edge/README.md) do the same work for a program without a project.

## [01]-[HOSTNAMES]

Hostnames are the `subdomain` of the route in front of the `zone`. Environments with `label: 'staging'` answer at `staging-api.example.com` and, without a subdomain, at `staging.example.com`. That way environments can share a zone.

If one process of the environment listens, it needs no route and answers at the zone. That ends when a route names it or takes its hostname. If more than one listens, state a route for each one the outside reaches. Environments with routes need an `ingress`, and evaluation refuses them without one.

Routes can share a hostname and differ in `path`. `/api` matches `/api` and `/api/users` but not `/apis`. Longest paths win, and the app receives the path unchanged. Paths are compared decoded, so `/ab` and `/a%62` are one path, and evaluation refuses the second route.

Routes serve HTTP, WebSockets included. Toward the app, the proxy speaks HTTP/1.1, so gRPC does not pass, nor do other TCP or UDP protocols. It waits for an answer as long as the app takes, unless the route states a `timeout`. `X-Forwarded-For` and `X-Forwarded-Proto` come from the proxy, and what a client sent in them is dropped.

`visibility: 'private'` publishes neither a DNS record nor a certificate. Such a route answers plain HTTP on port 8081 of the ingress machine, at its addresses in the subnets of a [`vpc`](networks.md#03-provider_networks) and in the [mesh](networks.md#04-private_paths). Without such an address nobody could reach it, and the plan refuses the app. Callers need the hostname in the request, so add it to your own resolver.

## [02]-[CERTIFICATES]

Without `acme(...)`, public routes speak plain HTTP on port 80. With it, the proxy orders and renews a certificate for each hostname, from Let's Encrypt or the `directory` you state, and redirects port 80 to HTTPS. Wildcard certificates and certificate files of your own are not supported.

Certificate authorities check the hostname over port 80. Orders therefore start once the DNS records lead to the ingress, and port 80 has to be open to the internet. Until the certificate arrives, visitors of a new hostname see a self-signed one and a browser warning.

DNS and certificate of a hostname have 15 minutes together. If the time ends, the app returns to its [previous version](processes.md#03-handover). Correct the cause that the error states and run `apply` again.

Every `apply` checks that a valid certificate covers each hostname and orders another one if not. Until the next one, nobody watches the renewal, so point a [probe](observability.md) at the hostname.

## [03]-[DNS_RECORDS]

Zirbana creates no zone. It finds one in your account and writes a record for each public hostname: `A` or `AAAA` with the addresses of the ingress, or `CNAME` for a tunnel. With `externalZone`, you write the records. Do it first, as `apply` waits up to 15 minutes for them and then fails.

State `ttl` of `ingress` in seconds unless the zone is at Cloudflare. Evaluation refuses a public route without it.

Without `addresses` of `ingress`, the records get every public address, IPv4 and IPv6, that the machine or its supplier reports, and the one SSH uses if it is public. State them for a machine behind address translation, as the plan refuses public routes when it sees none. `plan` prints `routes enter at` with the addresses, and shows a route whose records have to change.

- Records at other names, or of another type, are never touched. Delete an old `AAAA`, or IPv6 visitors go elsewhere
- Records of that name and type from somebody else stop `apply`, even with the right address, as does a `CNAME`. Delete them first
- If somebody changed a record of the engine, `apply` refuses it too. Restore the value, or delete the record and `apply` writes it again

## [04]-[NEW_VERSIONS]

[Handover](processes.md#03-handover) describes how requests move from old copies to new ones. If one hostname of an app fails, all its routes lead back to the previous version.

Requests are spread evenly over the copies of a process. No visitor is bound to one copy, and no share of the traffic can be set. Copies that stopped answering keep their share, and a [restarted copy](processes.md#06-restarts_and_reboots) can need an `apply`.

Proxies are replaced when their public ports, their `acme` settings or the Traefik version of the engine change. Old and new one need the same ports and files, so the old one stops first. Every route of the environment is down until the new one answers, and `plan` prints `interruption: service` for the ingress of the machine. Adding the first direct or private route or the first `acme` causes it, and so does moving the last direct route to a [tunnel](#05-tunnels).

## [05]-[TUNNELS]

Tunnels publish a route without an open port. One `cloudflared` container beside the proxy connects to Cloudflare, and visitors reach the hostname there.

```ts
route(shop.processes.web, { edge: cloudflare.tunnel({ cache: true }) })
```

- Cloudflare holds the certificate for visitors. `acme` and `addresses` of `ingress` do not apply
- Its free certificate covers the zone and one label below. `plan` refuses a deeper hostname that no certificate of the zone covers
- For a deeper hostname the token needs `SSL and Certificates Read`. Total TLS orders no certificate for a tunnel
- `cache: true` caches what `Cache-Control` of the app permits. Responses without that header are not cached
- Apps see `X-Forwarded-Proto: http`. Redirects to HTTPS on that value never end. `CF-Connecting-IP` holds the visitor's address

When a hostname changes between tunnel and direct route, both entrances serve until no resolver holds the old answer. That takes the former `ttl` after a direct route and five minutes after a tunnel. `apply` waits for it and then closes the former entrance. Visitors notice nothing, and `plan` prints `interruption: none` for the hostname.

- If `apply` is interrupted, both entrances stay open, and the next one waits for the rest of the time
- `apply` for chosen apps leaves both open. The next one for the whole environment closes the former
- With `acme`, the certificate is ordered through the tunnel before the DNS record changes
- If an access policy at Cloudflare stops that order, another follows the change, and visitors see a browser warning until it is done
- When the first direct route opens the public ports or the last one closes them, the [proxy is replaced](#04-new_versions)

## [06]-[MOVES_AND_REMOVAL]

When `ingress` names another machine, one `apply` moves all routes. The new proxy starts with the certificates of the old one, then the DNS records change. The old proxy and the containers behind it serve on until the TTL of the replaced records has passed, and `apply` waits for that.

Keep the old machine in the definition for that `apply`. Without it the engine cannot copy the certificates, and new ones can be ordered only after DNS has moved.

After you remove a route, the next `apply` takes its hostname from the proxy. The DNS record still leads to the machine until you run `zirbana destroy production --apply`, which also deletes the cache rule and an unused tunnel. It refuses the record while the ingress machine cannot be reached.

## [07]-[NOT_BUILT]

- Certificates the engine orders are proven over DNS. That works for wildcards, for private routes and before a hostname leads to the ingress
- Zones that change their supplier keep their records at both until the TTL of the old delegation has passed, as resolvers still ask there
- Request limits and web filters state per route whether requests pass or stop when the counter or filter fails. Neither is right for every route
- Forwarded headers are accepted from the tunnel or a declared edge alone, as any other client could invent its address
- Model gateways try another model only until the caller sees a part of the answer or a tool call, as it can have acted on that
- Spending limits for models reserve the highest possible charge before a call. Calls without a reply keep it until the supplier states their usage
