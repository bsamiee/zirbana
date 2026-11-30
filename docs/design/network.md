# [NETWORK]

Private network of a backend's machines, container networks on each machine, service addresses under `internal`, the reverse proxy on every machine, routes and zones, edge forms, signed playback, fixed egress, and certificates.

## [01]-[TERMS]

Terms every subject uses in one meaning:

| [INDEX] | [TERM]          | [MEANING]                                                                  | [FIELD_WORD]              |
| :-----: | :-------------- | :------------------------------------------------------------------------- | :------------------------ |
|  [01]   | Tailnet         | Private network every machine and CI job of a backend joins                | Tailscale tailnet         |
|  [02]   | Service address | Host name under `internal` a `needs` key holds, the same under every form  | Kubernetes Service name   |
|  [03]   | Route           | Host name and path sent to one process or container port, with its edge    | Gateway API `HTTPRoute`   |
|  [04]   | Edge form       | How public traffic reaches a host: records per machine, or a vendor's edge | Cloudflare proxied record |
|  [05]   | Certificate     | Key and chain the engine orders for one host name and writes to proxies    | ACME certificate          |

## [02]-[TAILNET]

Backends with machines state their private network as one value, `network: tailscale.tailnet()`, printed as `"tailscale.tailnet"`:
- It names the tailnet its Tailscale credential owns, and the engine never creates one, since Tailscale's API creates no tailnet
- Every machine, and every CI job that reaches a machine, joins that tailnet, so a second machine adds no row
- Environments with machines in a backend with no `network` are refused at check, naming their `machines`
- Each machine runs `tailscaled` in kernel TUN mode in its baseline, since userspace mode holds no TUN device the kernel routes container packets into
- CI on a hosted runner joins by Tailscale's workload identity federation through `tailscale/github-action`, running `tailscaled` in kernel mode under CI's tag
- `tailscale/github-action` replaces the host's `tailscaled` and logs it out at the job's end, so a job on a `github.runner()` machine never runs it
- Such a job starts a `tailscaled` of its own in userspace mode, with its own socket and in-memory state, joined under CI's tag by the same federation
- It reaches machines through that `tailscaled`'s SOCKS5 proxy, so the machine's own join and container routes stay as they are
- Each person's computer joins as that person's device, and the engine drives no `tailscaled` of its own
- Operators and CI reach a machine by Tailscale SSH rules of the tailnet's policy: `accept` for CI's tag, `check` for a person
- Processes name a calling machine by Tailscale's `WhoIs` of its node

Tailscale credential and tags:
- Credential is an OAuth client a person makes with tag `tag:<backend>` and scopes `auth_keys`, `devices:core`, `policy_file`, and `federated_keys`
- Tailscale's `policy_file` scope requires `devices:posture_attributes` and `devices:core:read` beside it, so the client holds both
- Tailscale refuses an auth key whose tags the creating OAuth client neither holds nor owns, so each engine tag lists `tag:<backend>` in `tagOwners`
- Engine tags are `tag:<backend>-<environment>`, one per environment, set on each machine of it
- Tagged devices take no key expiry, so a machine's node key outlives every auth key that joined it

Join key, one per machine:
- `createKey` with `keyType` `auth`, `reusable` and `ephemeral` false, `preauthorized` true, the machine's environment tag, and `expirySeconds` of 3600
- One-off keys register one device, and a non-ephemeral device stays when its machine reboots or goes offline
- One hour covers the apply that creates the key, since the machine's join waits on the key's `Create` by an order edge
- `description` is `zirbana-` and the first 16 hex digits of the SHA-256 of the machine's address, within Tailscale's 50 characters, and is the key's mark
- Joined names cut to 50 characters can name 2 machines, where the digest names one
- Tailscale returns the key at create alone, so its `Create` seals it into the machine unit's credentials before the join reads it
- Answers lost after a create leave the operation unresolved: `listTailnetKeys` matched on `description` finds the key and never its secret
- Recovery deletes that unrecorded key and creates a new one through a plan a person approves, since its secret is gone and it registered no device
- Machines removed by plan delete their device by `deleteDevice`, and their spent key expires on its own

CI's join is a federated identity, `createKey` with `keyType` `federated`, `issuer` GitHub's OIDC issuer, `subject` the repository's workflow claim, `scopes` `auth_keys`, and CI's tag in `tags`, kept in `account`.

Each environment's container ranges are drawn from `10.192.0.0/10`, with no overlap across every backend joining the tailnet:

| [INDEX] | [RANGE]       | [SIZE]                     | [HELD]                                           |
| :-----: | :------------ | :------------------------- | :----------------------------------------------- |
|  [01]   | Machine range | `/24` per machine          | Under `'machine'`                                |
|  [02]   | Cluster range | One aligned `/18` at start | Under `'cluster'`, holding each node's pod `/24` |
|  [03]   | Service range | One `/24`                  | Under `'cluster'`                                |

- Draws skip each range the tailnet already routes, every device's `advertisedRoutes`, and each range a machine's interfaces hold
- Cluster ranges are sized at their start, since K3s refuses a node past a range fixed at start with `CIDRNotAvailable`
- Both sets stay held while a move between values of `scheduling` runs
- Each K3s node advertises its pod `/24`, the `spec.podCIDR` K3s gave its node, beside its Docker `/24` by `tailscale set --advertise-routes`
- K3s's own Tailscale integration, `--vpn-auth`, runs `tailscale up` with a key of its own, so the baseline keeps the join and no K3s flag runs one
- Machines join by `tailscale up` with `--advertise-routes` of their ranges, `--accept-routes`, `--snat-subnet-routes=false`, and `--ssh`
- Machines taking an exit node add `--exit-node-allow-lan-access`, since Tailscale else routes each local interface's range, a bridge's or `cni0`'s, to the exit node
- `--snat-subnet-routes=false` also stops Tailscale masquerading what an exit node forwards, so the network unit masquerades that itself

