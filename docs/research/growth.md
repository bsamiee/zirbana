# [GROWTH]

Facts behind one model of an environment under which a company's backend grows from one machine to several, to a K3s cluster, to a vendor's hosted form, and to a second region by environment rows alone (`BRIEF.md` decision [70]), third round. It rebuilds the second draft against its second round (`behind/second-round-growth.md`, `overturn`), the growth faults of the whole definition's second round (`behind/second-round-shape-whole.md`), `behind/product.md` F9, F10, and F12, and the forms `shape-whole.md` settled on 2026-11-25 (`network` and `forms` on the backend, `place` as the one placement word, derived moves, Tailscale), and it uses that file's company, Tally, so the two files state one definition. Specs, research, and code were read at `BASE` `1dd4670` on 2026-11-25, with `behind/second-round-shape-whole.md` read uncommitted that day. Sources were read at a release each: Kubernetes v1.37.2, Traefik v3.8.0, Uncloud `0d0abc4`, K3s's documents at `main`, Tailscale's API description (`api.tailscale.com/api/v2`), PostgreSQL 19's documents, and the Upstash, Aiven, Cloudflare R2, and Neon pages that day. One trial ran on this Mac's Docker (29.5.2, 4 CPUs, 6 GB): two `docker:29.10.1-dind` machines named `zirbana-trial-design-growth-2-*`, removed with their volumes and the image after, script and logs under `<scratchpad>/agents/design-growth-2/trial/`. Earlier rounds' measurements cite their round. Rows of section 06 use `[new-N]`, and this file decides nothing.

## [01]-[TOPIC]

Companies built from nothing start on one machine and, within two years, add machines, a cluster, a hosted database, and for 7 of the 10 companies of `coverage.md` section 01 a second region or cells. Each step today makes a consumer write into rows that did not change in meaning (`coverage.md` section 05). The form below removes each: the environment is capacity and a few choices, the engine places what no `place` row constrains and records each placement, every `needs` key keeps one identity and one property list while its values follow the resolved form, every machine runs the proxy that balances both routes and calls between apps, a move of stored data is derived from the diff and carried out by a method per pair of forms that verifies before it cuts over, and a residency boundary follows the machines' jurisdiction into every store, backup, and restore. What no rule derives stays a person's: machines and their size and region, a hosted form, a `place` row, and which tenant an environment serves.

## [02]-[WHAT_A_CONSUMER_WRITES]

Tally's app files (`shape-whole.md` section 02.1) stay byte for byte at every size. Its `backend.ts` with no money, one machine:

```typescript
export default backend('tally', {
    network: tailscale.tailnet(),
    forms: [cloudflare.r2(), resend.mail()],
    apps: [web, api],
    environments: [
        environment('production', {
            zone: cloudflare.zone('tally.example'),
            machines: [machine('one', <vendor>.server({ size: '<plan>', region: '<region>' }))],
            routes: [route(web.processes.web), route(api.processes.web, { subdomain: 'api' }), route(identity, { subdomain: 'auth' })],
        }),
    ],
});
```

Each step is a diff of that environment, applied alone:

| [INDEX] | [STEP]               | [LINES]                                                                                                                          |
| :-----: | :------------------- | :------------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | Three machines       | `machines: ['one', 'two', 'three'].map(box)`, `place(api.processes.web, { replicas: 3 })`                                        |
|  [02]   | One store at Neon    | `place(postgres, { on: neon.postgres() })`, moving `main` alone                                                                  |
|  [03]   | Every store at Neon  | `forms: [neon.postgres()]`, moving `main`, `identity`, and `relay`                                                               |
|  [04]   | A cluster            | `scheduling: 'cluster'`                                                                                                          |
|  [05]   | Reach in two regions | `machine('us', <vendor>.server({ size: '<plan>', region: '<us-region>' }))`, `cloudflare.zone('tally.example', { proxy: true })` |
|  [06]   | Residency            | `environment('production-us', { zone, label: 'us', machines: [usOne] })`, tenant routing open (section 05 row [03])              |

Grown production at fifty people, the growth rows of `shape-whole.md` section 02.2 with its `access` and `alerts` aside and its zone proxied: three machines in one location, a cluster, PostgreSQL and observation at vendors:

```typescript
const box = (name: string) => machine(name, <vendor>.server({ size: '<plan>', region: '<region>' }));

export const zone = cloudflare.zone('tally.example', { proxy: true });

export const production = environment('production', {
    zone,
    routes,
    machines: ['one', 'two', 'three'].map(box),
    scheduling: 'cluster',
    forms: [neon.postgres(), grafana.cloud()],
    place: [
        place(api.processes.web, { replicas: 3 }),
        place(api.processes.work, { replicas: 2 }),
    ],
});
```

What no size writes that `SHAPE.md` at `BASE` requires:
- No `on` of an environment, and no `servers` or `registry`: placement, servers, and images are derived and recorded (sections 03.1, 03.5)
- No new account row: `network`, stated with the first machine, joins every later machine and CI
- No `replicas` in an app row: a count is a value of the environment that runs it, so `local` and staging keep one
- No `moves` row: the plan derives the move from the changed form and shows each phase (section 03.7)
- No edit of `api.processes.web` under `web`'s `needs`: `HOST` names the process's service on every form (section 03.3)

What app code reads stays one list of properties per key: `URL`, `HOST`, `PORT`, `TLS`, and `READ_URL` of a database hold the resolved form's values, a moved or hosted instance releases each process holding a changed value, and no property is added or removed.

What this topic costs, from prices read on 2026-11-24 and memory measured on this Mac:

| [INDEX] | [SIZE]         | [MONTHLY]                                                 | [MEMORY_ADDED_PER_MACHINE]                                 | [SIGN_UPS] |
| :-----: | :------------- | :-------------------------------------------------------- | :--------------------------------------------------------- | :--------- |
|  [01]   | One machine    | Tailscale $0 on Personal, the vendor's smallest 4 GB plan | Traefik 27.8 MiB, CoreDNS 10.8 MiB, `tailscaled` 9.4 MiB   | Tailscale  |
|  [02]   | Three machines | Two more of that plan                                     | Same per machine                                           | None       |
|  [03]   | `main` at Neon | Launch, 0.25 CU always on, about $19.35 and storage       | PostgreSQL `main` leaves the machine                       | Neon       |
|  [04]   | Cluster        | None added                                                | K3s server 568.8 MiB, agent 139.8 MiB, without its Traefik | None       |
|  [05]   | Two regions    | That plan in a US region, Tunnel free to 1,000 tunnels    | `cloudflared` beside each proxy, unmeasured                | None       |

- Rows [01] and [02] come from `shape-whole.md` section 04.2's run with `tailscaled` logged out; row [04] from the second draft's K3s v1.37.2 run, not repeated here
- K3s servers need 2 cores and 2 GB (`k3s-io/docs`), so a 4 GB plan holds a server and Tally's day one with about 2.5 GB left
- Neon Free suspends a compute at 100 CU-hours, which a polling core reaches near day 17 (0.25 CU for 730 hours is 182.5 CU-hours), so the company with no money stays self-hosted
- Tailscale Standard is $8 per user a month, and the owner's ruling of 2026-11-24 counts Personal as the full plan

## [03]-[WHAT_THE_ENGINE_DOES]

### [03.1]-[PLACEMENT]

