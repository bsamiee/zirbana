# [ROUTES]

A route gives a process or container a hostname. The machine that `ingress` names receives the requests of an environment, and a Traefik proxy in a container there passes them on.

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

After `zirbana apply production`, `web` answers at `https://example.com` and `api` at `https://api.example.com`. The [proxy](../../crates/networking/reverse-proxy/README.md), [DNS](../../crates/networking/dns/README.md) and [edge](../../crates/networking/edge/README.md) packages do the same work for a program without a project.

## [01]-[HOSTNAMES]

A hostname is the `subdomain` of the route in front of the `zone`. An environment with `label: 'staging'` answers at `staging-api.example.com` and, without a subdomain, at `staging.example.com`. That way environments can share a zone. A hostname that two environments state is refused.

- If one process of the environment listens, it needs no route and answers at the zone. That ends when a route names it or takes its hostname
- If more than one listens, state a route for each one the outside reaches. A zone without any route is then refused
- Without a `zone` nothing has a hostname. A process listens on `127.0.0.1` of its machine alone

Routes can share a hostname and differ in `path`. `/api` matches `/api` and `/api/users` but not `/apis`. The longest path wins, and the app receives the path unchanged.

Routes serve HTTP, WebSockets included. The proxy speaks HTTP/1.1 to the app, so gRPC does not pass, nor do other TCP or UDP protocols. It waits for an answer as long as the app takes, unless the route states a `timeout`. Uploads have no time limit. `X-Forwarded-For` and `X-Forwarded-Proto` come from the proxy, and what a client sent in them is dropped.