Tailnet policy is one native document every backend joining the tailnet shares, and each backend writes one fragment of it:
- Fragment is every `tagOwners`, `grants`, `autoApprovers`, and `ssh` entry naming the backend's tags, and the engine keeps every other entry
- Range ledger is that fragment's `autoApprovers.routes` entries, read before each draw, so the policy is the one ledger of ranges
- `getPolicyFile` reads the document and its `ETag`, and `setPolicyFile` writes the whole document back with `If-Match` on that `ETag`
- Tailscale refuses a mismatched `ETag`, so of backends drawing at once each losing write fails its plan as stale, and the next plan draws again
- `validateAndTestPolicyFile` runs on the written document before `setPolicyFile`, so a fragment failing the policy's own tests changes nothing
- Rules of a person granting an engine tag are refused at planning
- Grants name the environment's tag and its ranges in both `src` and `dst`
- Fragment belongs to `account`, which locks only when the fragment changes

## [03]-[CONTAINER_NETWORK]

Each machine holds one Docker bridge network per environment, on that machine's `/24`:

| [INDEX] | [OPTION]                                            | [VALUE]      | [EFFECT]                               |
| :-----: | :-------------------------------------------------- | :----------- | :------------------------------------- |
|  [01]   | `com.docker.network.bridge.enable_ip_masquerade`    | `false`      | Peers see a caller's container address |
|  [02]   | `com.docker.network.bridge.trusted_host_interfaces` | `tailscale0` | Tailnet routes to container addresses  |
|  [03]   | `com.docker.network.driver.mtu`                     | `1280`       | Packets fit `tailscale0`, of MTU 1280  |

Baseline unit `zirbana-network`, ordered `Before=docker.service`, writes that bridge's rules:
- `DOCKER-USER` holds a rule accepting traffic from `tailscale0` to the bridge, which opens unpublished ports to the tailnet alone
- Docker's own rules open published ports alone, so without it a peer's connection to a part times out
- Engine's own masquerade chain returns for `10.192.0.0/10` and masquerades all other traffic, so containers reach the internet
- Docker writes neither, so their order against Docker's rules holds through a daemon restart and a reboot alike
- Docker 29's nftables backend holds no `DOCKER-USER` chain, so these rules hold on its iptables backend, which the baseline keeps
- MTU 1280 is set because Tailscale clamps the MSS of TCP alone
- Docker restores containers inside its own start, before any later unit runs
- Each machine's network is a prerequisite each container's start waits on, never a unit after Docker

Containers publish no host port on a machine:
- Parts reached from another machine are reached at their container address over the tailnet
- Ports on `0.0.0.0` bypass ufw, and no part is exposed on a public address
- Each machine's proxy reaches an app process over the environment's network: by alias on its machine, by container address elsewhere
- Each container holds its own address, so Valkey servers sharing one data machine each listen on 6379
- New replicas start beside the old with no published port, so a release meets no port its predecessor holds
- Port 443 and each `{ tcp }` route's port are the only host ports a machine's containers publish, on machines with a public address serving a self-hosted host
- Holders sharing one host port on one machine are refused at planning as a duplicate of that port by each, a proxy named by its machine

## [04]-[SERVICE_ADDRESSES]

Each `needs` key keeps one identity and one property list under every form, and its values are the resolved form's:

| [INDEX] | [NAMED]       | [HOST]                          | [MACHINE_ANSWER]      | [CLUSTER_ANSWER]     | [HOSTED_FORM]      |
| :-----: | :------------ | :------------------------------ | :-------------------- | :------------------- | :----------------- |
|  [01]   | Part instance | `<instance>.part.internal`      | Its container address | Its Service's IP     | Vendor's own host  |
|  [02]   | App process   | `<process>.<app>.internal`      | Caller's proxy        | Its Service's IP     | None               |
|  [03]   | Standby       | `read.<instance>.part.internal` | Standby's container   | Standby Service's IP | Vendor's read host |

- ICANN reserves `internal` for private use, so no public name meets one of these
- Parts keep one host name across forms, since PostgreSQL's `verify-full` compares a requested host with its certificate
- Under a hosted form `HOST` is the vendor's own host, since an engine alias in front of a vendor fails that comparison
- Apps name another app's process by a `needs` key holding that process's reference, and receive `HOST`, `PORT`, and `URL`
- `PORT` is that process's `port`, where the proxy answers and routes by host
- Under `local`, `HOST` is `127.0.0.1` and `PORT` that process's own `PORT`, a drawn one where an earlier process by name declares the same
- `URL` is `http://<HOST>:<PORT>` for an HTTP port and `tcp://<HOST>:<PORT>` for a `{ tcp }` port
- Calls between apps to an HTTP port are routed by host, and to a `{ tcp }` port by that port on the caller's proxy
- `{ tcp }` ports of one number in one environment are refused as a duplicate of that port
- Changed values release each process holding them, which `plan` names

CoreDNS answers every name under `internal`:
- Under `'machine'` each machine runs CoreDNS in a container, its `hosts` plugin reading a file the engine writes and reloading it every 5 seconds
- Each `hosts` block states `ttl 5`, since the plugin answers 3600 seconds unless one is stated, and a moved name then reaches a caching client within one reload
- Instances holding standbys take a server block of zone `<instance>.part.internal` apiece, its `hosts` file written from the instance's lease alone
- Each machine's housekeeping writes its own copy, so a failover and an apply never write one file
- Its `forward` plugin sends every other name to the machine's own resolver
- Every container takes its machine's CoreDNS, search `internal`, and `ndots:1` from its first create, so no release recreates it for them
- Under `'cluster'` K3s's own CoreDNS answers them, from a `coredns-custom` ConfigMap whose `internal.server` key holds the same `hosts` block of Service IPs
- K3s's Corefile imports `/etc/coredns/custom/*.server` from that ConfigMap, so the engine edits no K3s manifest
- Every pod takes `dnsConfig` with `ndots: 1`, so a name under `internal` reaches CoreDNS without the cluster's search domains first
- CoreDNS stands over `hickory-server`: the engine keeps no resident process on a machine, so an answerer inside the engine has no host there
- Clusters run K3s's CoreDNS whatever a machine runs, so one server and one `hosts` block answer under both values of `scheduling`

