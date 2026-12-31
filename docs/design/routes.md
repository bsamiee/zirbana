# [ROUTES]

Routes send requests for a hostname and path to a continuous app process or standalone container with a port. The machines in `ingress` are the entrances of the environment, and Traefik runs there.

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

Routes default to the environment's `zone` and accept a zone override. Set `subdomain` for a name below the apex. With `label: 'staging'`, the example serves `staging.example.com` and `staging-api.example.com`. Only one environment can have a hostname that DNS answers. A private route in an `externalZone` has no record, so another environment can answer its hostname in public.

`subdomain: '*'` answers for every name one level below the zone, and `*.eu` for the names below `eu`. A route that names a host wins over it, also in another environment. With `label: 'staging'`, these answer at `*.staging.example.com` and `*.staging-eu.example.com`. No single address belongs to such a route, so `publicUrl` and `host` of it are refused, and so is a grant of a process that nothing else reaches.

Zones with exactly one listening app process give it a public route unless a route already names that process or occupies its default hostname. If more than one process listens, declare which ones to publish. Every routed environment needs `ingress`. The definition accepts `identity` as a target and reserves its hostname, but planning refuses it because no identity provider runs there.

Public routes sharing a hostname must agree on zone and edge. They can differ by path. `/api` matches `/api` and `/api/users` and excludes `/apis`. The longest matching path wins. Traefik forwards the path with its prefix. Evaluation rejects duplicate decoded paths such as `/ab` and `/a%62`.