`visibility: 'private'` publishes neither a DNS record nor a certificate. The route answers plain HTTP on port 8081 of the ingress machine, at its addresses in the subnets of a [`vpc`](networks.md#03-provider_networks). Callers need the hostname in the request, so add it to your own resolver.

## [02]-[CERTIFICATES]

Without `acme(...)`, public routes speak plain HTTP on port 80. With it, the proxy orders a certificate for each hostname from Let's Encrypt, or from the `directory` you state. It also renews them and redirects port 80 to HTTPS.

The certificate authority checks the hostname over port 80. An order therefore starts once the DNS records lead to the ingress, and port 80 has to be open to the internet. Until the certificate arrives, visitors of a new hostname see a self-signed one and a browser warning.

DNS and certificate of a hostname have 15 minutes together. The engine repeats a failed order at growing distances to stay within the limits of the authority. If the time ends, the error holds the authority's reason, and the app returns to its [previous version](processes.md#03-handover). A hostname that already had records from the engine gets them back. Records of a new hostname stay. Correct the cause and run `apply` again.

Every `apply` checks that a valid certificate covers each hostname and orders another one if not. Between two applies nobody watches the renewal, so point a [probe](observability.md) at the hostname. Wildcard certificates and certificate files of your own are not supported.

## [03]-[DNS_RECORDS]

The engine creates no zone. It finds one in your account and writes a record for each public hostname: `A` or `AAAA` with the addresses of the ingress, or `CNAME` for a tunnel.

| [INDEX] | [ZONE]              | [FOUND_BY]                             | [TTL]                |
| :-----: | :------------------ | :------------------------------------- | :------------------- |
|  [01]   | `cloudflare.zone`   | Domain, and `account` if more match    | Automatic            |
|  [02]   | `digitalocean.zone` | Domain                                 | Required, 30 or more |
|  [03]   | `azure.dns`         | Domain in its resource group           | Required             |
|  [04]   | `aws.route53`       | Zone ID as `existing` or `adopt`       | Required             |
|  [05]   | `google.dns`        | Zone name or ID as `existing`, `adopt` | Required             |
|  [06]   | `externalZone`      | Its name servers                       | You write the record |

State the TTL in seconds as `ttl` of `ingress`. A missing one is noticed late, when the routes of the app already moved, and the app returns to its previous version.

State `addresses` of `ingress` unless the engine reaches the machine over SSH at its public IP address. Otherwise the record gets the address that SSH uses, also a private one. A hostname in `ssh({ host })` is refused without `addresses`.

- Records at other names are never touched, nor are other types at the same name. Delete an old `AAAA`, or IPv6 visitors and the certificate authority go elsewhere
- Records of the same name and type that somebody else wrote stop `apply`, even with the right address. So does a `CNAME` at the name. Delete them first
- If somebody changed a record of the engine, `apply` refuses it too. Restore the value, or delete the record and `apply` writes it again

Cloudflare records hold their owner in the comment, as `owning-request=<id>`. Elsewhere the engine compares a record with what it published last.

Every `apply` reads the records at the supplier and asks all name servers of the zone. A supplier or server that does not answer holds back each app with a hostname there. Resolvers of visitors can return the old record until its TTL has passed. For an `externalZone`, write the records first, as `apply` waits up to 15 minutes for them and then fails.

## [04]-[NEW_VERSIONS]

[Handover](processes.md#03-handover) describes how requests move from old copies to new ones. Routes of one app change together, and its hostnames are checked before the old copies stop. If one hostname fails, all routes of the app lead back to the previous version. Other apps are not affected.

Requests are spread evenly over the copies of a process. No visitor is bound to one copy, and no share of the traffic can be set. A copy that stopped answering keeps its share, and a [restarted copy](processes.md#06-restarts_and_reboots) can need an `apply`.

The proxy itself is replaced when its public ports, its `acme` settings or the Traefik version of the engine change. The old one stops first, as both need the same ports and files. Every route of the environment is down until the new one answers, and `plan` does not show that. The first public route and the first `acme` cause it.

## [05]-[TUNNELS]

A tunnel publishes a route without an open port. A `cloudflared` container beside the proxy connects to Cloudflare, and visitors reach the hostname there.

```ts
route(shop.processes.web, { edge: cloudflare.tunnel({ cache: true }) })
```

- The route has to be public and its zone at Cloudflare. All tunnel routes of a zone share one tunnel
- Cloudflare holds the certificate for visitors. `acme` and `addresses` of `ingress` do not apply
- `cache: true` lets Cloudflare cache what `Cache-Control` of the app permits. Responses without that header are not cached
- Apps see `X-Forwarded-Proto: http`. A redirect to HTTPS on that value never ends. The visitor's address is in `CF-Connecting-IP`

Changing a hostname between tunnel and direct route interrupts it. The former entrance closes in the same `apply`, and visitors whose resolver holds the old answer get no response until its TTL has passed. Lower `ttl` in an earlier `apply` and wait for the old one to pass.

## [06]-[MOVES_AND_REMOVAL]

When `ingress` names another machine, one `apply` moves all routes. The new proxy starts with the certificates of the old one and takes the routes, then the DNS records change. The old proxy and the containers behind it serve on until the TTL of the replaced records has passed, and `apply` waits for that. Then the old proxy goes with its certificates.

Keep the old machine in the definition for that `apply`. Without it the engine cannot copy the certificates, and new ones can be ordered only after DNS has moved.

Removal takes two steps:
1. Remove the route and run `apply`. The proxy stops answering the hostname. After the last route of the environment, it goes with its certificates
2. Run `zirbana destroy production --apply`. It deletes the DNS record, the cache rule and an unused tunnel, and waits until all name servers agree

Until then the record still leads to the machine. `destroy` refuses a record while the proxy serves its hostname, and also while the ingress machine cannot be reached. An adopted zone stays unless you name it with `--delete`, and goes only when it is empty and its parent no longer delegates to it.

## [07]-[NOT_BUILT]

- Certificates the engine orders are proven over DNS. That works for wildcards, for private routes and before a hostname leads to the ingress
- Zones that change their supplier serve the same records at both until the TTL of the old delegation has passed, as resolvers still ask the old servers
- Request limits and web filters state per route whether requests pass or stop when the counter or filter fails. Neither is right for every route
- Forwarded headers are accepted from the tunnel or a declared edge alone, as any other client could invent its address
- Model gateways try another model only until the caller sees a part of the answer or a tool call, as it can have acted on that
- A spending limit for models reserves the highest possible charge before a call. Calls without a reply keep it until the supplier states their usage
- Signed grants for playback cover a path prefix, so that one grant plays a manifest and its segments. They are checked before the cache answers