Calls to another app's process pass through the caller's machine's proxy:
- Proxies route each by host over every ready replica of the caller's location, and fail over to every replica
- DNS answers balance nothing: glibc sorts answers by RFC 6724, musl keeps their order, and a tailnet peer's state says nothing of readiness
- Clients of libpq, Python's `create_connection`, and .NET try each address in turn, and a silently dropped address holds them for the kernel's SYN retries
- Each machine's proxy is its one resident checker of readiness
- Under `'cluster'` a name is a Service with `trafficDistribution: PreferSameZone` over the location label, GA since Kubernetes 1.35
- Nodes preferring their own replica would put a whole node's load on one copy, which a zone preference avoids

## [05]-[REVERSE_PROXY]

Traefik is the reverse proxy's one member:
- Instances take public traffic, end TLS, and forward each request to an app
- Under `'machine'` every machine of an environment runs one instance over every replica of each process it serves
- Environments holding no route, no process another app names, and no self-hosted object storage instance run no instance
- Each instance serves each route landing on its machine and each process another app names
- Under `'cluster'` Traefik's Kubernetes Gateway provider serves an environment as its one Gateway API implementation
- Sites are shares of an instance, as databases are shares of a server
- Machines are capacity under an instance, and no app row names the proxy
- Forward authentication, CrowdSec's bouncer, Souin, the `Failover` service, and client certificate checks are Traefik's, which no second member holds
- Traefik's member image is this product's own, Traefik's release with the sources of Souin and CrowdSec's bouncer plugin under `/plugins-local`
- Traefik's published image holds no plugin, so that image builds and publishes as PostgreSQL's member image does
- Open-source nginx holds no active health check and NGINX Gateway Fabric none of those filters, so either would refuse rows Traefik holds
- Load balancing is a setting of a member, never a row an app requests
- Static sites run as file-server containers under every member, and an app built from a folder of files is routed as any app

Traefik stands over a proxy of Zirbana's own on Pingora:
- Traefik v3.8.0 passes Gateway API v1.7's conformance profiles for HTTP, gRPC, TCP, and TLS, so one member serves both values of `scheduling`
- Pingora is a framework with no configuration format, no ACME, and no Gateway API implementation
- Building on Pingora adds a deployed program and a cluster controller of Zirbana's own
- Traefik's gaps close outside it: the engine gates each release before a replica enters any proxy, and orders every certificate

Engine configures each proxy through files it writes, never through container labels:
- Labels are fixed for a container's life, so a route changed in labels recreates its app
- Label providers see no process placed on another machine
- Traefik reads the engine's files through its file provider with no restart
- Each environment's reverse proxy fronts its object storage instance, `local` included, and sets `If-None-Match: *` on every write to a locked bucket
- Each front takes an entry point at its container port, with `sanitizePath` off and no read timeout
- Traefik's path sanitizing rewrote keys holding `//`, `/./`, or `/../`, and its 60 s read timeout ends a longer upload
- `fronts.toml` holds per front a router of every path, and above it a router of every `PUT` and `POST` that sets the header
- Each front's service is one server at its alias and port
- It is uploaded before the proxy's first start, since a provider folder absent at start is never read again
- Traefik's form is one unit ready by `{ http: ':8080/ping' }`, reading `/etc/traefik/dynamic` with no provider throttle and no release check, both on by default
- `buckets.toml` holds one router per unlocked bucket, at `/<bucket>` and under `/<bucket>/`, above both
- Routers of a front are `<front>` and `<front>_writes`, and a bucket's `<front>_bucket_<bucket>`, so no bucket's spelling names another router
- Files after a proxy's first start are staged beside their path, then moved into place by an exec of `mv -f`
- Docker's archive upload removes a file before writing it, and Traefik reloads on each event
- In place, 607 of 15,327 overwrites of an unlocked bucket failed, and none by rename

Each process is one service of a proxy over every replica, by container address:

| [INDEX] | [SETTING]       | [VALUE]                                                                                         |
| :-----: | :-------------- | :---------------------------------------------------------------------------------------------- |
|  [01]   | Active check    | Process's `keep.ready.http`, every 2 s with a 1 s timeout, where stated                         |
|  [02]   | Passive check   | Always                                                                                          |
|  [03]   | Dial timeout    | 1 s                                                                                             |
|  [04]   | Retry           | On 502 and 504, for idempotent methods                                                          |
|  [05]   | Failover        | From its location's replicas to every replica, by Traefik's `Failover` service                  |
|  [06]   | Entrypoints     | 443 and each `{ tcp }` route's port for self-hosted hosts, plain HTTP for a Tunnel's connectors |
|  [07]   | Exposure        | Container or process routed only when a route or a `needs` key names it                         |
|  [08]   | Read timeout    | Its member's own, unless a route states `timeout`                                               |
|  [09]   | Proxy health    | Ping check                                                                                      |
|  [10]   | Visitor address | TCP peer under the self-hosted edge, the form's own header from its addresses alone             |

- Traefik's defaults drop requests when one of 2 replicas crashes or freezes, and these settings drop none sent on a fresh connection
- Requests on a pooled connection to a machine lost in silence wrote their headers into the socket, and wait until their client gives up
- Retry resends a network error only before headers are written, and the member's own read timeout bounds no wait for response headers
- Bounds on that wait make each such request a 504 the retry resends, and cut every answer slower than the bound
- Checks read each process's own `ready` path, since a check on a path an app does not serve answers 503 to every request
- `plan` names each process a proxy serves that states no `ready`

Releases gate before any proxy sees a replica:
- Traefik puts every server of a new service among its healthy targets at creation and checks it first one interval later, so its check gates nothing
- Each new replica passes its `Gate`, the engine's probe of its `ready`, before the engine writes it into any proxy's file
- Engine then writes it into every proxy serving its process, and reads each proxy's API until that proxy's router lists it
- Replicas stating no `ready` wait for their container's start in place of a probe
- Engine then removes the old replica from every proxy, and stops it under its `stop` once every proxy has dropped it