Routes carry HTTP, WebSockets and gRPC. Traefik speaks HTTP/1.1 to a process, and HTTP/2 without TLS to one with [`api: grpc(...)`](definition.md#062-described_processes). Deployment offers no raw TCP or UDP route. Set `timeout` to bound the wait for upstream response headers. Omission leaves that wait unbounded.

Streams pass as the process writes them. A client that resumes one reaches it with its `Last-Event-ID` and its query, in which a `;` arrives as `%3B`.

Apps read the address and scheme of a visitor from `X-Forwarded-For` and `X-Forwarded-Proto`. Traefik sets both and drops what visitors wrote there. It also removes `Forwarded`, `CF-Connecting-IP` outside [tunnels](#05-tunnels) and every header whose name has an underscore, a dot or another special character, as many frameworks read `X_Forwarded_For` like `X-Forwarded-For`.

Behind a load balancer or CDN, state its address ranges as `trustedProxies` in `ingress`, and direct routes keep what it forwards. This also holds for Cloudflare when you set it up yourself. Without its ranges, apps see Cloudflare's address for every visitor, and a limit per visitor applies to everybody behind one of its addresses.

- `X-Forwarded-For` then ends with the address of the proxy, after that of the visitor. Let your framework trust 2 hops
- With `acme`, let the proxy connect to port 443. One that ends TLS and connects to port 80 gets status 418

`visibility: 'private'` keeps a route [inside your networks](#013-private_routes).

### [01.1]-[GATEWAYS]

Entrances can also be a `Gateway` of a declared Kubernetes cluster, named with the listener that takes the routes. Your team runs it and decides there on its addresses, its certificates and the proxies it trusts. `apply` attaches an `HTTPRoute` to it for each public hostname and path, in the namespace of the environment.

- Routes lead to the copies in the cluster of the gateway, and to those on machines while none runs there
- Routes at a gateway and at the other entrances change in [one step](#041-clusters)
- DNS records lead to the addresses in the status of the gateway, beside those of the machines
- Gateways behind a load balancer of AWS report a hostname, which becomes a `CNAME`
- DNS allows no `CNAME` beside other addresses, and none at the top of a zone unless the provider flattens it, as Cloudflare does
- Plans name and refuse both of these cases
- Give the kubeconfig of the cluster the right to read the gateway
- Without that right, `apply` stops at the hostname, unless an [`externalZone`](#03-dns_records) answers for it
- Apps get the `host` of a route there. Its `url` needs a machine among the entrances, as only the listener knows whether it serves HTTPS
- Plans refuse an absent or unready gateway, an older route of somebody else for the same hostname and path, and a route the login may not create
- Gateways that leave `ingress` keep their routes until resolvers have forgotten their addresses
- After that, the next `apply` or a [controller](releases.md#041-controllers) removes those routes
- `certificates` and `trustedProxies` hold for machines. Evaluation refuses them when every entrance is a gateway
- Gateways answer public routes. A private route or a tunnel needs a machine among the entrances
- Beside a machine, a gateway counts as another entrance, so the machine proves its hostnames [over DNS](#021-proofs)

### [01.2]-[SEVERAL_ENTRANCES]

Name more than one machine, and each of them leads to every copy of every routed process and container:

```ts
ingress([web, edge], acme('ops@example.com'))
```

- `apply` changes routes at all entrances in one step. Either each leads to the new copies, or each keeps the former ones
- State holds both sides before the first proxy changes. The next `apply` takes an interrupted step back before its own
- Entrances that cannot take new routes stop the step before it begins
- `apply` names such an entrance and says whether its computer gave no answer or its proxy does not follow
- After a call to an entrance was cut off, its proxy is asked once more. If it answers, it stays in service and all entrances keep the former version
- Nobody waits longer than 10 seconds for a proxy whose Docker is out of reach
- Machines confirmed as [lost](machines.md#07-loss) take no part
- Every entrance needs a [private path](networks.md#04-private_paths) to each machine with a copy
- New entrances open when `apply` runs for the whole environment. An apply for selected apps leaves them out while another one serves
- Entrances that leave `ingress` follow every change with the others until they close

### [01.3]-[PRIVATE_ROUTES]

```ts
route(shop.processes.admin, { subdomain: 'admin', visibility: 'private' })
```

Private routes answer over HTTPS on port 8443, at the addresses the entrances have in declared subnets or the [mesh](networks.md#04-private_paths). `url` of this one is `https://admin.example.com:8443`, and its hostname has a [certificate](#021-proofs) like any other. Port 8081 redirects to 8443. Port 443 stays with public routes, as clouds translate the public address of a machine to its private one, and a proxy sees no difference.

Planning refuses a private route without a private address. A machine that joins the mesh in the same `apply` counts, and its proxy opens the ports once it has joined. Private routes cannot use a tunnel.

- In a zone at a provider, DNS leads the hostname to the private addresses of the entrances
- Everybody can look these addresses up, and only your networks reach them
- Some resolvers leave private addresses out of public answers, so allow the zone there
- In an `externalZone`, programs of the environment [find the hostname](networks.md#04-private_paths) without a record
- For anybody else, point a hostname in an `externalZone` to those addresses yourself
- Their browsers trust its certificate once they import what `zirbana state authority production` prints
- Private routes can have the hostname and path of a public one. DNS then leads to where the public route answers
- Port 8443 still answers for such a private route, in your networks alone

## [02]-[CERTIFICATES]

Direct public routes serve HTTP on port 80. With `acme(...)`, Traefik redirects HTTP to HTTPS on port 443. Open port 80 for HTTP-01 and point the hostname at the entrance. The definition does not accept your own certificate files.

Let's Encrypt issues unless `authority` names another ACME `directory`. Some authorities issue to accounts of their own alone. For these, `externalAccount` holds the key ID and the name of the supplier secret with its MAC key. `profile` asks for one of the certificate profiles an authority offers, such as `shortlived` at Let's Encrypt.

When publishing a direct HTTPS hostname, the engine looks for a current certificate and orders one if needed. Traefik renews each certificate 30 days before it ends. With a `profile`, that is 2 days, as certificates of a profile can last only 6 days. Visitors can see a self-signed certificate until the order completes. DNS publication and ordering share a 15-minute budget per hostname. If ordering fails after a DNS change, the engine tries to restore prior recorded answers. A new record can remain when there are none to restore. Correct the reported error and rerun `apply`.

### [02.1]-[PROOFS]

Authorities issue once you prove that a hostname is yours. Each hostname has one certificate, and evaluation decides who issues it and over which proof. Traefik orders those of row 01, and the engine all others.

| [INDEX] | [ROUTES_OF_THE_HOSTNAME]                           | [CERTIFICATE]                                                    |
| :-----: | :------------------------------------------------- | :--------------------------------------------------------------- |
|  [01]   | Public, at one entrance                            | From the authority in `acme`, proven by an answer at port 80     |
|  [02]   | Public, with a wildcard or a second entrance       | From the same authority, proven by a record at `_acme-challenge` |
|  [03]   | Public, in a zone at a provider, beside a wildcard | Same as 02                                                       |
|  [04]   | Private, in a zone at a provider                   | Same as 02                                                       |
|  [05]   | Private, in an `externalZone`                      | From the environment's own authority, which its programs trust   |
|  [06]   | Public and private                                 | That of the public routes                                        |
|  [07]   | Through a [tunnel](#05-tunnels)                    | None here. Cloudflare holds one                                  |

Row 03 gives an environment one way for all hostnames in its own zones, so the first wildcard [takes the others](#023-installation) from Traefik to the engine. Hostnames in an `externalZone` stay with row 01, as a proof in DNS would ask their owner for a record.

`challenge` in `acme` replaces the choice between 01, 02 and 03. With `dns`, every public hostname is proven by a record. With `http`, none is, and private hostnames take row 05. Evaluation refuses `http` for a wildcard or beside a second entrance, and names all hostnames it cannot prove. Without `acme`, public routes answer over HTTP and private hostnames take row 05.

Records go into the zone of the hostname. For a public hostname in an `externalZone`, such as the domain of a customer, they go into the environment's zone, or into the one stated as `challenge`. The customer points `_acme-challenge` of the hostname there once. Evaluation refuses a hostname for which neither is at a provider.

Rust programs ask `Environment::certificates` for the answer per hostname.

### [02.2]-[ORDERS_OF_THE_ENGINE]

Certificates proven over DNS depend on no entrance. `apply` orders them before it publishes the hostname, so a name leads nowhere until its certificate is there. Each has a step at `route:<hostname>/certificate`. A preview has one certificate for all its hostnames, whichever of its apps an `apply` takes, as authorities limit new certificates per week.

Before the first order, `apply` registers an account at the authority with a key of its own at `ingress/certificate`, and keeps both in the state. Another `email` changes the account. Another `directory` or `externalAccount` gets a new one, and the former is closed.

`zirbana rotate production ingress/certificate --apply` gives the account a new key. Its limits and open orders stay. The state holds the new key before the authority hears of it, so when an answer is lost, the [rotation](security.md#041-rotation) stays open, nothing is ordered, and the same command ends it. An authority that does not answer before that, or takes no new keys, leaves the former key, and the report says so.

Orders go on where they stopped, also after an interruption:
1. Follow `_acme-challenge` of each name to the place of its proof
2. Place the order and publish the proofs beside the records of others
3. Let the authority look once every name server gives them, and take the certificate
4. Take the proofs back, also when the authority refused the order

Refusals end the order, and the next `apply` places a new one. An authority or name server that does not answer leaves it open. When an authority asks for a pause, nobody asks it again before that time, and an `apply` waits up to ten minutes.

For the domain of a customer, `plan` names both records its owner has to add: the hostname as a `CNAME` to one of yours, and `_acme-challenge` as a `CNAME` into your zone. Nothing is ordered before the second one leads there. That step then stays open, and the rest of the `apply` goes on.

`plan` names from when to when each certificate renews, and whether a controller does it. One with less than a third of its lifetime left is renewed by the next `apply` of the whole environment, and without one by a [controller](releases.md#041-controllers):
- It orders in short turns and installs the result at every entrance that serves
- Entrances that do not answer get it later, and the others are served meanwhile
- After a refusal it waits a 180th of the lifetime, which is half a day for one of 90 days, and reports the reason until then
- It asks the authority when to renew, as one that revokes certificates early says so there
- State holds that time and when to ask next, and `apply` goes by them too
- Stopped environments renew nothing

### [02.3]-[INSTALLATION]

Every entrance serves the certificates that the state holds. `plan` asks each running proxy which ones it serves and names the others at `machine:<name>/ingress`. That step installs them without a stop, also when an earlier `apply` ended between order and installation or the entrance was away.

Hostnames that move from Traefik to the engine, as beside a first wildcard, are served all the time:
1. Traefik keeps and renews its certificate until the engine has one for the hostname
2. Traefik then stops once for a moment, as it forgets a certificate only while stopped. `plan` shows that interruption
3. It starts with the certificates of the engine and holds none of its own for these hostnames

Once the last wildcard has left, hostnames move back in one stop as well. Traefik gets the certificate that the engine had for each of them, serves it and renews it over HTTP before it ends. A hostname that only the wildcard covered is ordered the moment that certificate leaves, and shows a self-signed one for these seconds. When the order fails, the certificate of the wildcard comes back, and the next `apply` tries again.

`destroy` lists the certificates that nothing declares any more with their names and end, takes them from the entrances and closes the account at the authority with the last of them. A preview that closes does the same. An order that has not ended is given up first, and its proofs leave DNS. Where others share its proxy, that proxy also forgets the certificates it ordered for it over HTTP, which stops it for a moment.

Certificates that nothing declares any more leave the entrances in `ingress` before their records go. One that still serves a hostname stays until the certificate that follows it is there. An entrance that leaves `ingress` keeps its certificates until it closes, as resolvers can still lead visitors to it.

## [03]-[DNS_RECORDS]

Declare an existing zone and grant access to its records. Deployment finds the zone by domain or provider ID. [Adoption](definition.md#03-existing_objects) gives it responsibility for the zone itself. Direct routes publish `A` and `AAAA` records with the addresses of every entrance that already leads the hostname to all of its apps. With `externalZone`, write the answers yourself. `apply` waits for authoritative name servers to serve the expected change. Recursive resolvers can still hold older answers.

Set `ingress.ttl` in seconds for managed direct records at Route 53, Cloud DNS, Azure DNS and DigitalOcean. Cloudflare also accepts an automatic TTL. For explicit values it accepts 60 through 86,400 seconds, or 30 through 86,400 on Enterprise. Before the first publication, `plan` reports a missing required TTL or a value outside the limits of DNS or the supplier. No request tells the plan of a Cloudflare zone, so `apply` finds out whether it accepts 30 to 59 seconds. A refusal leaves its records as they were.

Plans show public addresses from the host and supplier or SSH connection. Assigned reserved addresses take precedence within each address family. Use `entrance(web, ['203.0.113.7'])` in `ingress` to state the addresses yourself, for example behind address translation. A direct public route needs at least one address.

Records of other names and types stay. An old `AAAA` can still attract IPv6 visitors. Cloudflare proxies all addresses of one name together. Publication refuses to proxy one family when the other would stay direct. Foreign records at the same name and type or a conflicting `CNAME` can block publication even when values match. If a recorded set changed outside the engine, restore its previous value or delete it to let the engine publish it again.

Each hostname has a record in the state at `operation/route:<hostname>`, apart from the step of the deployment. It holds the answers, the ones before them and how far the change is, saved before each request to the supplier. Commands claim it for a minute at a time, so others can change the same name while the name servers catch up. After an interruption, the next command or a [controller](releases.md#041-controllers) goes on there, also when the answers changed meanwhile. `state repair` confirms answers that are written and not served everywhere yet.

Plans open each zone once and read the records of all its hostnames together. `apply` uses the same reading and asks again only for a hostname it changes. Records that somebody changed at the supplier show as [drift](releases.md) and bring no change by themselves.

### [03.1]-[OTHER_SUPPLIERS]

To move a zone to another supplier, create it there, declare it in place of the former one and keep the credentials of both:

```ts
{ zone: aws.route53('example.com') }
```

`plan` shows the new zone at every hostname in it, and `apply` begins the move:
1. All records of the zone go to the new copy, also those of others. The move waits and names every record that one of the suppliers cannot hold
2. Delegation in the parent zone changes to the servers of the new copy
3. Both copies answer until resolvers have forgotten the former delegation
4. Hostnames then belong to the new copy

For step 2, the engine changes a parent zone that the environment declares. Otherwise `apply` names the servers to enter at your registrar. During step 3, records of routes and proofs for certificates go to both copies, so apps are released, entrances change and certificates renew. An order that began before the move goes on in the new copy.

`apply` does not wait for the end. A [controller](releases.md#041-controllers) goes on with the move, and without one each further `apply` does. How far it is stands in the state at `operation/zone:<domain>`. Until it has ended, `plan` shows the hostnames of the zone as a change.

Declare the former supplier again to turn back. The move then leads the other way with the same steps, or ends at once while nobody was sent to the new copy. A third supplier is refused until the zone has arrived.

- `destroy` withdraws a hostname from both copies. The move ends with the last hostname of the zone
- Delete the zone at the former supplier once the move has ended, as the engine deletes nothing there
- Changes of hostnames fail if that zone goes before the move has ended
- Zones behind a [tunnel](#05-tunnels) first lead their routes directly. Add a tunnel to a zone that comes to Cloudflare after the move has ended
- Plans refuse to move an adopted zone. First [give it back](definition.md#03-existing_objects) with its ID as `existing`
- Adopt the new zone once the move has ended, as an adopted zone cannot turn back
- Zones declared with `externalZone` have no supplier to copy from, so their records are yours to move

## [04]-[NEW_VERSIONS]

Traefik distributes requests across healthy copies with equal weights. A route has no setting for sticky sessions or traffic shares. Each new backend must first pass [startup readiness](processes.md#02-readiness). Its address depends on where it runs.

- On the machine of the entrance itself, Traefik uses the container's short ID and project network as its Docker DNS name
- On another machine, it uses a fixed TCP port on that machine's [private address](networks.md#04-private_paths)
- In a cluster, it uses the port that the service of the version has on every node

K3s on your machines answers at that port at the private address of each member. Where a machine is entrance and member at once, its firewall opens the port for the containers on it, and closes it at every other address.

Same-machine routes follow containers across address changes on restart. They stay with the specific copy when the internal process name starts reaching a replacement. Docker keeps a remote binding for the container's lifetime. Planning requires a private path from each entrance to every remote copy. When a host gets another private address, a [controller](releases.md#041-controllers) replaces the copies there within a lease, one after another and without a release, and the routes follow. A copy that has to stop before its successor starts, such as one with a fixed port, stays until its app is released, and `controller status` names it meanwhile. Without a controller, run `apply` again.

Before publication, the engine asks each new copy from the network of every proxy, with the route hostname. It can reuse recorded health settings for unchanged backends. Each new request must receive a complete response within 2 seconds. A stalled or truncated body fails the request even after a successful status. Copies that leave are asked only where no other one answers, so a release away from a copy that is gone waits for nobody.

| [INDEX] | [PATH]                                                   | [REQUIRED_RESPONSE]                |
| :-----: | :------------------------------------------------------- | :--------------------------------- |
|  [01]   | Copy declares an HTTP readiness path on the serving port | 2xx or 3xx on that path            |
|  [02]   | Copy declares gRPC readiness on the serving port         | `SERVING` from its health service  |
|  [03]   | Otherwise, the route prefix or `/`                       | 2xx, 3xx or 4xx except 408 and 429 |

Traefik probes the backends every five seconds without following redirects. It skips unhealthy copies until they recover. A connection to a copy has 2 seconds to open. A request that cannot reach its copy goes to another one, so a copy that is gone costs no visitor an answer. With more than one copy, informational answers such as 103 stop at the proxy.

When the first answer on a fallback path is a 4xx, that exact status becomes the expected response for that backend. Use an explicit HTTP readiness path when success has a narrower meaning or the route streams a response.

For restart decisions, the [supervisor](processes.md#021-liveness) of a machine uses each copy's own probe settings.

Proxies that start without their files, as on the machine that [replaces](machines.md#07-loss) another, get the routes recorded for their entrance when they open.

Copies that have to stop before their successors start leave the routes first. While none is left, visitors get status 503.

Each version of a process brings its own hostnames and paths, and the state records them with its copies. While the former and the next version serve:
- Addresses that both have lead to each by its share. The longer `timeout` holds, so neither is cut short
- One that a single version has leads to that version at any share, and leaves with it. The certificate of such a hostname stays until then
- One that moves from one process to another stays with the first until the former version has left, and both change in the same step
- One that moves to another app or container also stays with the first
- Programs that gain such an address are released first and get it right after the other one has left it
- Visitors can meet status 404 there for about a second
- Releases that go back bring the former hostnames and paths back with the former copies

Whether a hostname leads through a [tunnel](#05-tunnels) follows the definition, as its DNS records do.

Copies that stay through a release keep their routes as they are, and proxies and metrics go on naming them by the release that first led visitors there. Proxy publication records previous routes and new backend IDs before switching. A failed publication returns all routes of that app to the earlier version at every entrance. When a public entrance changes, rollback can send traffic from the new entrance to the previous public backend. A private route with the same hostname and path stays private.

Routing alone cannot keep a standalone container serving while its replacement takes over a writable volume. [Handover](processes.md#03-handover) covers connection draining and when `keepRunning` refuses a replacement.

[Calls between machines](networks.md#04-private_paths) go through a proxy of their own on the machine of the caller. It gets the same versions, shares and checks in the same step as the entrances. When it does not run, the step goes on without it, and it gets the present copies once it is back.

Unchanged proxy services retain the release ID of their last change. In [telemetry queries](observability.md#02-history), use `--route` for the exact path and `--deployment` for that release. `route.up` reports proxy configuration. Use [probes](observability.md#04-probes_and_alerts) to measure visitor access. With no other observer available, the monitor can probe from ingress itself.

Turning certificates on or off moves visitors to another port. The new proxy gets the former routes there as soon as it runs, so they also answer when the `apply` ends before it changes a route.

Changing Traefik's ports, ACME settings, trusted proxies or image can replace the proxy. Its volume and ports require stopping the previous proxy first. All routes through it can go down. Plans report this interruption at the machine of the entrance. Entrances replace their proxies one after the other. Adding the first direct or private route or removing the last one can change those bindings. They follow every declared route, so ports stay open where an earlier version answers and `apply` finds no place for the next one. After the last direct route, ports 80 and 443 close at the end of an `apply` for the whole environment, once no version answers there any more and resolvers have forgotten its hostname.

[Previews](releases.md#061-previews) for one backend on the same machine share a Traefik proxy. Direct previews use port 80 for HTTP and 443 for HTTPS. Traefik distinguishes them by hostname, joins each preview's Docker network and loads separate route files. Keep ports and ACME settings compatible. The engine refuses to replace a proxy while other previews still use it.

### [04.1]-[CLUSTERS]

Programs in a cluster call a process by a service with its name, such as `shop--api` for `app:shop/process:api`. `apply` creates it in the namespace of the environment where a caller runs, before its first copy starts. It leads to the copies in that cluster, and to those on machines while none runs there, so a process can move without a change to its callers. It goes once the last caller has left. A program gets that address with its connection to the process.

State `service` in a rule of `place` to lead a service your team already has to the process:

```ts
place(shop.processes.api, { on: cluster, service: 'api' })
```

Only the pods that the service selects change. Once the process or the field leaves, the engine gives the service back with its former selector.

- While one version replaces another, a service leads to one of them: that with the larger share, and at the same share the one before
- Gateways divide requests as Traefik does
- Entrances on machines change first, then every cluster
- If a cluster does not follow within a minute, all of them go back to the former version. `apply` names the cluster and its reason
- After an interruption, the next `apply` or a controller takes both sides back before its own change
- Clusters that call a process on a machine reach it over a declared network. State the subnet of their nodes as `egress` of the cluster
- Plans name each pair without such a way, and a kubeconfig without the right to change `endpointslices`, which such a service needs
- Whether an entrance on a machine reaches the nodes of a cluster your team runs shows before the first change, when it asks the new copies

## [05]-[TUNNELS]

One Cloudflare tunnel per zone carries public routes through a `cloudflared` connector beside Traefik at every entrance. It uses proxied `CNAME` records and needs no public port at the origin.

```ts
route(shop.processes.web, { edge: cloudflare.tunnel({ cache: true }) })
```

Routes in that zone share the tunnel's credential and ownership settings. The tunnel and zone must belong to the same account. Cloudflare terminates visitor TLS. Its base certificate covers the zone and one label below it. For a deeper name, give the token `SSL and Certificates Read`. Deployment looks for coverage in active certificate packs and uploaded certificates. See [Cloudflare access](../../crates/networking/edge/README.md).

Every tunnel has one route, `*`, which leads all hostnames to Traefik, and Traefik answers 404 for those without a route. So the tunnel changes once, and DNS records and proxies decide what it serves.

`apply` starts the connector of each entrance that carries every route behind the tunnel, and asks it whether it runs that route and is connected. Entrances whose connector does not come up are named, and the others serve meanwhile. Run `apply` again to continue.

Rules of others in a tunnel you adopt stay. When one of them leads a hostname of yours elsewhere, a part of its paths, or a name below a wildcard of yours, `apply` names it and stops before it changes the tunnel. `destroy --delete` lists them before it removes the tunnel.

Once no hostname leads through a tunnel any more and resolvers have forgotten, its connectors end at all entrances. The engine then takes its own route out of an adopted tunnel, and `destroy` removes one it created.

`cache: true` follows the app's `Cache-Control` for that hostname and leaves responses without that header uncached. Apps read the address and scheme of a visitor from `X-Forwarded-For` and `X-Forwarded-Proto`, as on a direct route. The visitor is the last address there, and `CF-Connecting-IP` stays. On each machine, the connectors and Traefik have a Docker network of their own. Port 8082, to which the connectors lead, answers what comes from this network alone, so no app can pose as the tunnel. Daemons run on the host, which reaches every Docker network.

When a route moves between a tunnel and direct ingress, both entrances serve until the prior DNS answers expire. The former record's TTL applies after a direct route. After a tunnel, the five-minute Cloudflare cache window starts once authoritative name servers give the new answers. For an IPv4-only destination, the old `AAAA` answers must also disappear. For IPv6 only, the old `A` answers must disappear.

When the ingress moves to another machine, the former entrance leads to the same copies as the new one until those answers expire.

After that window, `apply` closes the former entrance when it runs for the whole environment. Its connectors end first, then its open connections, then its routes and the proxy. An interruption or an apply for selected apps can leave both entrances open. The next whole-environment apply continues. Changes to proxy ports can still interrupt traffic.

When moving off a tunnel with ACME enabled, the engine first attempts the HTTP challenge through the tunnel. If the challenge cannot pass there, the order follows the DNS change, and visitors can see a browser warning until it succeeds.

## [06]-[MOVES_AND_REMOVAL]

Changing the `ingress` machine starts a proxy at the new location and publishes its DNS records. Keep the former machine in the definition through that apply. The engine can copy its ACME state and keep its routes serving until prior DNS answers expire. To change a hostname's zone, first remove the route and withdraw its records, then declare it in the new zone.

Removing a route withdraws it from the proxy on `apply`. Removing the last explicit route can expose an implicit one. Check the resulting hostnames in `plan`.

Review `zirbana destroy production` and add `--apply` to withdraw obsolete managed records, cache rules and unused engine-created tunnels. Hostnames that an entrance still answers stay until `apply` has taken their routes down. When the last entrance leaves, `apply` withdraws the hostnames that lead to it and that no app answers any more. Withdrawal goes on with a publication that was interrupted. Remove external records yourself. Adopted tunnels and zones require explicit [deletion](releases.md#07-removal).

### [06.1]-[WITHDRAWAL]

Where another entrance serves, one can leave service without a visitor noticing. A [drain](machines.md#041-drain) of its machine and a [loss](machines.md#07-loss) take it out in the same way:
1. State records the withdrawal with its cause, and which copies the entrance leads to. Releases then change the routes at the other entrances
2. Hostnames that lead to its addresses get records without them. An address that another entrance shows as well stays
3. Its tunnel connectors take no new requests and finish the open ones, once another entrance carries every route behind the tunnel
4. Resolvers forget its addresses. Copies it leads to stay until then
5. Its open connections end, or the longest `keep.drain` of its apps and containers passes

For a lost machine, each tunnel gets a new token in step 3, the other entrances start their connectors anew, and the connector of the lost one is disconnected. Without the new token, a lost machine that still runs would connect to its tunnels again by itself. Adopted tunnels keep their token, as others can use it.

`zirbana machine status production` shows what a drain waits for: the answers of each name server, the time until which resolvers can hold the addresses, and the connections at the last look. A hostname that another command is changing waits for that command.

- Without another one, an entrance stays and serves on, as nothing else would answer. An update of its machine interrupts visitors
- `apply` takes out an entrance whose host answers and whose proxy does not take new routes, and goes on at the others
- Before `apply` or a repair starts a proxy that does not serve, it takes the entrance out as long as another one serves
- Hostnames lead to that entrance again once its proxy answers with all routes
- Entrances that only this computer cannot reach can still serve visitors, so `apply` changes nothing and names them

Proxies that close finish what they already answer, such as a download, also when the last route of the environment goes. Each ends once no request runs through it, or once the longest `keep.drain` of the routes that went has passed. Previews can share a proxy, which stays for the others and gives the one that leaves the same time. A proxy that another one replaces has 10 seconds, as both need the same ports. Connectors get the same time and end before the proxy, after 3 minutes at most, as `cloudflared` allows no more. A connector that another one replaces also has 3 minutes, from the moment Cloudflare counts the new one as connected. When its machine shuts down, a connector has 30 seconds, so that no machine waits for minutes.

When an entrance comes back, it does so as a whole. Its proxy gets the present certificates and routes, and route files that nobody recorded go. The other entrances change nothing for that. During a release it gets the former version as well, at the port that version listens on, so the way back stays open.

Its addresses then join the hostnames whose routes it serves, and a connector starts once it carries every route behind the tunnel. One that does not come up is tried again with each heartbeat of the leader. Connectors of tunnels that nobody declares any more, which a lost machine can still have, end there. An app whose copies do not answer holds up its own hostnames and the tunnel they share. The machine stays in its return until its entrance has all routes. Its hostnames and connectors follow while it is back in service, so nobody prepares the machine again while a name server lags. `zirbana machine status production` names what is missing. `plan` names an entrance in service that lacks some as `routes` at `machine:<name>/ingress`.

With a [controller](releases.md#041-controllers), nobody has to run a command for this. Once per heartbeat, its leader goes on with each withdrawal that began, also one of an `apply` that was cut off. It brings an entrance back once its machine is in service and its proxy answers there, gives it the routes it lacks and then its hostnames. Its leader also takes out an entrance that stops serving between deployments, as long as another one serves:
- One controller misses it once, its host answers and no proxy runs there, or none that answers for a minute
- Word of its supplier that the server is off counts as well
- Most controllers, at least 2, get no answer at its addresses for a [lease](releases.md#041-controllers). Any answer counts, also status 404 or 500

After such a silence, an entrance comes back only once a controller reaches it again, and no `apply` or repair ends that earlier. Once the last controller is removed, nobody looks any more, and the next `apply` brings it back.

One controller that reaches nothing there proves nothing about visitors, and entrances that fall silent together look like a failure of the network, so nothing leaves then. `zirbana machine status production` says why an entrance is out of service, since when and what brings it back. What a person took out stays out, and while an entrance leaves `ingress`, the next `apply` decides on the hostnames.

Its proxy opens with the addresses the machine has now. A server that is new, or that its supplier started with another address, replaces the former ones in the records, also at the only entrance. The state also holds the certificates that Traefik ordered, since the last order or `apply`. A server that replaces another starts with them, and so does a new entrance when the one that leaves `ingress` no longer answers. Their visitors see no browser warning.

## [07]-[NOT_BUILT]

- Replace a proxy beside its former one. Docker gives a port of the machine to one container at a time
- Read the scheme of a gateway for the `url` of a route
- Renew the certificate of a hostname that only a former version still has
- Choose per route whether to pass traffic if a request counter or filter fails. Routes differ in how much interruption they can tolerate
- Retry model calls at another supplier only before the caller receives an answer or tool call it could act on
- Reserve the maximum cost of a model call until the supplier confirms usage, as unanswered requests can still incur charges

With proxies replaced side by side, other ports or another ACME account would interrupt no visitor at a single entrance, and another called process no [call between machines](networks.md#04-private_paths). [Rollouts](releases.md#012-rollouts) that begin in the last third of a certificate's lifetime and take weeks can outlast it.