Placement filters machines by capacity, then orders them, under both scheduling values:
- Capacity is a machine's allocatable: its plan's memory, CPUs, and GPUs (read from the vendor's server types, or from an owned machine at its first apply) less the measured baseline
- Each thing counts what it states: a process's `memory`, `cpus`, and `gpus`, a member's own limits; a thing stating none counts zero, as Kubernetes counts a pod with no request
- Stateful instance stays on its volume's machine; a new one takes the machine with most free allocatable memory, then the first by name
- Process replicas stay where they run; a new one takes the machine with fewest replicas of that process, then fewest in all, then the first by name
- Lowered count removes replicas from the machine holding most of that process, then the last by name, and a removed machine's replicas take the new-replica order
- Placement is recorded at the apply that makes it and read back as a value, so an engine release that changes the order moves nothing running (`shape-whole.md` 05.3 row [07])
- `place` row's `on` is a hard constraint: a machine, a list of machines, or a hosted form value (section 03.6)

Under `'cluster'` the engine writes the same intent where the scheduler would read a weaker one:

| [INDEX] | [INTENT]               | [KUBERNETES_FORM]                                                                                                             |
| :-----: | :--------------------- | :---------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | Stated resources       | `resources.requests`, and `limits.memory` equal to the request                                                                |
|  [02]   | Spread                 | `topologySpreadConstraints` of `maxSkew: 1`, `DoNotSchedule`, `nodeTaintsPolicy: Honor`, over hostname and the location label |
|  [03]   | Stateful machine       | Node selector on the engine's node label of the recorded machine                                                              |
|  [04]   | Which replica leaves   | `controller.kubernetes.io/pod-deletion-cost` from the lowered-count order                                                     |
|  [05]   | What the scheduler did | Each pod's node read back and recorded as the placement                                                                       |

- `nodeTaintsPolicy` unset counts a lost node as a domain holding none, so under `DoNotSchedule` an evicted replica stays pending until the node returns (`pkg/apis/core/types.go:7449` at v1.37.2, second-round fault [04])
- `NodeResourcesFit` reads allocatable and requests, and the default spread constraints are soft with skews of 3 and 5, so neither alone gives the Docker order (second round F8)
- Every scheduler peer pins state to its volume: Uncloud's `VolumesConstraint`, Nomad host volumes, K3s `local-path` node affinity
- Swarm filters by resources, then orders by tasks of the service and tasks in all, and Uncloud prefers machines already running a replica, with no shuffle, since a plan is compared

### [03.2]-[PRIVATE_NETWORK]

Machines of every environment join `network`'s tailnet in kernel TUN mode with tag `tag:<backend>-<environment>`, `--advertise-routes` of their container range, `--accept-routes`, and `--snat-subnet-routes=false`; CI joins by workload identity federation and the deploying computer in userspace mode, both dialing through its SOCKS5 listener:
- Ranges are `/24`s drawn from `10.192.0.0/10`, 16,384 of them, skipping each range the tailnet already routes (`advertisedRoutes` of every device) and each a machine's own interfaces hold
- Under `'cluster'` the environment takes one aligned `/18` cluster range at its start, 64 nodes of a `/24` each, and a service `/24` from the same pool, since a range fixed at start refuses a node past it (`CIDRNotAvailable`); during a move between scheduling values both sets stay allocated, and each node advertises the union of its Docker `/24` and its pod `/24` through K3s's `PostStartupCommand`, since K3s's Tailscale backend replaces a node's advertised list (`pkg/agent/flannel/setup.go:46` at v1.37.2+k3s1)
- Each allocation is written into the tailnet policy as that environment's `autoApprovers.routes` entry, so the policy is the one ledger every backend joining the tailnet reads
- Engine reads the policy with its `ETag` and writes it by `POST /tailnet/{tailnet}/acl` with `If-Match`, so of two backends allocating at once one write fails and reads again (Tailscale API description, 2026-11-25)
- Engine changes only `tagOwners`, `grants`, `autoApprovers`, and `ssh` entries naming its own tags, keeps every other entry, and refuses at plan a person's rule that grants its tags
- `tailscale_acl` of the Terraform provider does not enter, since it owns the whole policy file (`terraform-provider-tailscale@v0.30.0:docs/resources/acl.md`), which two backends cannot each own
- Grants name the environment's tag and its ranges in both `src` and `dst`; Tailscale SSH rules give CI's tag `accept` and a person `check`; `WhoIs` of a node is a process's machine identity (`behind/product.md` F12)

Each machine's Docker network for the environment holds every rule a packet between machines needs before Docker restores a container at boot:
- Bridge takes `com.docker.network.bridge.enable_ip_masquerade=false`, `com.docker.network.bridge.trusted_host_interfaces=tailscale0`, and `com.docker.network.driver.mtu=1280`, each kept by Docker with the network and applied at its own start
- Baseline unit `zirbana-network`, ordered `Before=docker.service`, writes a `DOCKER-USER` accept from `tailscale0` to the bridge and a masquerade chain of the engine's own that returns for `10.192.0.0/10` and masquerades the rest
- Docker never writes `DOCKER-USER` or that chain, so their order against Docker's rules holds through a daemon restart and a reboot alike
- MTU 1280 is set because Tailscale clamps the MSS of TCP alone (`util/linuxfw/iptables_runner.go:335-346` at v1.104.7)

Trial of 2026-11-25, two Docker 29.10.1 machines routing each other's container `/24`, the outer interface `eth0` standing for `tailscale0`, and a `restart: always` `traefik/whoami` on the second:

| [INDEX] | [CASE]                                             | [RESULT]                                                                        |
| :-----: | :------------------------------------------------- | :------------------------------------------------------------------------------ |
|  [01]   | Network options and both rules                     | Unpublished port reached, `RemoteAddr` the caller's container address           |
|  [02]   | After a restart of the machine's network namespace | Rules rewritten before `dockerd`, Docker kept them, the container reached again |
|  [03]   | Network options without the `DOCKER-USER` accept   | Timed out: `trusted_host_interfaces` alone opens no filter                      |
|  [04]   | Egress from a container through the engine's chain | Left the machine and reached the outer gateway                                  |

- Row [02] reached the container about 10 s after Docker reported it running; a namespace restart gives the machine a new MAC, so the peer's stale neighbor entry is the likely cause, which a reboot that keeps its NIC does not have
- Second draft's after-Docker unit failed its own reboot case, and Docker restores containers inside its own start (`moby@docker-v29.10.1:daemon/daemon.go#L545-L649`), so a rule must exist before `dockerd` or in a network option

Under `'cluster'`, K3s takes `--node-ip` and `--flannel-iface` on the tailnet address and `tailscale0`, as its `--vpn-auth` integration sets them (`pkg/executor/embed/embed.go:100-131` at v1.37.2+k3s1).

### [03.3]-[ADDRESSES]

Each `needs` key keeps one identity and one property list under every form; its values are the resolved form's:

| [INDEX] | [TARGET]               | [MACHINES]                                                                      | [CLUSTER]                                          | [HOSTED]           |
| :-----: | :--------------------- | :------------------------------------------------------------------------------ | :------------------------------------------------- | :----------------- |
|  [01]   | Part instance          | `HOST` `<instance>.part.internal`, each machine's CoreDNS answering its address | Service of that name                               | Vendor's host      |
|  [02]   | Another app's process  | `HOST` `<process>.<app>.internal`, CoreDNS answering the machine's proxy        | Service with `trafficDistribution: PreferSameZone` | No hosted process  |
|  [03]   | Standby of an instance | `READ_URL`'s host `read.<instance>.part.internal`, the standby's address        | Service selecting the standby                      | Vendor's read host |

- Every container takes `--dns` of its machine's CoreDNS, search `internal`, and `ndots:1` from its first create, since DNS settings are fixed at create and a later machine would otherwise recreate every container
- Calls between apps pass through the caller's machine's proxy, which routes by host over every ready replica of its location with the checks of section 03.4 and fails over to every replica, since preferring a machine's own replica sends that machine's whole load to one copy (Kubernetes `types.go:5236-5241` at v1.37.2 warns the same of `PreferSameNode`)
- DNS order balances nothing: glibc sorts answers by RFC 6724 and musl does not, and a peer offline on the tailnet says nothing of a service's readiness (second round F9)
- Uncloud answers names with healthy containers alone, from a store its daemon on each machine keeps (`internal/machine/dns/resolver.go:104`); the engine holds no resident agent on a machine (`DESIGN.md` section 13), and the proxy is the resident health checker each machine already runs
- Under a hosted form `HOST` is the vendor's host, since PostgreSQL's `verify-full` compares the requested host with the server certificate, so an engine alias in front of a vendor fails it
- Changed value (a move, a hosted form, a TLS mode) releases each process holding it, and `plan` names each
- Calls between apps are HTTP (HTTP/1.1, h2c, and websockets), since every process another app names or a route reaches serves HTTP; a raw TCP process is `coverage.md` row [57]'s gap
- Identity comes with the address at machine grain: a node key binds each tailnet address to one machine, and process identity (mTLS) is `coverage.md` row [49]

### [03.4]-[ROUTES_AND_EDGE]

Every machine of an environment runs the reverse proxy, which serves each route landing there and each process another app names:
- Each process is one service listing every replica by container address: the process's `keep.ready.http` as an active check every 2 s with a 1 s timeout where it states one, a passive check always, a 1 s dial timeout, retry on 502 and 504 for idempotent methods
- Each machine's service balances over its location's replicas and fails over to all, through Traefik's `Failover` service (`pkg/config/dynamic/http_config.go:221` at v3.8.0)
- Active check on a path a process does not serve answered 503 to every request in a Traefik v3.8.0 trial, where the same service with no check passed the app's own 404 (second-round trial B), so no check path is guessed, and `plan` names each process with no `ready`
- Release adds the new replica to every proxy, waits for its check to pass on each (for its container's start where it states no `ready`), then removes the old one and lets its requests finish, so no DNS TTL enters a release
- Response header timeouts cut long polls and uploads, so a timeout is a value of a route (`route(target, { timeout })`) and never of every service
- Second draft measured over two replicas, 400 requests at 20 a second: Traefik's defaults failed 160 to 163 for about 25 s, these settings 0 on a crash or a freeze and 5 on a lost machine

A hostname takes one edge form for every replica behind it, chosen by the zone's form:

| [INDEX] | [FORM]                  | [RECORDS]                                          | [CERTIFICATE]                                      | [FAILOVER]                               |
| :-----: | :---------------------- | :------------------------------------------------- | :------------------------------------------------- | :--------------------------------------- |
|  [01]   | DNS only, the default   | A and AAAA per machine with a public address       | One per name by DNS-01, ordered once by the engine | The client's own; no location preference |
|  [02]   | Zone with `proxy: true` | One CNAME per hostname to the environment's Tunnel | Cloudflare's edge; none at the origin              | Nearest connector, then others           |

- Machines without a public address serve through the proxies that have one, over the tailnet, so a private machine adds no edge form; under row [01] an environment with no public machine is refused naming `proxy: true` of its zone, and a zone whose vendor holds no proxy form refuses `proxy`
- Tunnel CNAMEs cannot share their name with address records (Cloudflare DNS documentation, second round F10), so the form is the hostname's, never a machine's
- Under row [02] ports 80 and 443 close at the machine vendor's firewall, and a connector beside each proxy dials out
- Proxied address record retries another origin with no health state, and a Tunnel gives health of connectors and the nearest one for free, so the proxied record leaves and decision [530] with it
- Under row [01] the engine orders each name once, holds it in the store, writes it to every proxy, and renews on schedule: two Traefik instances under HTTP-01 got one certificate and one 403 in the second draft's Pebble run, and Let's Encrypt allows 5 per exact set of names a week
- Open row [165] closes with no trial: no record the engine writes is proxied in front of an origin that holds its own certificate
- Proxy health, application health, and reachability from outside are three readings: the proxy's checks, the outside probe of `observation.md` [new-9], and the Tunnel's connector state

### [03.5]-[CLUSTER]

What `scheduling: 'cluster'` derives:

| [INDEX] | [WAS_WRITTEN]               | [K3S_V1_37_2_FORM]                                                                                                               |
| :-----: | :-------------------------- | :------------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | `servers`                   | Machines of the location holding most machines: three where it holds three or more, else one, kept by name                       |
|  [02]   | Control plane recovery      | `--etcd-s3` snapshots to the backup bucket on schedule, the server token in the secret store, `--cluster-reset` restore          |
|  [03]   | `registry`                  | `--embedded-registry`, archives written to `agent/images/` of up to two nodes, every kept release's archive in the backup bucket |
|  [04]   | A process                   | Deployment, or StatefulSet with a volume, since a process restarts whenever it exits                                             |
|  [05]   | Container, `always`, stable | Same as row [04]                                                                                                                 |
|  [06]   | Any other container         | Pod with no controller, its `restartPolicy` from `keep.restart`, its record kept by the engine                                   |
|  [07]   | Expiry and renewal          | `tend` on every node deletes a Pod past its deadline, renewal reading bytes from any address but the node's                      |
|  [08]   | `attempts`                  | `tend` deletes a Pod whose `restartCount` reached it                                                                             |
|  [09]   | `stop.signal`               | `lifecycle.stopSignal` and `os.name: linux` on every Pod, `ContainerStopSignals` on at the API server and every node             |
|  [10]   | Daemon no row places        | Unit on every node, including nodes that join later                                                                              |

- K3s's documents state that embedded etcd servers "should be in the same location" (`docs/networking/distributed-multicloud.md:12`), and the second draft's worked cluster put two machines in one location and one in another while it asked for three servers (second round F5)
- Every cluster starts with `--cluster-init`, since K3s converts SQLite to etcd only by such a restart, and membership changes one member at a time while quorum holds; a one-server cluster that loses its server restores from the newest snapshot, which needs the original token (`docs/datastore/backup-restore.md:8-10`)
- Three servers in one location are no regional recovery, which a second environment gives (section 03.8)
- Job can start its program twice with one completion and `restartPolicy: Never`, retries six times by default, and its TTL deletes the record reconciliation reads (second round F6), so no lifetime or restart value becomes a Job
- Pods take `activeDeadlineSeconds` once and can then only lower it (`pkg/apis/core/validation/validation.go:5884-5896` at v1.37.2), so it cannot carry a renewed deadline, and the same deadline file and sweep as under Docker carry it
- Kubelet probes reach a Pod from its node's address, so counting bytes from every other address keeps the meaning of activity in `DESIGN.md:1061-1065` under both values, and `nf_conntrack_acct` turns on in the node baseline
- `attempts` under a cluster can overshoot by the restarts kubelet makes within one sweep interval, where Docker's `on-failure:<n>` stops exactly
- `ctr images import` at runtime writes no `containerd.io/distribution.source` label, so the embedded mirror serves an archive the engine wrote into `agent/images/` and not a runtime import (`k3s-io/spegel@v0.7.2-k3s1:pkg/oci/containerd.go:144-160`)

### [03.6]-[HOSTED]

Each hosted form serves one category and holds that category's contract, or the category has no hosted form:

| [INDEX] | [CATEGORY]     | [FORM]             | [HOLDS]                                                                                                            | [FREE]                  |
| :-----: | :------------- | :----------------- | :----------------------------------------------------------------------------------------------------------------- | :---------------------- |
|  [01]   | Relational     | `neon.postgres()`  | 19.0 since 2026-11-19, roles by SQL, a pooler as `POOL_URL`, logical replication both ways, a project per instance | 100 projects, 1 GB each |
|  [02]   | Queue          | Its app's database | The work schema as plain SQL with no extension or `pg_partman` (`work-model.md` [new-7])                           | As row [01]             |
|  [03]   | Cache          | `aiven.cache()`    | Valkey with `valkey_maxmemory_policy` `allkeys-lru` and `valkey_persistence` `off`, decision [263]'s settings      | One service             |
|  [04]   | Object storage | `cloudflare.r2()`  | A bucket per request under the environment's jurisdiction                                                          | 10 GB                   |
|  [05]   | Kept KV        | None               | Refused by name: no vendor read holds append-only, never-evicting writes                                           | None                    |
|  [06]   | Stream         | None               | Refused by name, as row [05], against decision [264]'s `appendfsync everysec`                                      | None                    |

- Upstash replicates asynchronously from a leader per key, reads from any replica, repairs a partition by last writer wins, and gives only eventual consistency, with read-your-writes on one connection (`upstash.com/docs/redis/features/consistency`), so a lock or a lease can be lost
- Aiven for Valkey writes RDB snapshots at most every 10 minutes and no append-only file (`aiven.io/docs/products/valkey/reference/advanced-params`), so a restart loses up to 10 minutes of kept keys
- Builder names one category, so `upstash.redis()` serving three leaves (decisions [164] and [169], second round F2)
- Each PostgreSQL instance is a Neon project of its own, so `main`, `identity`, and `relay` keep the restore boundaries they had on a machine, and a database restore at Neon takes its whole branch (`work-model.md` section 04)
- Option a form lacks is refused by name, naming the form and the vendors that hold it, and a held `major` the vendor does not serve is refused as a conflict of fact

`place(thing, { on })` takes a hosted form value as it takes a machine, so one instance moves while the environment's `forms` keeps every other instance of its category where it was:
- `place(postgres, { on: neon.postgres() })` puts `main` at Neon and leaves `identity` and `relay` on their machines
- `forms: [neon.postgres()]` puts every PostgreSQL instance of the environment at Neon
- Form value outside its thing's category is refused at check
- Two are one rule of `BRIEF.md` section 04: a choice at its highest level, and one row placing a thing elsewhere (`behind/second-round-shape-whole.md` section 04)

### [03.7]-[MOVES]

A changed machine or form of a stateful instance is a move the plan derives from the diff and shows, carried out over the applies after the merge by one method per pair:

| [INDEX] | [PAIR]                                           | [METHOD]                                                                                  | [REFUSED_WHERE]                                                                                                                       |
| :-----: | :----------------------------------------------- | :---------------------------------------------------------------------------------------- | :------------------------------------------------------------------------------------------------------------------------------------ |
|  [01]   | PostgreSQL, machine to machine, one major        | Physical standby by `pg_basebackup` and streaming, promoted at cutover                    | Never: it copies large objects, sequences, and structure                                                                              |
|  [02]   | PostgreSQL to or from a vendor, or across majors | Logical replication `FOR ALL TABLES, ALL SEQUENCES`, `REFRESH SEQUENCES` at cutover       | The source holds a large object, an unlogged table, or a table with no replica identity, each named, or the release changes structure |
|  [03]   | Valkey, machine to machine                       | `REPLICAOF`, `FAILOVER`, the name repointed, then `CLIENT KILL TYPE normal` on the source | Never                                                                                                                                 |
|  [04]   | Object storage                                   | A copy, then a final pass with each app key's writes revoked                              | Never                                                                                                                                 |
|  [05]   | Cache                                            | None: a cache holds nothing kept                                                          | Never                                                                                                                                 |

Every move takes the same phases, each recorded in the store with source and target apart from later definition changes:
1. Create the target and apply its structure, then start the method
2. Verify the initial copy: every table of the source's catalog, unlogged ones included, at `r` in `pg_subscription_rel`, equal replication offsets, equal object lists
3. Fence the source at the server: PgBouncer `PAUSE` for pooled connections, `NOLOGIN` with termination for direct ones, a revoked write key
4. Start each process whose values change against the target's roles held `NOLOGIN` before the fence, then verify the final copy and open those roles, so writes wait for the verification and each client's reconnect alone
5. Resume from the recorded phase after an interruption; a diff reverting an unfinished move is refused, and reverting a finished one is a new move
6. Keep the source retired with its volume and backups until `zirbana delete <instance>` after the target's first tried restore

- PostgreSQL 19 replicates no DDL and no incremental sequence changes, and `REFRESH SEQUENCES` needs a 19 publisher (`postgresql.org/docs/19/logical-replication-restrictions.html`), so a vendor target on an older major takes sequences by `setval` inside the fence
- A publication `FOR ALL TABLES` makes `UPDATE` and `DELETE` fail on a table with no replica identity, and an unlogged table copies none of its rows while no check of `pg_subscription_rel` sees it (second-round trial A on 19.0)
- Neon's logical replication cannot be turned off once on and its first enabling restarts every compute, dropping connections, and Neon removes a slot idle about 40 hours, so a move out of Neon starts with a dropped-connection restart and one interrupted past that starts again at step 1
- Large objects never replicate logically, so row [02] refuses a source holding one, and zero lag proves nothing of a copy until step 2 (second round F1)
- Sippy can return an object deleted at the source and keeps not every metadata field (Cloudflare's Sippy page), so row [04] copies and never reads through
- Second draft's Valkey trial got `READONLY` 25 times of 25 on one held connection after `FAILOVER`, so writes failed rather than landed, and killing the source's clients ends it
- Second draft measured row [02] holding writes 0.82 s under 200 transactions a second behind an overridable read-only setting, which the server fence of step 3 replaces; the outage of step 4 and rows [01] and [04] are unmeasured
- Once the target takes writes the source is no rollback target, so step 6 keeps it for recovery alone
- Moves between scheduling values are the same moves: a StatefulSet's volume is a new target on a node

### [03.8]-[REGIONS_AND_RESIDENCY]

A machine's location is its vendor value's region, and its jurisdiction is the provider file's mapping of that region (a Helsinki region to the EU):
- One environment over locations, for reach: placement spreads replicas over locations before machines, each proxy balances over its location's replicas, stateful instances keep one primary, and a proxied zone's Tunnel sends each request to its nearest connector
- Cluster servers sit in one location, and agents anywhere on the tailnet
- Environment whose machines share one jurisdiction holds every store, backup bucket, hosted form, mail region, and tried restore in it: R2 buckets under that jurisdiction, never a location hint, and Neon and Resend in a region inside it
- Vendor that guarantees no jurisdiction there is refused by name, and an environment spanning jurisdictions derives none, which its plan states
- Tried restore runs on an expiring machine of the environment's own machine vendor in its location, sized from the backup, never on a production machine; an environment of owned machines alone restores on its owned machine with most room, which section 03.10 lists as shared; since a GitHub-hosted runner has 14 GB of disk and sits outside the jurisdiction
- Residency for a tenant is a second environment with its own machines, stores, and data; which environment serves a tenant is section 05 row [03]

- An expiring restore machine needs a vendor billed by the hour whose destroy stops billing; a vendor billed by the prepaid month, Hostinger among those `machine-vendors-mechanism.md` sections 03 and 09 read, restores on the environment's machine with most room as owned machines do, listed as shared
- R2 calls location hints "a best effort and not a guarantee" and states that jurisdictional restrictions "guarantee objects in a bucket are stored within a specific jurisdiction" (`developers.cloudflare.com/r2/reference/data-location/`)
- Buckets under a jurisdiction have their own S3 endpoint, so `ENDPOINT` changes value and the property list holds
- Backblaze fixes a region per account (second round F4), so B2 is a form for an environment of its account's region alone, and never the state store's, since the store's lock by conditional write fails on B2 (phase 07 trial 04, commit `e32c13d`)
- No store spans regions with two writers: PostgreSQL and Valkey replicate asynchronously to standbys, and SeaweedFS's active-active `filer.sync` states no rule for two writes to one path

### [03.9]-[JOINS]

Each pair that must agree, and the one statement the engine makes it agree from:

| [INDEX] | [JOIN]                                                                                | [STATED_BY]                           |
| :-----: | :------------------------------------------------------------------------------------ | :------------------------------------ |
|  [01]   | Machine's node, tag, range, policy entries, and every other backend's allocations     | The machine row and `network`         |
|  [02]   | Docker network options, the boot unit's rules, and `tailscale0`                       | The machine row                       |
|  [03]   | `HOST` of each key with an instance's name, a process's proxy route, or a vendor host | The `needs` key and the resolved form |
|  [04]   | Each replica's address with every proxy's service on every machine                    | `place` and the processes             |
|  [05]   | Hostname with its records or its Tunnel CNAME, and its certificate                    | The route and the zone's form         |
|  [06]   | Cluster servers, etcd members, snapshots, token, and node labels                      | `scheduling` and the machine rows     |
|  [07]   | Image digest with node archives, the backup bucket's archive, and every pod           | The app's source and kept releases    |
|  [08]   | Hosted form with its project, roles, work schema, and connection values               | `forms` or a `place` row's `on`       |
|  [09]   | Move's source and target, method, fence, verification, and released processes         | The diff                              |
|  [10]   | Environment's jurisdiction with every bucket, hosted region, and restore machine      | Its machines' regions                 |

Derived facts the engine persists:

| [INDEX] | [FACT]                         | [OWNER]                             | [WRITTEN]                           | [CHANGED_BY]                                             |
| :-----: | :----------------------------- | :---------------------------------- | :---------------------------------- | :------------------------------------------------------- |
|  [01]   | Placement of every copy        | Store's record per environment      | Apply that places it                | A `place` row, a removed machine, a lowered count        |
|  [02]   | Container and cluster ranges   | Tailnet policy, and the store       | Machine's creation, cluster's start | Nothing; a removed range is released by its policy entry |
|  [03]   | Cluster servers                | Store's record                      | First apply under `'cluster'`       | A lost server, a fall below three machines               |
|  [04]   | etcd snapshots, server token   | Backup bucket, secret store         | K3s's schedule, the first server    | Retention, a restore                                     |
|  [05]   | Move and its phase             | Store's record                      | Apply after the merge               | Each later apply, until the source retires               |
|  [06]   | Jurisdiction of an environment | Store's record                      | First apply with machines           | A machine in another jurisdiction, which plan shows      |
|  [07]   | State locator                  | Repository variable `ZIRBANA_STATE` | First apply                         | A state-store move's last phase                          |

### [03.10]-[SHARING]

Where two requests share a server, a limit, or a failure, against `queue-model.md` section 05:
- Each machine's CoreDNS and proxy serve every container there, and either's failure stops lookups or calls there, one failure domain per machine as Docker's own DNS is
- Every app's databases on `main` share disk, WAL, and one restore point, on a machine and at Neon alike, and the plan lists each request sharing an instance with what it shares; independent recovery is a second instance by `serves` (second round F7)
- Move of `main` moves every database on it, so a database that must move alone sits on an instance of its own first
- Tailnet policy is shared by every backend joining it, and the `If-Match` write bounds each to its own entries
- Tried restore on an owned machine shares its disk and memory with production for the restore's length
- K3s servers hold every workload's control plane, and losing quorum stops scheduling everywhere while running pods continue

### [03.11]-[COMPANIES]

Ten companies of `coverage.md` section 01 held against this form:

| [INDEX] | [COMPANY]          | [SERVED_BY]                                                         | [NOT_SERVED]                                                             |
| :-----: | :----------------- | :------------------------------------------------------------------ | :----------------------------------------------------------------------- |
|  [01]   | Marketplace        | Machine rows, `place` counts, standbys through `READ_URL`           | Websocket drain, a mesh                                                  |
|  [02]   | Tenant SaaS        | A second environment per jurisdiction                               | Workspace-to-environment routing on one domain                           |
|  [03]   | AI product         | `gpus` and `memory` filtering placement, a GPU machine row          | Reciprocal process references (`behind/second-round-shape-whole.md` F11) |
|  [04]   | Ledger             | An environment per cell, server fences on moves                     | Fixed egress, mTLS to partners                                           |
|  [05]   | Device fleet       | An environment per country, a cluster each                          | MQTT and TCP routes                                                      |
|  [06]   | Media pipeline     | `place` pools with `on`, `gpus` per process                         | Spot capacity                                                            |
|  [07]   | Analytics product  | `scheduling`, a cluster                                             | ClickHouse hosted form, a hosted stream                                  |
|  [08]   | Mobile backend     | `place(postgres, { on: neon.postgres() })`, a move back, owned rows | Shards per user                                                          |
|  [09]   | Shop               | `place` counts, one environment over locations                      | Automatic failover of a primary                                          |
|  [10]   | Developer platform | Owned machine rows, an environment per region                       | Cells inside a region beyond environments                                |

The central assumption is that where data lives follows from where an environment's machines are. The tenant SaaS breaks it: Tally signs a US enterprise customer whose workspace must stay in the US while its sign-in and domain stay one.
- `production-us` with machines in a US region takes the US jurisdiction for its stores, backups, restores, and Neon region, so the data boundary holds by derivation
- Its routes need their own names, since one hostname routed from two environments is refused (decision [161]), so the customer's users meet a second domain
- Which environment holds which workspace is a fact of the company's own product, a table no machine, region, or environment name derives
- Its directory is production's under `of`, which gives up residency of sign-in data, and the plan states it
- The cell is refused today by `integrations.md` [new-6], since `api`'s `stripe.events` would run on production's live Stripe account, and its mail sends from production's Resend region until `shape-whole.md` 05.3 rows [05] and [11] close
- So the form serves the data boundary and refuses one-domain routing until the cells question closes (section 05 row [03])

## [04]-[MEMBERS_AND_VENDORS]

| [INDEX] | [CONCERN]          | [MEMBER_OR_VENDOR] | [RELEASE]                   | [LICENSE]           | [MEASURED_HERE]                                         |
| :-----: | :----------------- | :----------------- | :-------------------------- | :------------------ | :------------------------------------------------------ |
|  [01]   | Private network    | Tailscale          | v1.104.7, 2026-11-12        | BSD-3-Clause client | `tailscaled` 9.4 MiB logged out (`shape-whole.md` 04.2) |
|  [02]   | Names              | CoreDNS            | v1.15.0, 2026-10-21         | Apache-2.0          | 10.8 MiB (`shape-whole.md` 04.2)                        |
|  [03]   | Proxy              | Traefik            | v3.8.0, 2026-11-23          | MIT                 | 27.8 MiB (`shape-whole.md` 04.2)                        |
|  [04]   | Edge               | cloudflared        | 2026.11.2, 2026-11-23       | Apache-2.0          | Not run                                                 |
|  [05]   | Cluster            | K3s                | v1.37.2+k3s1, 2026-11-03    | Apache-2.0          | Server 568.8 MiB, agent 139.8 MiB (second draft)        |
|  [06]   | Machine network    | Docker Engine      | 29.10.1                     | Apache-2.0          | Trial of section 03.2                                   |
|  [07]   | Relational, hosted | Neon               | PostgreSQL 19.0, 2026-11-19 | Service             | None                                                    |
|  [08]   | Cache, hosted      | Aiven for Valkey   | Valkey 9.1                  | Service             | None                                                    |
|  [09]   | Object copy        | rclone             | v1.76.0, 2026-11-06         | MIT                 | Not run                                                 |

- Tailscale Personal is $0 for 6 users and 50 tagged resources and Standard $8 per user a month; Neon Launch is $0.106 per CU-hour and $0.35 per GB-month
- cert-manager leaves the cluster baseline: under row [01] of section 03.4's edge table the engine orders every certificate itself, and under row [02] none exists at the origin
- Machine vendors' load balancers are no edge form here: a Tunnel gives health and the nearest connector free where the zone is Cloudflare's, and a zone elsewhere takes DNS only (section 05 row [06])

## [05]-[QUESTIONS]

Each line of `coverage.md` section 05, and what answers it:

| [INDEX] | [LINE]                                      | [ANSWER]                                                       |
| :-----: | :------------------------------------------ | :------------------------------------------------------------- |
|  [01]   | `on` required with several machines         | Derived placement, section 03.1; `place` the one constraint    |
|  [02]   | `network` required across machines          | Stated with the first machine on the backend                   |
|  [03]   | Routed process refused on two machines      | Proxy on every machine over every replica, section 03.4        |
|  [04]   | Each record points at one machine's proxy   | One edge form per hostname, section 03.4                       |
|  [05]   | Move when an instance's machine changes     | Derived move by method per pair, section 03.7                  |
|  [06]   | Second stream instance                      | Gone: `kv()` has its own instance                              |
|  [07]   | Cluster refuses an environment's `on`       | `on` of an environment leaves                                  |
|  [08]   | `servers` required                          | Derived, section 03.5 row [01]                                 |
|  [09]   | `registry` required                         | Embedded registry over kept archives, row [03]                 |
|  [10]   | `ephemeral` and `expiring` rewritten        | Pods with the engine's record and sweep, rows [06] and [07]    |
|  [11]   | Daemon `on` required                        | Every node, row [10]                                           |
|  [12]   | `keep` values rewritten                     | Every value served, `stop.signal` by its gate, row [09]        |
|  [13]   | `on` and `place` turn into node constraints | One meaning under both values, section 03.1                    |
|  [14]   | Hosted relational, cache, queue refused     | `neon.postgres()`, `aiven.cache()`, the work schema on Neon    |
|  [15]   | Hosted `kv()` and stream refused            | Still refused, by vendor fact, section 03.6 rows [05] and [06] |
|  [16]   | Request fields a hosted form cannot honor   | Refused naming the form and the vendors that hold it           |
|  [17]   | `keep` of an instance that turns hosted     | `keep` of an instance leaves (`shape-whole.md` [new-17])       |
|  [18]   | `forms` per category with two vendors       | Stands, and `place` moves one instance alone                   |
|  [19]   | `host.docker.internal` under `local` alone  | Outside this topic: `local` runs apps through `exec`           |
|  [20]   | Another app's address as a setting          | A `needs` key holding the process, section 03.3                |

Questions that stay open, each with the run or choice that closes it:

| [INDEX] | [QUESTION]                                                                                  | [CLOSED_BY]                                                                          |
| :-----: | :------------------------------------------------------------------------------------------ | :----------------------------------------------------------------------------------- |
|  [01]   | Whether the policy write keeps a person's HuJSON comments                                   | One `POST /acl` of a HuJSON policy with comments on a throwaway tailnet, read back   |
|  [02]   | Whether a physical standby cutover holds writes under a second at 200 transactions a second | `pg_basebackup`, streaming, `PAUSE`, promote, `RESUME` on two machines under pgbench |
|  [03]   | How an environment learns which tenant it serves, for one domain over cells                 | A drafted `needs` and route form across environments, `shape-whole.md` 05.3 row [05] |
|  [04]   | Whether K3s v1.37.2's containerd honors a Pod's `stopSignal` with the alpha gate on         | A Pod with `lifecycle.stopSignal: SIGINT` on a K3s node with the gate on             |
|  [05]   | Whether `PreferSameZone` reads K3s's location label as its zone                             | One Service on a two-location K3s cluster, its endpoint slices' hints read           |
|  [06]   | Whether a zone off Cloudflare needs a health-based edge                                     | A company of the ten whose zone sits elsewhere; none read today                      |
|  [07]   | Whether Redis Cloud or MemoryDB holds the kept KV contract                                  | Each one's durability page, then one lock under a forced failover                    |
|  [08]   | Whether Aiven's free plan gives a Valkey service beside a PostgreSQL one                    | Aiven's plan page, then one free service made                                        |
|  [09]   | Whether `tailscale0` in a network option and `DOCKER-USER` behave as `eth0` did             | Section 03.2's trial on two joined machines with a reboot                            |

Drafted text for open row [194] of `STANDARD.md` section 08, which the second rounds overturned as closed:

> Growth keeps app rows and app code across machines, a cluster, hosted forms, and regions where each of these holds, as `research/growth.md` drafts it: placement that enforces stated capacity and records what it chose, ranges allocated across every backend of a tailnet, connection values that follow the form behind one property list, a move per pair of forms that verifies before cutover and resumes, refusing a source it cannot carry whole (large objects, unlogged tables, tables with no replica identity), hosted forms that hold their category's contract, release images kept apart from the cluster, lifetimes kept by the engine's record under a cluster, and a jurisdiction that follows the machines into stores, backups, and restores; it leaves with those rows accepted, and one-domain routing over cells stays with `shape-whole.md` 05.3 row [05]

## [06]-[DRAFTED_ROWS]

Rows in the form of `DESIGN.md` section 16, for the directing session:

> | [new-1] | Where no `place` row constrains it, the engine places each thing of an environment on a machine whose allocatable memory, CPUs, and GPUs (its plan's, or an owned machine's read at its first apply, less the measured baseline) hold what the thing states, a thing stating none counting zero; a stateful instance stays on its volume's machine and a new one takes the machine with most free memory, then the first by name; process replicas stay where they run, a new one takes the machine with fewest of that process, then fewest in all, then the first by name, and a lowered count leaves the machine holding most, then the last by name; each placement is recorded at the apply that makes it and read back as a value; under `'cluster'` the engine writes those requests, `topologySpreadConstraints` of `maxSkew: 1`, `DoNotSchedule`, and `nodeTaintsPolicy: Honor` over hostname and its location label, a node selector for a stateful instance's recorded machine, and `controller.kubernetes.io/pod-deletion-cost` from the lowered-count order, and records each pod's node; replaces decision [163] and the environment half of [159], amending [527] and `research/shape-whole.md` [new-4] | `NodeResourcesFit` reads allocatable and requests and the default spread constraints are soft with skews of 3 and 5 (`behind/second-round-growth.md` F8), every scheduler peer pins state to its volume (Uncloud `constraint.go:35-45`, Nomad `feasible.go:313-322`, K3s `local-path`), Swarm filters by resources then orders by tasks (`filter.go:32-382`, `scheduler.go:708-734`), and an unset `nodeTaintsPolicy` counts a lost node as a domain, holding an evicted replica pending (`pkg/apis/core/types.go:7449` at v1.37.2) (growth research, third round, and its second round, 2026-11-25) |

> | [new-2] | Every container range an environment needs, a `/24` per machine and under `'cluster'` one aligned `/18` cluster range at its start and a service `/24`, both sets held while a move between scheduling values runs and each node advertising the union of its Docker and pod `/24`s through K3s's `PostStartupCommand`, is drawn from `10.192.0.0/10`, skipping each range the tailnet routes or a machine's interfaces hold, and recorded as the environment's `autoApprovers.routes` entry in the tailnet policy, written by `POST /tailnet/{tailnet}/acl` with `If-Match` on the read `ETag`; the engine changes only `tagOwners`, `grants`, `autoApprovers`, and `ssh` entries naming its tags `tag:<backend>-<environment>`, keeps every other entry, and refuses at plan a person's rule granting its tags; `tailscale_acl` does not enter; amends `research/shape-whole.md` [new-2] and decision [190] | `tailscale_acl` owns the whole policy file and a fixed `10.210.0.0/16` holds 256 ranges for every backend of a tailnet (`behind/second-round-growth.md` F3), and the policy API returns an `ETag` and refuses a mismatched `If-Match` (Tailscale API description, 2026-11-25), so the policy serves as the one ledger every backend reads; K3s's Tailscale backend replaces a node's advertised list (`pkg/agent/flannel/setup.go:46` at v1.37.2+k3s1) and a range fixed at start refuses a node past it |

> | [new-3] | Each machine's environment network is a Docker bridge on its `/24` with `com.docker.network.bridge.enable_ip_masquerade=false`, `com.docker.network.bridge.trusted_host_interfaces=tailscale0`, and `com.docker.network.driver.mtu=1280`, and the baseline unit `zirbana-network`, ordered `Before=docker.service`, writes a `DOCKER-USER` accept from `tailscale0` to that bridge and a masquerade chain of the engine's own that returns for `10.192.0.0/10` and masquerades the rest; replaces the after-Docker unit and the masquerade `RETURN` of this file's second draft, amending decision [258] | Two Docker 29.10.1 machines reached an unpublished port with the caller's own address, again after a namespace restart with the rules written before `dockerd`, and timed out without the `DOCKER-USER` accept (growth trial, 2026-11-25); Docker restores containers inside its own start (`moby@docker-v29.10.1:daemon/daemon.go#L545-L649`) |

> | [new-4] | Each `needs` key keeps one identity and one property list under every form, and its values are the resolved form's: a part instance's `HOST` is `<instance>.part.internal`, answered by each machine's CoreDNS with its address, a Service under `'cluster'`, and the vendor's own host under a hosted form; another app's process is `<process>.<app>.internal`, answered on each machine with that machine's proxy, which routes it by host over every ready replica of its location and fails over to all, and under `'cluster'` a Service with `trafficDistribution: PreferSameZone` over the location label; every container takes its machine's CoreDNS, search `internal`, and `ndots:1` from its first create; a changed value releases each process holding it, which `plan` names; calls between apps are HTTP; amends decisions [528] and [533] and `research/shape-whole.md` [new-15], replacing this file's second-draft [new-5] | glibc sorts answers by RFC 6724, a tailnet peer's state says nothing of readiness, PostgreSQL's `verify-full` compares the requested host with the certificate (`behind/second-round-growth.md` F9, `behind/second-round-shape-whole.md` F6), and Uncloud answers healthy containers from a resident store (`internal/machine/dns/resolver.go:104`), where the engine's one resident checker on a machine is its proxy; a machine preferring its own replica takes its whole load on one copy (`types.go:5236-5241` at v1.37.2), and `PreferSameZone` is GA since 1.35 (`pkg/features/kube_features.go:2015-2018`) |

> | [new-5] | Every machine of an environment runs the reverse proxy, which serves each route landing there and each process another app names, each process one service of every replica by container address, with its `keep.ready.http` as an active check of 2 s and 1 s where it states one, a passive check always, a 1 s dial timeout, retry on 502 and 504 for idempotent methods, and a `Failover` from its location's replicas to all; a release adds the new replica, waits for its check to pass on every proxy, or for its container's start where it states no `ready`, then removes and drains the old; `plan` names each process with no `ready`; replaces decision [40]'s second half, [529], and `BRIEF.md` decision [13]'s "on each machine a route lands on" | Two replicas under 400 requests failed 160 to 163 at Traefik's defaults and 0 on a crash or a freeze with those settings (growth trial, 2026-11-24), Traefik v3.8.0 holds a `Failover` service with its own health check (`pkg/config/dynamic/http_config.go:221`), and a check on a path the app does not serve answered 503 to every request (second-round trial, 2026-11-25) |

> | [new-6] | A route's hostname takes one edge form for every replica behind it, a value of its zone: by default, an A and AAAA record per machine with a public address and one certificate per name by ACME DNS-01 that the engine orders once, holds in the store, writes to every proxy, and renews on schedule, an environment with no public machine refused naming the zone's `proxy`; under `cloudflare.zone(name, { proxy: true })`, one Cloudflare Tunnel per environment with a connector beside each proxy, a CNAME per hostname and no address record at that name, no origin certificate, and ports 80 and 443 closed at the machine vendor's firewall; a machine with no public address serves through the proxies that have one; replaces decision [530], row [02] of the presets of `DESIGN.md` section 06.3, `research/shape-whole.md` section 02.7 row [08]'s `cloudflare.proxy()` in `forms`, and this file's second-draft [new-7] and [new-8], and closes open row [165] | A Tunnel CNAME cannot share its name with address records (`behind/second-round-growth.md` F10), a proxied record retries with no health state where a Tunnel sends to the nearest connector free to 1,000 tunnels, two Traefik instances under HTTP-01 got one certificate and one 403, and Let's Encrypt allows 5 per exact set a week (growth trials, 2026-11-24) |

> | [new-7] | Under `'cluster'` every cluster starts on embedded etcd with `--cluster-init`, its servers the machines of the location holding most of its machines, three where that location holds three or more, else one, kept by name and changed one member at a time while quorum holds; K3s snapshots etcd to the environment's backup bucket by `--etcd-s3`, the server token sits in the secret store, and a lost quorum restores by `--cluster-reset --cluster-reset-restore-path`; `servers` leaves; replaces decision [165] and amends [158] | K3s states embedded etcd servers "should be in the same location" (`docs/networking/distributed-multicloud.md:12`), a snapshot restores only with its original token (`docs/datastore/backup-restore.md:8-10`), and the second draft's three servers sat in two locations (`behind/second-round-growth.md` F5) |

> | [new-8] | Under `'cluster'` no registry is stated: K3s runs `--embedded-registry` with a mirror of a name no registry holds, the engine writes each image as an archive into `agent/images/` of up to two nodes, keeps every image a kept release names as an archive by digest in the backup bucket, and writes it from there to a node whenever no node holds it; replaces decision [180] and the registry rows of `DESIGN.md` sections 07.4 and 09.2 | A pod on an agent pulled an archive dropped on the server in 263 ms with no registry, a runtime `ctr` import was served by nothing (growth trial, 2026-11-24), and an embedded mirror is stateless, so a lost pair of nodes lost every rollback image (`behind/second-round-growth.md` F11) |

> | [new-9] | Under `'cluster'` a process, and a container restarting always with a stable lifetime, is a Deployment, or a StatefulSet with a volume; every other container is a Pod with no controller and the `restartPolicy` its `keep.restart` names, its identity, start, attempts, deadline, and last state kept in the engine's record; `tend` runs on every node, deletes a Pod past its deadline or whose `restartCount` reached `attempts`, and removes an ephemeral Pod at its session's end; renewal counts bytes a Pod received from any address but its node's, read from conntrack accounting; `stop.signal` sets `lifecycle.stopSignal` with `os.name: linux` on every Pod and `ContainerStopSignals` on at the API server and every node; replaces the lifetime half of decision [159] and this file's second-draft [new-11], amending `DESIGN.md:1042` | A Job can start its program twice and its TTL deletes the record reconciliation reads (`behind/second-round-growth.md` F6), a Pod's `activeDeadlineSeconds` can only be lowered (`pkg/apis/core/validation/validation.go:5884-5896` at v1.37.2), and kubelet probes come from the node's address, so `DESIGN.md:1063`'s bytes keep their meaning with that address left out |

> | [new-10] | A daemon no `place` row places runs on every machine of its environment, and on every node under `'cluster'`, as a unit of that host's supervisor, including machines that join later; replaces decision [155] | K3s writes no host unit but its own (`install.sh:1036-1054` at v1.37.2+k3s1), and a DaemonSet runs an image, which a daemon need not have |

> | [new-11] | Each hosted form serves one category and holds its contract, or the category has no hosted form: `neon.postgres()` is one Neon project per PostgreSQL instance with roles by SQL, its pooler as `POOL_URL`, and the work schema as plain SQL; `aiven.cache()` is an Aiven for Valkey service with `valkey_maxmemory_policy` `allkeys-lru` and `valkey_persistence` `off`; `kv()` and a stream take none and are refused by name with the vendor facts that refuse them; an option a form lacks is refused naming the form and the vendors that hold it; replaces decision [450] and the hosted half of [484], amending [172] | Upstash gives only eventual consistency with last-writer-wins repair (`upstash.com/docs/redis/features/consistency`) and Aiven for Valkey writes RDB snapshots at most every 10 minutes (`aiven.io/docs/products/valkey/reference/advanced-params`), against decisions [264]'s and [484]'s append-only, never-evicting servers, and one builder for three categories broke decisions [164] and [169] (`behind/second-round-growth.md` F2) |

> | [new-12] | `on` of a `place` row takes a hosted form value as it takes a machine, so `place(postgres, { on: neon.postgres() })` puts one instance at the vendor while the environment's `forms` keeps every other instance of its category, and a form outside the thing's category is refused at check; amends `research/shape-whole.md` [new-4] | Moving the billing database alone could not be told from moving every PostgreSQL instance (`behind/second-round-shape-whole.md` section 04), and `BRIEF.md` section 04 states a choice at its highest level with one row placing a thing elsewhere |

> | [new-13] | A changed machine or form of a stateful instance is a move the plan derives, by one method per pair: PostgreSQL between machines at one major by a physical standby promoted at cutover; to or from a vendor or across majors by logical replication `FOR ALL TABLES, ALL SEQUENCES` with `REFRESH SEQUENCES` at cutover, refused while the source holds a large object, an unlogged table, or a table with no replica identity, each named, or the release changes structure; Valkey by `REPLICAOF`, `FAILOVER`, and `CLIENT KILL TYPE normal` on the source; object storage by a copy and a final pass with write keys revoked; a cache by none; each records source, target, and phase in the store, verifies the initial copy over every table of the source's catalog, starts each process whose values change against the target's roles held `NOLOGIN`, fences the source at the server, verifies the final copy, opens those roles, resumes from its phase, refuses a diff reverting it unfinished, and keeps the source retired until `zirbana delete` after the target's first tried restore; amends `research/shape-whole.md` [new-5] | PostgreSQL 19 replicates no DDL, no incremental sequence change, and no large object (`logical-replication-restrictions.html`), Sippy can return a deleted object, a held Valkey connection got `READONLY` 25 times of 25 (`behind/second-round-growth.md` F1), and a publication `FOR ALL TABLES` failed `UPDATE` and `DELETE` on a table with no replica identity while an unlogged table copied none of its rows unseen (second-round trial on 19.0, 2026-11-25) |

> | [new-14] | A machine's location is its vendor value's region and its jurisdiction the provider file's mapping of it; placement spreads replicas over locations before machines; an environment whose machines share one jurisdiction holds every store, backup bucket, hosted form, mail region, and tried restore in it, R2 buckets under that jurisdiction, a vendor with no guarantee there refused by name, and an environment spanning jurisdictions derives none, which its plan states; a tried restore runs on an expiring machine of the environment's machine vendor in its location, sized from the backup, and with owned machines alone on the one with most room, listed as shared; residency for a tenant is a second environment; amends `research/shape-whole.md` [new-13] and [new-18] | R2 location hints are "a best effort and not a guarantee" where jurisdictions "guarantee" placement (`developers.cloudflare.com/r2/reference/data-location/`), Backblaze fixes a region per account, and a GitHub-hosted runner holds 14 GB (`behind/second-round-growth.md` F4, `behind/second-round-shape-whole.md` F7) |

> | [new-15] | The backend's state store is found by a locator kept outside it, the repository variable `ZIRBANA_STATE` beside the bucket key's Actions secret, holding vendor, bucket, and jurisdiction; a changed state slot is a move under [new-13]'s phases, the engine holding both stores' locks, copying every record, verifying, and writing the new locator before the source retires; amends `research/shape-whole.md` [new-1] | The store being replaced held the record of which vendor and resources the backend has, so a resolved new form found an empty store (`behind/second-round-shape-whole.md` F2) |

> | [new-16] | `hosting` leaves: `forms` of the backend and of an environment, and `on` of a `place` row, are the one statement of a hosted form, and `BRIEF.md` section 04 row [01] reads "Backend and environment, `forms`"; replaces decisions [75], [110], [156]'s `hosting` half, and [170] | `hosting: 'vendor'` chose each category's form from the backend's vendors beside `forms`, two statements of one choice (second round of this file, 2026-11-25) |

## [07]-[CHANGES]

Lines of `SHAPE.md` at `BASE` that change:
- 104-105: `network` moves to the backend and is required with machines (`shape-whole.md` [new-2])
- 112: removed, with [new-8]
- 132, 139, 145, 163: `on` of an environment leaves, and `servers` with [new-7]
- 229: `replicas` moves to `place`
- 286-287, 295: replaced by [new-9] and [new-10]
- 324-336: replaced by [new-1], [new-5], [new-7], and [new-13]; `place(process, machine)` stays as the short form of `place(process, { on })`

Lines of `SHAPE.md` at `BASE` that also change: 120, 133, 159-160, for `hosting` with [new-16]; and `research/shape-whole.md` changes section 02.2's zone to `proxy: true` where it reaches a second region, section 02.4 row [05]'s derived Tunnel to the zone's `proxy`, and section 02.7 row [08].

Lines of `DESIGN.md` at `BASE` that change: 145-148, 567-570, 586-589, 599-625, 952-954, 1042, 1063, 1131, 1210, 1215-1216, and decisions [40], [75], [110], [155], [156], [158], [159], [163], [165], [170], [172], [180], [190], [258], [450], [484], [527] to [530], and [533]; `BRIEF.md` decision [13] and line 121.

Landed code and tests that change, read at `BASE`:

| [INDEX] | [FILE]                                                         | [CHANGE]                                                                                                                                            |
| :-----: | :------------------------------------------------------------- | :-------------------------------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | `crates/resolver/src/environment.rs:39-40`                     | `By::Several` for `on` and `servers` leaves, with derived placement read from recorded state                                                        |
|  [02]   | `crates/resolver/src/environment.rs:70`                        | `By::NoNetwork` leaves: `network` is checked on the backend                                                                                         |
|  [03]   | `crates/resolver/src/processes.rs:71`                          | `By::Routed` leaves; the working tree's `By::Fewer` at `:83` leaves with `replicas` on `place`                                                      |
|  [04]   | `crates/resolver/src/parts.rs:102`                             | `By::Hosted` names its form (`behind/open-rows-8.md` [new-3]) and refuses no `on`                                                                   |
|  [05]   | `crates/document/src/environment.rs:37`, `:46`, `:145`, `:362` | `on` and `servers` of an environment leave, `on` of an instance leaves, `By::Unclustered` leaves                                                    |
|  [06]   | `crates/document/src/app.rs:192`                               | `Process.replicas` moves to the place row                                                                                                           |
|  [07]   | `crates/document/src/account.rs:27`, `:31`                     | `network` and `store` leave `Account` for the backend's `network` and `forms` (`shape-whole.md` [new-1])                                            |
|  [08]   | `crates/types/src/refusal.rs:176`, `:182`, `:186`, `:198`      | `Unclustered`, `Several`, `NoNetwork`, and `Routed` leave                                                                                           |
|  [09]   | Tests                                                          | `tests/src/placement.rs` and `tests/src/environments.rs` cases of those refusals, and the fixtures `environment-production` and `environment-fleet` |

## [08]-[PHASES]

Work enters phases of `STANDARD.md` section 06 and `shape-whole.md`'s reshape phase [R], each slice test-first:

| [INDEX] | [PHASE] | [SLICE]                                                                                                              | [WAITS_ON]                                           |
| :-----: | :------ | :------------------------------------------------------------------------------------------------------------------- | :--------------------------------------------------- |
|  [01]   | [R]     | `place` with `on` of a machine, machines, or a form, and `replicas`; `on`, `servers`, and the refusals leave         | Rows [new-1], [new-12] accepted                      |
|  [02]   | [R]     | Placement filtered by stated resources and read back from recorded state, golden tables                              | Slice [01], `shape-whole.md` row [new-17]            |
|  [03]   | [07]    | Range allocation through the policy API, tags, grants, SSH rules                                                     | S3, S6, open question [01]                           |
|  [04]   | [07]    | Network options and the `Before=docker.service` unit, before S11 creates a part                                      | Slice [03], open question [09]                       |
|  [05]   | [07]    | CoreDNS per machine, the proxy on every machine over every replica, calls between apps                               | Slice [04], S12                                      |
|  [06]   | [07]    | Edge per hostname: DNS-only records and DNS-01 certificates                                                          | Slice [05]                                           |
|  [07]   | [07]    | Moves between machines: physical PostgreSQL standby and Valkey failover, with phases and fences                      | S11, S15, open question [02]                         |
|  [08]   | [10]    | `neon.postgres()` and `aiven.cache()`, logical moves, refusals by vendor fact                                        | Slice [07], open question [08]                       |
|  [09]   | [10]    | A zone's `proxy: true` as a Tunnel, jurisdiction of an environment, restore machines                                 | Slice [06]                                           |
|  [10]   | [11]    | Derived servers and snapshots, embedded registry over kept archives, Pods with the engine's record, daemons per node | Phase [11]'s K3s baseline, open questions [04], [05] |
|  [11]   | [11]    | Moves between scheduling values                                                                                      | Slices [07] and [10]                                 |

- `ARCHITECTURE.md` section 09 gains four trials before their slices: section 03.2's on two joined machines with a reboot, the physical standby cutover, the HuJSON policy write, and `ContainerStopSignals` on K3s
- Open row [194] takes the text of section 05, and open row [165] leaves with [new-6]

## [09]-[SECOND_ROUND]

The second draft's second round (`behind/second-round-growth.md`, `codex`, `overturn`) and the growth faults of the whole definition's (`behind/second-round-shape-whole.md`), each landed or refused:

| [INDEX] | [FAULT]                                                                     | [OUTCOME]                                                                                                                                                                         |
| :-----: | :-------------------------------------------------------------------------- | :-------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | F1: zero lag proves no copy; Sippy; a stopped source is no rollback         | Landed: method per pair, verification, server fences, recorded phases, [new-13]; Valkey wording corrected                                                                         |
|  [02]   | F2: Upstash fails kept KV and streams; one builder, three categories        | Landed: one category per form, `aiven.cache()`, kv and streams refused by fact, [new-11]                                                                                          |
|  [03]   | F2: pg_partman absent on Neon at 19                                         | Answered by `work-model.md` [new-7]: the work schema needs no `pg_partman`                                                                                                        |
|  [04]   | F3: one `/16`, `tailscale_acl` owns the whole policy, the after-Docker unit | Landed: ranges in `10.192.0.0/10` with the policy as ledger, [new-2]; boot order tried, [new-3]                                                                                   |
|  [05]   | F4: residency is more than machines                                         | Landed: derived jurisdiction into stores, backups, restores, [new-14]; tenant routing open                                                                                        |
|  [06]   | F5: three servers over two locations                                        | Landed: servers in one location, snapshots and token, [new-7]                                                                                                                     |
|  [07]   | F6: Jobs break `keep`, connection counting breaks activity                  | Landed: no Jobs, Pods with the engine's record, bytes from off the node, [new-9]                                                                                                  |
|  [08]   | F7: a shared instance's restore boundary                                    | Landed: section 03.10, and a project per instance at Neon                                                                                                                         |
|  [09]   | F8: memory alone, soft default spread                                       | Landed: stated resources, hard spread, deletion cost, recorded assignments, [new-1]                                                                                               |
|  [10]   | F8: a thing's own `on` beside the environment's                             | Moot: `on` of an environment leaves                                                                                                                                               |
|  [11]   | F9: DNS order is no balancing; vendor hosts and TLS                         | Landed: calls through the local proxy, vendor host under a hosted form, [new-4]                                                                                                   |
|  [12]   | F10: edge per hostname; a connector is no health                            | Landed: one form per hostname, three readings of health, [new-6]                                                                                                                  |
|  [13]   | F11: an embedded mirror is no durable registry                              | Landed: archives in the backup bucket, [new-8]                                                                                                                                    |
|  [14]   | F1 of the first round: keep a `moves` row                                   | Refused: `shape-whole.md` [new-5] derives it, and the second round of that file kept derivation where source, method, verification, and cutover are recorded, which [new-13] does |
|  [15]   | Shape-whole F2: a state-store move loses its locator                        | Landed: [new-15]                                                                                                                                                                  |
|  [16]   | Shape-whole F6: stable references are not stable values                     | Landed: one property list, values per form, released processes, [new-4]                                                                                                           |
|  [17]   | Shape-whole F7: R2 hints, restore capacity                                  | Landed: [new-14]                                                                                                                                                                  |
|  [18]   | Shape-whole section 04: a form for one instance                             | Landed: `place` with a form in `on`, [new-12]                                                                                                                                     |
|  [19]   | Shape-whole F11: reciprocal process references                              | Refused here: it is `SHAPE.md` rule [02]'s, and section 03.11 names it for the AI product                                                                                         |
|  [20]   | `behind/product.md` F9 (4): keep `on` beside `place`                        | Refused: `shape-whole.md` row 05.1 [04], one word per concept                                                                                                                     |
|  [21]   | `behind/product.md` F10, F12                                                | Landed: embedded registry, DNS-01 certificates, Tailscale SSH and `WhoIs` in section 03.2                                                                                         |

This round's own second round, a fresh Opus reader given the draft and its purpose alone, returned `fix` with two trials of its own (PostgreSQL 19.0 publications, Traefik v3.8.0 checks, `<scratchpad>/agents/design-growth-2-second/trial/`); each fault and its outcome:

| [INDEX] | [FAULT]                                                                                    | [OUTCOME]                                                                                                                                                                                                                              |
| :-----: | :----------------------------------------------------------------------------------------- | :------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | A publication fails writes to tables with no replica identity; unlogged tables pass unseen | Landed: both refused by name, every catalog table verified, [new-13], open row [194]'s text                                                                                                                                            |
|  [02]   | An active check on `/` takes down an API with no route there                               | Landed: the check is `keep.ready.http` alone, passive always, [new-5]                                                                                                                                                                  |
|  [03]   | Own-machine preference loads one copy; a Tunnel steers no traffic                          | Landed: balance over the location, `PreferSameZone`, [new-4], [new-5]; open question [05] answered                                                                                                                                     |
|  [04]   | `DoNotSchedule` with no `nodeTaintsPolicy` strands an evicted replica                      | Landed: `nodeTaintsPolicy: Honor`, [new-1]                                                                                                                                                                                             |
|  [05]   | K3s replaces a node's routes; a cluster range sized at start caps nodes                    | Landed: an `/18` at start, routes as a union, [new-2]                                                                                                                                                                                  |
|  [06]   | `hosting` beside `forms` states one choice twice                                           | Landed: [new-16]                                                                                                                                                                                                                       |
|  [07]   | The US cell's Stripe and mail refusals left out                                            | Landed: section 03.11                                                                                                                                                                                                                  |
|  [08]   | Neon's restart on enabling, its 40-hour slots, an unmeasured outage                        | Landed: section 03.7 caveats, target processes started against held roles, [new-13]                                                                                                                                                    |
|  [09]   | Process, standby, and instance names share one flat namespace                              | Landed: `<process>.<app>.internal`, `<instance>.part.internal`, [new-4]                                                                                                                                                                |
|  [10]   | The edge form sits in `forms` though the zone chooses it; two grown sketches               | Landed: `proxy: true` of the zone, the grown sketch as `shape-whole.md`'s, [new-6]; a Tunnel derived on a second region refused, since `shape-whole.md` 02.7 row [08] keeps DNS only as the default and a Tunnel proxies every request |
|  [11]   | Tried restores share production's machine; owned machines have no vendor                   | Landed: an expiring machine of the vendor, owned machines listed as shared, [new-14], amending `shape-whole.md` [new-13] and [new-18]                                                                                                  |
|  [12]   | B2's conditional write fails the store's lock                                              | Landed: B2 refused as the state store's form, section 03.8                                                                                                                                                                             |
|  [13]   | `ContainerStopSignals` needs the API server's gate and `os.name`                           | Landed: [new-9], open question [04] narrowed                                                                                                                                                                                           |
|  [14]   | MemoryDB unread for kept KV                                                                | Landed as open question [07]                                                                                                                                                                                                           |

What stood under it: the policy as ledger, the network options and boot unit, derived servers and snapshots, archives in the backup bucket, Pods under the engine's record, one category per hosted form, the state locator, and `on` of `place` holding a form, each against a rival it built to its end.

## [10]-[UNVERIFIED]

- Unverified: the trial of section 03.2 on `tailscale0` with Tailscale's own `ts-forward` chain and a real reboot, settled by open question [09]
- Unverified: `controller.kubernetes.io/pod-deletion-cost` honored by K3s v1.37.2's ReplicaSet controller, settled by one scale-down of three replicas with set costs
- Unverified: conntrack accounting reading per-Pod bytes on a K3s node with `nf_conntrack_acct` on, settled by `conntrack -L -o extended` against a Pod under traffic and probes
- Unverified: Aiven for Valkey 9.1 accepting `valkey_maxmemory_policy` `allkeys-lru` on its free plan, settled by open question [08]
- Unverified: a Cloudflare Tunnel connector's memory beside Traefik, settled by one `cloudflared` idle beside it
- Unverified: K3s's memory of the second draft, not repeated in this round, settled by one `rancher/k3s:v1.37.2-k3s1` server idle 3 minutes
- Unverified: Neon's and Aiven's Terraform resources for a project and a service, settled by their providers' newest tags