Response caching is one `responseCache` value (`{ ttl }`) of a route, under RFC 9111's rules for a shared cache:
- Traefik takes Souin as a local plugin through `experimental.localPlugins`, its source inside the proxy's image, so no start fetches a plugin
- Hosted edges keep a response by its own `Cache-Control` alone, and the route's `ttl` holds at the environment's proxy behind them
- Edge TTLs overriding the origin keep `private` and `no-store` responses, so no hosted edge takes the `ttl` as one
- Caches key by host, path, query, and each request header a response's `Vary` names, and a form keying on no such header keeps no such response
- Responses stating `Cache-Control: private` or `no-store` are never kept
- Responses to a request holding `Authorization` are kept only where they state `public`, `s-maxage`, or `must-revalidate`

## [06]-[ROUTES_AND_ZONES]

`zone` is a field of an environment, and every route of that environment answers under its zone:
- `route(target, { subdomain, path, timeout, zone, ca, limit, responseCache })` names a second zone by its own `zone`
- Routes are derived for each app with exactly one process holding a port, under its environment's own `zone`
- Zones of other environments change no derivation
- Every other route is declared: a second zone, a second process with a port, or a container
- Targets are a process, a container its environment declares, or `identity` passed uncalled, never a host name as text
- One visitor decodes a target: text as a container, a map as a process, `identity` as the directory, each field's path kept
- `subdomain` is labels under its zone by the domain label rule, the zone's apex when absent
- `path` starts at `/`, an omitted `path` is the address of `/`, and a path inside one port is app code
- Routes take no health path and no access policy, since a process's `ready` holds its health path once
- Stated routes at a derived route's zone and subdomain replace it, whatever their path
- `port` of a container means what a process's does: a route to it and a `ready` probe naming no port use it
- `plan` prints each route, stated or derived, by the host it answers at, as `route <host><path>: to <target>`, in JSON under `routes`

Hosts follow one rule for users and for vendors:
- Hosts users see are routes: `route(identity, { subdomain })` names an environment's directory, `auth` where it states none
- Passkeys bind to their directory's domain, so a directory's host is a fact of each person's account that a rename breaks
- Hosts only vendors or devices read are derived: `hooks` for the relay, which every vendor sending events reads
- Devices read `mqtt` for the broker and `updates` for a self-hosted Mender
- `label` of an environment prefixes each of its names, so separate environments share one route list

| [INDEX] | [HOST]                   | [NO_LABEL]    | [UNDER_LABEL]         |
| :-----: | :----------------------- | :------------ | :-------------------- |
|  [01]   | Route at its apex        | Apex          | `<label>`             |
|  [02]   | Route with a `subdomain` | `<subdomain>` | `<label>-<subdomain>` |
|  [03]   | Directory, stated none   | `auth`        | `auth-<label>`        |
|  [04]   | Relay                    | `hooks`       | `hooks-<label>`       |
|  [05]   | MQTT broker              | `mqtt`        | `mqtt-<label>`        |
|  [06]   | Self-hosted Mender       | `updates`     | `updates-<label>`     |

Check refuses each route and zone that a reader could read more than one way:

| [INDEX] | [REFUSED]                                                                 | [AS]                           |
| :-----: | :------------------------------------------------------------------------ | :----------------------------- |
|  [01]   | Route in an environment with no `zone`, naming no zone of its own         | Unhonored, naming `routes`     |
|  [02]   | Route to a container its environment lacks, or to an undeclared process   | Unresolved                     |
|  [03]   | Route to a process of an app its environment's `apps` leaves out          | Unresolved                     |
|  [04]   | Route to a process or a container stating no `port`                       | Unhonored, by name             |
|  [05]   | Routes repeating one zone, subdomain, and path in one environment         | Duplicate of the address       |
|  [06]   | One name of a zone, after `label`, routed from separate environments      | Duplicate, by its environments |
|  [07]   | Derived routes sharing one address, or at one another environment routes  | Duplicate, as stated ones      |
|  [08]   | One name a zone holds twice: a route's, a directory's, or a relay's       | Duplicate, naming both         |
|  [09]   | One domain under separate zone values across environments, at any vendors | Duplicate of the zone, once    |
|  [10]   | Prefixed name past a label's 63 characters                                | Refused by the domain rule     |
|  [11]   | `path` or `timeout` on a route to a `{ tcp }` port                        | Unhonored, by name             |
|  [12]   | `ca` on a route to `identity`                                             | Unhonored, by name             |

- Routes stating `/` and stating no path, at one zone and subdomain, are routes of one path
- Environments routing one name are refused whatever their paths
- Duplicate zones are refused by the backend, at one vendor or across vendors
- Zones of one label pass check, and their vendor refuses each at planning, as Cloudflare refuses `zone:a.b`
- Cloudflare's grammar needs a dot and a last label of 2 to 20 characters

`zone` takes a zone at each DNS vendor the matrix holds machines or stores at, `<vendor>.zone(domain)`: Cloudflare, Route 53, Cloud DNS, Azure DNS, and DigitalOcean:

| [INDEX] | [FORM]              | [ZONE]                                | [CHANGE]                           | [RECOVERY]                      |
| :-----: | :------------------ | :------------------------------------ | :--------------------------------- | :------------------------------ |
|  [01]   | `cloudflare.zone`   | `zones-get`, `zones-post` (`full`)    | Batch, atomic                      | Records listed by name          |
|  [02]   | `aws.zone`          | `CreateHostedZone`, `CallerReference` | `ChangeResourceRecordSets`, atomic | `GetChange` of its id, `INSYNC` |
|  [03]   | `google.zone`       | `managedZones.create` by zone name    | `changes.create`, atomic           | `changes.get` of its id         |
|  [04]   | `azure.zone`        | `Zones_CreateOrUpdate` in its group   | Each set under `If-Match`          | `RecordSets_Get`, its `etag`    |
|  [05]   | `digitalocean.zone` | `domains_create`, `domains_get`       | One call per record, no batch      | `domains_list_records` by name  |

Zones:
- Each zone is found at its vendor by its domain in the credential's account, taken by `Import` where found, and created where absent
- Route 53, Cloud DNS, and Azure DNS hold 2 zones of one domain, so a zone is found again by its recorded id, and a second one is refused by name
- Zones the engine creates take their records at once, since a vendor answers a new zone at its own nameservers before any delegation
- Nameservers are an output of the zone's create, so `apply` prints those its registrar must name, and `plan` names the zone as new
- Certificates and Tunnel hosts of a new zone wait on a `Gate` until its registrar's delegation answers its records
- Removed zones are forgotten, never deleted, since a zone holds a person's records beside the engine's
- Each zone takes its vendor's own credential variable, so a zone at the vendor of the environment's machines adds no credential

Records:
- Records are kinds of the environment unit, owned in its state by address, name and type, with the values last applied, as `external-dns` owns by its registry
- Vendors holding a record mark take one as an extra: Cloudflare's `comment`, `zirbana <backend> <environment>`, and Azure DNS's record set `metadata`
- Route 53, Cloud DNS, and DigitalOcean hold no mark on a record, so state alone owns there
- Records state does not hold are a person's and are kept, and a wanted record at a name and type one holds is refused by name, its `Import` a stated act
- Plans changing or deleting over 30 percent of a zone's owned records, where it holds 10 or more, are refused naming the share, as octoDNS does
- Records a change of edge form rewrites count toward no share, since the plan prints that change as their cause
- Route 53's and Cloud DNS's deletions name the exact values last applied, so a record a person changed fails the change, which reads as drift
- Azure DNS writes each record set under `If-Match` of the `etag` read, and `If-None-Match: *` for a new one, so a person's change fails the write
- DigitalOcean takes no condition, so its writes follow a read at the same apply, and a record changed between them reads as drift at the next plan
- One change per zone and plan swaps a name's A records for its CNAME where the vendor batches, Cloudflare, Route 53, and Cloud DNS
- Azure DNS and DigitalOcean delete the A records before the CNAME's create, and `plan` states that gap of one call per name

## [07]-[EDGE]

Edge takes its form from the environment's `forms`, else the backend's, else its self-hosted form, and route rows read the same under every form.

Every edge form gives each host it serves a certificate, a removal of a dead machine from new requests, and nearest-region routing or its stated absence:

| [INDEX] | [FORM]                | [CERTIFICATE]           | [DEAD_MACHINE]                      | [NEAREST] | [REACHES]                         |
| :-----: | :-------------------- | :---------------------- | :---------------------------------- | :-------- | :-------------------------------- |
|  [01]   | Self-hosted           | Engine's, by DNS-01     | Edge check withdraws or moves an IP | None      | Public machines, else its ingress |
|  [02]   | `cloudflare.tunnel()` | Cloudflare's, one level | Connector gone                      | Closest   | Outbound connectors               |

- Hosts a form cannot serve take the self-hosted form, which `plan` prints with the fact that sent each
- Self-hosted form serves every route field the same at every vendor and plan, so no field needs a vendor's top plan
- Changes of form, of a whole environment or of one host, are a move the plan derives and shows
- Machine vendors' load balancers are no edge form: a Tunnel gives connector health and the nearest connector where the zone is Cloudflare's

Under the self-hosted form:
- Each host is an A and AAAA record per machine with a public address, at a 60 s TTL, and DNS-only under a Cloudflare zone
- Firewall opens 443 and each `{ tcp }` route's port on those machines
- Every machine with a public address runs an edge check every 10 s, an operation of housekeeping on its own timer
- Each check is a TLS handshake at 443 of each peer's public address, with the name of a host it serves, verified against the engine's certificate
- 3 failures in a row start a failover, a mutation of the environment unit under its own lock, so one checker acts and no apply writes beside it
- Failover journals each vendor call as a `Request` before it, and a later holder of the lock recovers an unresolved one as every apply does
- Housekeeping calls the zone's vendor, the machine's vendor, and the state bucket with their credentials alone
- Each apply writes those credentials from the secret store into a marked root file of mode 0600, since a machine holds no `age` identity
- Where the vendor holds a movable address, records name it, and a peer of its region holding no movable address takes it over
- Droplets take one reserved IP and Compute Engine interfaces one external IPv4, so a peer holding its own address takes no second
- With no such peer the dead machine's records leave every host in one batch call, and 3 passes in a row return them
- Hosts' last record never leaves, so a partitioned checker lowers capacity and serves no error
- Machines leaving by plan have their records withdrawn and their connections drained first
- Clients move to another address only after a failed connect or from IPv6 to IPv4, so a dead machine stalls new connections until it leaves
- That window is 30 s of detection and the record TTL, or the reassignment under a reserved IP, which `plan` states, with no nearest region
- Hosts stating `ca` bind TLS options of `RequireAndVerifyClientCert` with that CA to themselves alone, and `passTLSClientCert` hands an HTTP app the certificate
- `{ tcp }` routes are a TCP router by `HostSNI`, passing TLS through to its process where it states `ca`, else ending TLS at the proxy
- Processes behind a passed-through route receive their host's certificate, key, and CA as files their app record names
- Under `'cluster'` hosts are Gateway listeners, and `{ tcp }` routes `TLSRoute` in `Passthrough` or `Terminate`
- Gateway API binds frontend client validation per port, so hosts sharing 443 with another CA or none cannot each hold their own there
- Under `'cluster'` a host stating `ca` is so an `IngressRoute` of Traefik's Kubernetes CRD provider, beside its Gateway provider
- Its `TLSOption` of `RequireAndVerifyClientCert` with that CA binds by the host's name alone, and `passTLSClientCert` hands its app the certificate

Under `cloudflare.tunnel()`:
- Cloudflare proxies a Tunnel's CNAME only on a zone at Cloudflare, so under another zone vendor every host takes the self-hosted form, which `plan` prints
- Each host it serves is a proxied CNAME to `<tunnel>.cfargotunnel.com`, of one remotely managed tunnel per environment, its token in the secret store
- Tunnels are made by `cloudflare-tunnel-create-a-cloudflare-tunnel` with `config_src` `cloudflare`, named `<backend>-<environment>`, and found again by name with `is_deleted` false
- Its ingress is one `cloudflare-tunnel-configuration-put-configuration` of the whole configuration, which the environment unit owns alone
- Connector tokens answer every read of `cloudflare-tunnel-get-a-cloudflare-tunnel-token`, so a lost token is read again and never replaced
- Under `'machine'` a `cloudflared` container runs beside the proxy on up to 25 machines, chosen in the replica spread order and recorded
- Under `'cluster'` `cloudflared` is a Deployment of up to 25 replicas spread over the location label and hostname
- Cloudflare holds 25 active replicas per tunnel, and 1,000 tunnels per account at no charge, more at a monthly price per tunnel
- Each connector's one ingress rule is a catch-all to its proxy's plain HTTP entrypoint, the Gateway's Service under `'cluster'`
- Cloudflare forwards each request to the geographically closest connector and retries another when that connection fails
- Connectors dial out on port 7844, so a machine with no public address carries one as any other
- `cloudflared` runs with `--grace-period` of the longest `timeout` its Tunnel's routes state, its stop's `within` past it, since its default 30 s cuts a longer request
- Every such host shares Cloudflare's proxy, its failures, and its request body bound, 100 MB on Free and Pro zones, which `plan` states once per zone
- Cloudflare ends WebSockets when it restarts its servers
- Self-hosted form takes a route stating `ca`, since Cloudflare verifies a customer's own CA on its top plan alone
- Self-hosted form takes a `{ tcp }` route, since a Tunnel carries TCP only to a client running `cloudflared`
- Self-hosted form takes a name of more than one label, since Universal SSL covers apex and first-level names alone
- Self-hosted form takes a `timeout` past 125 s, since Cloudflare answers 524 there
- Self-hosted form takes a host of a self-hosted bucket's objects, since bodies stop at 100 MB and the terms reserve large files to paid products

ngrok's TCP endpoints take no chosen host or port, and Tailscale Funnel serves `ts.net` names alone, so neither serves a route at the Tunnel's parity.

Tunnel's self-hosted member is a pair of ingress machines, Pangolin's, frp's, and inlets' shape over the tailnet every machine already joins:
- Environments whose machines hold no public address derive 2 ingress machines, which the self-hosted form's records name
- Owned machines with a public address serve hosts themselves, their records leaving by the edge check as any machine's holding no movable address
- Each is a rented machine of the smallest size its vendor sells, in the region holding most of the environment's machines, and recorded
- Owned and Incus machines hold a country and no region, so for them it is the vendor's first known region in that country, else its first
- Pairs sit in separate zones of that region where its vendor holds zones, else on separate hosts by the vendor's spread placement
- Its vendor is the environment's machine vendor, else the backend's first rented machine's, else the state store's where it rents machines
- Backends reaching none of them refuse those hosts at check by name, naming `machines`, since no credential they hold rents a machine
- Each runs the baseline and Traefik as the edge, ending TLS by the engine's certificates and forwarding to the environment's proxies over the tailnet
- Routes stating `ca` verify their caller's certificate there, and `{ tcp }` routes are `HostSNI` routers on their own port, as on a public machine
- Traefik there bounds no body and waits each route's own `timeout`, so every route field holds as on the self-hosted form
- Each holds a movable address and is an egress machine, so fixed egress holds where no machine has a public address
- Each runs the edge check on the other, and a dead one's address moves to the survivor or its records leave, as for every public machine
- Machines then take the survivor as their exit node, so egress leaves by its printed address
- Pangolin and inlets run a public node private nodes dial out to, and Zirbana's machines reach theirs over the tailnet, with no second tunnel

Cache rules of a Tunnel's hosts:
- Each host takes one rule in the zone's entrypoint ruleset of phase `http_request_cache_settings`: `cache` on, edge TTL `bypass_by_default`, and browser TTL from the origin
- `bypass_by_default` keeps a response its `Cache-Control` allows and bypasses one stating none, so every path of a host takes one rule
- Its `vary` setting takes `default` action `passthrough`, since Cloudflare keys on no `Vary` header but `Accept-Encoding` where a rule sets none
- Cloudflare's entrypoint `PUT` takes no `If-Match`, so the engine never writes the whole ruleset and writes its rules one by one
- `createZoneRulesetRule`, `updateZoneRulesetRule`, and `deleteZoneRulesetRule` each change one rule, so a person's rules and another backend's stay
- Each rule's `ref` is the address of its host and its `description` the environment's mark, so a rule is found by `ref` and never by position
- `createZoneRuleset` makes the entrypoint where `getZoneEntrypointRuleset` finds none, and a refusal for an existing entrypoint reads it again
- Each rule's expression matches its own host alone, so the order of rules decides nothing
- Recovery after an ambiguous create reads the entrypoint ruleset and matches its rules on `ref`

CDN forms in front of self-hosted hosts, for a company serving on more CDNs than one:
- `bunny.cdn()` and `fastly.cdn()` in `forms` front each self-hosted host with a Bunny pull zone or a Fastly service
- Each host's name becomes a CNAME to the CDN's own host, and its machines' records move to `<label>-origin` of the same zone, `origin` at the apex
- DNS refuses a CNAME at a zone's apex, so an apex host takes Cloudflare's flattened CNAME under a Cloudflare zone
- Under every other zone vendor an apex host takes Fastly's anycast A and AAAA records, since Route 53 and Azure DNS alias their own resources alone
- Bunny holds no stable address, so an apex host under Bunny at a zone other than Cloudflare's takes the self-hosted form, which `plan` prints
- Origin names take the engine's certificate, and the CDN forwards each request's host
- Bunny pull zones change their settings by `PullZonePublic_UpdatePullZone` and their hostnames and edge rules by their own calls, found by `search` on their name
- Fastly services change under numbered versions: a change clones the active version, writes it, validates it, and activates it
- Bunny's `ZoneSecurityKey` answers every read, so no Bunny output is creation-only
- Hosts a CDN fronts keep the self-hosted form's dead-machine removal at their origin name

CloudFront serves `public` of an `aws.s3()` bucket, since S3 serves no HTTPS host of a zone's name:
- Its chain is an ACM certificate in `us-east-1` with its validation record, an origin access control, a distribution, a bucket policy, and a host record
- `Gate` waits for the distribution's `Deployed`, so the host's record names it only once every edge serves it
- Bucket policy grants `cloudfront.amazonaws.com` under `AWS:SourceArn` `s3:GetObject` alone, since `s3:ListBucket` answers a request for `/` with the bucket's listing
- S3 answers a missing object to that grant with 403, which the distribution's custom error response turns into 404, as R2 answers
- Its cache behavior takes the managed cache policy `UseOriginCacheControlHeaders`, origin request policy `CORS-S3Origin`, and response headers policy `SimpleCORS`
- `CachingOptimized` keeps an object 24 hours with no `Cache-Control` of its own and forwards no `Origin`, which would serve overwritten objects and drop CORS
- ACM's validation record stays for its certificate's life, since ACM checks it again 45 days before expiry
- CloudFront refuses an account's first distribution until a person's support case verifies the account, which `plan` names as that refusal by name
- Aliases another account holds answer `CNAMEAlreadyExists`, refused by name, and move by a `_<host>` TXT record, `_.<zone>` at the apex, and `UpdateDomainAssociation`
- Deletes run the chain backward: the distribution disabled, waited to `Deployed`, then deleted under `If-Match` of its `ETag`, the certificate once `InUseBy` is empty
- Distributions take the ownership tags and a `Comment` of the address, and recovery reads `GetResourceRequestStatus`, else `ListDistributions` by alias and `Comment`

Moving between the forms:
- To the Tunnel, connectors register first, a probe host passes, then each host's records become its CNAME in one batch call
- Leaving the Tunnel, certificates are ordered and 443 opens first, then each CNAME becomes records in one batch call
- Cloudflare commits a batch at once and propagates it record by record, so both paths serve until every authoritative server answers the new records
- Leaving paths then keep serving one hour, past twice either TTL, so no request fails and only connections open on them end

## [08]-[SIGNED_PLAYBACK]

`bucket({ public: 'signed' })` serves each object at `PUBLIC_URL` only to a URL its app signed, until the expiry the app gave, as a media pipeline hands out playback of its renditions:
- `'signed'` is a value of `public`, so a bucket is private, public, or signed, and no anonymous read voids a signature
- Apps sign through the gateway at `SIGN_URL` with `SIGN_TOKEN`, giving a key or a key prefix and a lifetime, and receive one URL under every form
- Gateway signs in the form's own scheme, so app code and its call stay one across every form, and no app holds a signing key
- Every scheme holds its grant as a path token ahead of the key, since a segment's relative URI keeps its manifest's path and drops its query
- Prefixes so sign one HLS or DASH set, its manifest and every segment, with no manifest rewritten
- Zirbana's token is `<PUBLIC_URL>/<token>/<key>`, the token holding the expiry, the key id, the prefix, and an HMAC-SHA256 over them
- Each edge checks the token and strips it before it reads the object, so the object's key and its cache key hold no token
- Lifetimes run up to 7 days, the overlap each retired key keeps, and a longer one is refused by the gateway naming it

Each form checks signatures at its own edge:

| [INDEX] | [FORM]                                          | [CHECK]                                                                 |
| :-----: | :---------------------------------------------- | :---------------------------------------------------------------------- |
|  [01]   | Self-hosted, `google.storage()`, `azure.blob()` | Proxy's `forwardAuth` to its gateway, then `stripPrefixRegex`           |
|  [02]   | `cloudflare.r2()`                               | Worker on the custom domain, reading the object through its R2 binding  |
|  [03]   | `bunny.cdn()`                                   | Pull zone token authentication with `token_path`, its `ZoneSecurityKey` |
|  [04]   | `fastly.cdn()`                                  | Snippet checking the HMAC against a private dictionary of keys by id    |
|  [05]   | `aws.s3()` and CloudFront                       | Function on viewer request, its keys in a KeyValueStore by id           |

- Self-hosted row serves `local` too, through the reverse proxy fronting its object storage instance
- Workers take routes and custom domains and bind R2 on Cloudflare's free plan, so no zone plan bounds a signed bucket
- WAF's `is_timed_hmac_valid_v0` needs a Pro zone and a TTL fixed in its rule, and URL rewrites run before WAF rules, so no form takes it
- CloudFront signs a prefix only by a cookie set, needing a shared domain and credentialed CORS, and an account holds 10 public keys
- CloudFront Functions compute HMAC-SHA256 through `crypto` and read one KeyValueStore of up to 5 MB, so a Function checks Zirbana's token there
- Keys are made by the engine, sealed into the environment unit's credentials, and written to the Worker's secrets, dictionary, or KeyValueStore

Rotation keeps every handed-out URL valid for its lifetime where the vendor holds 2 keys:
- Keys rotate as every generated credential does, by `zirbana rotate` on evidence and never by age
- New key joins beside the old, the gateway signs by it, and the old key leaves 7 days later, past every lifetime it signed
- Gateway, Worker, dictionary, and KeyValueStore each check a key by the id its token names, so each holds the old beside the new
- Bunny holds one key per zone, so a reset ends every outstanding URL, and its rotation is a replacement planned in the environment's `window`
- `plan` states for each Bunny zone that its rotation ends every outstanding URL

Mux and Cloudflare Stream sign playback by a key their customer's server holds, CloudFront by key groups, and Bunny by one zone key. Zirbana signs in the gateway, so a move between forms changes no app code, and checks each token at the form's own edge.

## [09]-[FIXED_EGRESS]

Every environment with machines sends its containers' outbound traffic from fixed addresses, with no row, and `plan` prints them for a partner's allowlist:
- Each location holds 2 movable IPv4 addresses from its first machine, whatever its machine count, and `plan` prints both
- Egress machines are 2 machines with a public address per location, chosen in the replica spread order and recorded, each holding one of them
- Locations of one such machine hold the second address unassigned for the next egress machine, so growth changes no printed address
- Movable addresses hold IPv4 at every vendor, and container networks hold IPv4 alone, so egress addresses are IPv4
- Each movable address is the one its machine's edge records name where it serves a self-hosted host
- Droplets hold one reserved IP each, which edge and egress share, and traffic leaves by a default route through that IP's anchor gateway
- AWS's Elastic IP, Azure's public IP address, and Google Cloud's static external address are their machine's own address, which traffic leaves by
- Owned machines hold no movable address kind, so their own public address is their egress address, fixed for as long as its machine
- Locations whose machines hold no public address egress by their environment's ingress machines, which hold a movable address each
- Egress machines advertise `0.0.0.0/0` and `::/0` as exit nodes, approved by the fragment's `autoApprovers.exitNode` for the environment's tag
- Fragment grants that tag `autogroup:internet` with `via` naming that same tag, so its machines leave by its own exit nodes alone
- Grants with no `via` let their source use any exit node of the tailnet, and other backends' grants name their own tags in `via`
- Every other machine of the location takes an egress machine as its exit node, its container traffic leaving the tailnet there
- Tailnet and container ranges route directly, so only internet traffic takes the exit node's hop

Baseline's network unit holds the packet rules egress needs, under both values of `scheduling`:
- Egress machines masquerade traffic arriving from `tailscale0` and leaving by their internet interface, since Tailscale's own masquerade is off
- Machines taking an exit node mark each connection arriving on their internet interface and restore that mark on its replies, ahead of routing
- Marked packets route by the main table, by a rule ahead of Tailscale's table 52, with a mark outside Tailscale's `0xff0000` mask
- Docker's NAT rewrites a container's reply source only after routing, and a vendor's 1:1 NAT keeps the public address off the machine
- Rules on the public address so match no reply, where a connection's mark returns each reply by the interface it came in on

Moves and failures keep the printed addresses:
- Each machine's housekeeping probes the state bucket's endpoint through its exit node every 10 s, beside its edge check
- 3 failures in a row move its exit node to its location's other egress machine, and the next apply returns it to its recorded one
- Probes through the exit node in use read that path itself, which no ping of an egress machine's public address reads
- Partners allowlist every printed address of a location, since its traffic leaves by either egress machine
- Movable addresses are kinds of the environment unit, assigned to a machine, so a machine's delete never deletes one
- Replaced egress machines hand their movable address to the new machine before the old one deletes, so a replacement changes no printed address
- Removed egress machines hand their movable address to the machine taking their place within one region, and `plan` prints a changed address as a change
- Placement and releases move nothing, since the address belongs to the location and never to a container
- Under `'cluster'` nodes are machines, so pods leave by the same exit nodes and addresses

Defaults and their reasons:
- Egress machines per location number 2 to survive one machine's loss, and more would grow a partner's allowlist with the machine count
- No field states egress, since a company calling a partner that allowlists addresses needs it, and `plan` prints each movable address's price
- Each container's outbound traffic away from an egress machine takes one tailnet hop to it, which `plan` states per location

Fly.io allocates a static egress address per machine, Render and Railway one set per region, and AWS a NAT gateway holding an Elastic IP. Zirbana's form takes the vendor's movable address as AWS's NAT gateway does, and routes to it over the tailnet every machine already joins, as Tailscale's exit nodes do, so machines of separate vendors share one egress.

## [10]-[CERTIFICATES]

Certificates of self-hosted hosts are the engine's, never a proxy's:
- Engine orders one certificate per name by ACME DNS-01 through `instant-acme`, holds it in its environment unit, and writes it to every proxy
- Proxies ordering their own fail: 2 Traefik instances under HTTP-01 got one certificate and one 403
- Renewal is an `Update` of the certificate with cause `Expired`, planned once the window ACME Renewal Information gives opens
- Every apply of the environment renews, and the daily `maintain-<environment>` job applies each renewal due, under the environment unit's lock
- Each run writes a renewed certificate to every proxy over each machine's SSH connection, so no machine reaches another
- Certificates are files under `'machine'` and Secrets under `'cluster'`, from one record

Let's Encrypt shapes the order's lifecycle, typed in Rust over RFC 8555's order states `pending`, `ready`, `processing`, `valid`, and `invalid`:
- It issues 5 certificates per exact set of identifiers per 7 days and 300 new orders per account per 3 hours
- Renewals ACME Renewal Information names are exempt from both limits
- It lists no orders and no certificates of an account, so nothing found later recovers a lost certificate
- Account key and each certificate's key are made by the engine and sealed into the environment unit's credentials before the call that uses them
- Account is found again by `newAccount` with `onlyReturnExisting`
- `newOrder` writes its order URL as the operation's `Receipt`, so recovery fetches that URL and downloads the certificate its order names
- Boulder answers a repeated `newOrder` for one account and set of names with its unexpired `pending` or `ready` order, so a lost order URL is replayed safely
- DNS-01 records are owned records of the host's zone at its own vendor, as lego and cert-manager write `_acme-challenge` through each of the five
- Each is written before the challenge `POST` and deleted once the order is `valid` or `invalid`
- Each record is read at every authoritative server of its zone before its challenge `POST`, as lego checks propagation
- Certificates lost with both keys and their order URL need a new order, which the 5 per 7 days limit bounds
- Engine deletes no key before its certificate is stored

Certificate profiles and lifetimes follow Let's Encrypt's own, and renewal reads each certificate's suggested window, so a shorter lifetime changes no operation.
