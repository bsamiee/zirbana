# [GROWTH]

Facts behind one model of an environment under which a backend grows from one machine to several, to a K3s cluster, to a vendor's hosted form, and to a second region, with environment rows alone changing (`BRIEF.md` decision [70]). It holds what a consumer writes at three sizes, what the engine derives and joins from those lines, the members and vendors each form reaches, each question of `research/coverage.md` section 05 answered by a source or a run, drafted rows for `DESIGN.md` section 16, and the phases the work enters. Specs and code were read at `HEAD` `18801d2` on 2026-11-24 through `git show`. Peers were read at a commit each: Kamal `e3ec7b6`, kamal-proxy v0.10.3, Uncloud v0.22.0 and `0d0abc4`, Nomad `359056d`, swarmkit v2.1.3, flyctl `76473ce`, Kubernetes `04f93d8`, K3s v1.37.2+k3s1, Tailscale v1.104.7, Traefik v3.8.0 `644b1f1`, cloudflared 2026.11.2, Caddy v2.11.9, moby docker-v29.10.1. Vendor prices and free tiers were read on their own pages that day. Trials ran on this Mac's Docker (29.5.2, 4 CPUs, 6 GB, shared with other agents, so timings within about 0.5 s are noise) in containers named `zirbana-trial-growth-*`, each removed after: two `postgres:19` (19.0-2.pgdg13+1), two `valkey/valkey:9.2.0`, Traefik with two `traefik/whoami:v1.11`, two Traefik instances against Pebble 2.10.3, two `docker:29-dind` machines with CoreDNS v1.15.0, `rancher/k3s:v1.37.2-k3s1` as one server and as server with agent, and `tailscaled`, NetBird, Headscale, and Nebula idle. Notes and scripts of each agent sit under `<scratchpad>/agents/growth/<topic>/`. Rows of sections 06 use `[new-N]`, and this file decides nothing.

## [01]-[TOPIC]

Companies built from nothing start on one machine or none, and in their first two years add machines, then a cluster, often a hosted database, and for 7 of the 10 companies of `research/coverage.md` a second region or cells. Each step today makes a consumer write something new into rows that did not change in meaning (`coverage.md` section 05): `on` and `network` turn required, a routed process cannot run on two machines, a cluster asks for `servers` and `registry` and refuses lifetimes, daemons with no `on`, and some `keep` values, every hosted store but object storage is refused, and a move of stored data has no shape. The form below removes each of those by one rule: the environment is capacity and choices, the engine places everything no row constrains and holds every address by name, every field means one thing under every `scheduling` and `hosting` value, and a move of stored data is a row written once and removed after.

## [02]-[WHAT_A_CONSUMER_WRITES]

One company, a tenant product (`coverage.md` 01.2), with two apps: `api` in Node with a server and a worker, and `billing` in Python, which `api` reaches by a key of its `needs`. App files stay identical at every size:

```typescript
// apps/billing/app.ts
import { app, postgres, python } from 'zirbana';

export const billing = app('billing', python('./apps/billing'), {
    needs: { db: postgres({ structure: './sql' }) },
    processes: { api: { entry: 'billing/main.py', port: 8000 } },
});

// apps/api/app.ts
import { app, bucket, cache, kv, node, postgres, queue } from 'zirbana';
import { billing } from '../billing/app.ts';

export const api = app('api', node('./apps/api'), {
    needs: {
        db: postgres({ extensions: ['vector'], structure: './sql' }),
        cache: cache(), sessions: kv(), jobs: queue(), files: bucket({ public: true }),
        billing: billing.processes.api,
    },
    processes: { web: { entry: 'dist/server.js', port: 3000 }, work: { entry: 'dist/work.js' } },
});
```

Size one, three people and no money, one rented machine:

```typescript
// backend.ts
import { backend, environment, machine, place, route } from 'zirbana';
import { backblaze } from 'zirbana/backblaze';
import { cloudflare } from 'zirbana/cloudflare';
import { doppler } from 'zirbana/doppler';
import { github } from 'zirbana/github';
import { hetzner } from 'zirbana/hetzner';
import { tailscale } from 'zirbana/tailscale';
import { api } from './apps/api/app.ts';
import { billing } from './apps/billing/app.ts';

const one = machine('one', hetzner.server({ size: 'cx23', region: 'fsn1' }));
const zone = cloudflare.zone('<domain>');

export default backend('<name>', {
    account: {
        repository: github.repository({ merge: 'squash' }),
        zones: [zone],
        network: tailscale.tailnet(),
        secrets: doppler.project('<name>'),
        store: backblaze.b2('<state-bucket>'),
    },
    apps: [api, billing],
    environments: [environment('production', {
        machines: [one],
        backup: backblaze.b2('<backup-bucket>'),
        routes: [route(zone, api.processes.web)],
    })],
});
```

Size two, three machines. Lines marked `+` are added and `~` changed; nothing else differs:

```typescript
const one = machine('one', hetzner.server({ size: 'cx23', region: 'fsn1' }));
const two = machine('two', hetzner.server({ size: 'cx23', region: 'fsn1' }));        // +
const three = machine('three', hetzner.server({ size: 'cx23', region: 'nbg1' }));    // +

    environments: [environment('production', {
        machines: [one, two, three],                                                   // ~
        backup: backblaze.b2('<backup-bucket>'),
        place: [place(api.processes.web, { replicas: 3 }),                             // +
                place(api.processes.work, { replicas: 2 })],                           // +
        routes: [route(zone, api.processes.web)],
    })],
```

Size three, a cluster with the relational store at a vendor. Lines differ from size two; the `moves` line leaves in the commit after the plan reports each move done, and that commit removes each source:

```typescript
import { move } from 'zirbana';                                                        // +
import { neon } from 'zirbana/neon';                                                   // +

    environments: [environment('production', {
        machines: [one, two, three],
        scheduling: 'cluster',                                                         // +
        forms: [neon.postgres()],                                                      // +
        moves: [move(postgres), move(kv), move(bucket)],                               // + then removed
        backup: backblaze.b2('<backup-bucket>'),
        place: [place(api.processes.web, { replicas: 3 }),
                place(api.processes.work, { replicas: 2 })],
        routes: [route(zone, api.processes.web)],
    })],
```

What each size leaves out that `HEAD` requires:
- No `on`: size two places everything itself, and size three keeps no line a cluster refuses
- No new account row: `network`, stated with the first machine, joins every later one
- No `servers`: three machines derive three servers
- No `registry`: images reach nodes through K3s's embedded registry
- No `replicas` in an app row: a count is a value of the environment that runs it, so `local` and staging keep one
- No edit of `billing.processes.api` as a key of `api`: `HOST` and `PORT` follow `billing` wherever it runs

Cost of each size to the company, from prices read on 2026-11-24 and memory measured here:

| [INDEX] | [SIZE]               | [PER_MONTH]                                                                      | [MEMORY_THIS_TOPIC_ADDS]                                    | [SIGN_UPS]    |
| :-----: | :------------------- | :------------------------------------------------------------------------------- | :---------------------------------------------------------- | :------------ |
|  [01]   | One machine          | Hetzner's floor €5.49 excl. VAT, Tailscale $0 Personal                           | Traefik 22.7 MiB, CoreDNS 8.8 MiB, `tailscaled`             | Tailscale     |
|  [02]   | Three machines       | Three machines, Tailscale $0 to 50 tagged machines                               | Per machine: CoreDNS 8.8 MiB, Traefik 22.7 MiB              | None added    |
|  [03]   | Cluster, Neon        | Neon Launch, always on at 0.25 CU about $19.35 and storage                       | K3s server 568.8 MiB, agent 139.8 MiB, both without Traefik | Neon          |
|  [04]   | Fifty people, hosted | Neon at 1 CU about $77, Upstash 250 MB $10 per instance, Tailscale Standard $400 | As row [03], plus Traefik                                   | Neon, Upstash |

- K3s servers need 2 cores and 2 GB (`k3s-io/docs`), so a plan below that is refused for a server by name
- Neon Free suspends a compute at 100 CU-hours until the next billing period, scale to zero cannot be turned off, and a queue worker that polls keeps it awake: 0.25 CU for 730 hours is 182.5 CU-hours, so production on Neon Free stops near day 17 (neon.com/docs/introduction/plans)
- Upstash Free is one database and 500K commands a month, and one stream consumer on `XREADGROUP BLOCK 5000` sends 518,400 alone, so it holds a cache or a `kv()`, never both and never a stream
- Company with no money therefore stays self-hosted on its machine, and a hosted form is a cost it chooses later; Docker beside K3s's containerd during a move into a cluster is unmeasured
- `tailscaled` in kernel mode was not measured joined; logged out in userspace it idled at 8.0 MiB
- Tailscale is $0 on Personal for 6 users and 50 tagged resources, and $8 per user per month on Standard, $24 for three people and $400 for fifty

## [03]-[WHAT_THE_ENGINE_DOES]

### [03.1]-[PLACEMENT]

What the engine derives where no row constrains. Each thing states its memory as its member's or the container defaults' limit, the engine reads each machine's memory from its plan or its baseline, and a machine without room is never chosen; under a cluster the same limits are requests, so `NodeResourcesFit` filters the same machines and its scores alone differ:

| [INDEX] | [THING]                                    | [ONE_MACHINE] | [SEVERAL_MACHINES]                                                                      | [CLUSTER]                                     |
| :-----: | :----------------------------------------- | :------------ | :-------------------------------------------------------------------------------------- | :-------------------------------------------- |
|  [01]   | Stateful instance, container with a volume | That machine  | Stays where its volume is; a new one takes the machine with most free memory, then name | Same choice, written as a node selector       |
|  [02]   | Process replicas                           | That machine  | Kept where they run; new ones take fewest of this process, fewest in all, then name     | Scheduler spreads, PodTopologySpread defaults |
|  [03]   | Container with no volume                   | That machine  | As a process of one replica                                                             | Deployment the scheduler places               |
|  [04]   | Daemon with no `on`                        | That machine  | Every machine of the environment                                                        | Every node, as a systemd unit                 |
|  [05]   | Reverse proxy instance                     | That machine  | Every machine with a public address, where the environment holds a route                | Gateway API implementation                    |

- `on` of an environment, of an instance, container, or daemon, and a `place` row's machines are one thing under both values: a hard constraint, a node selector under a cluster
- Row [01] follows every scheduler peer: Uncloud's `VolumesConstraint` (`pkg/client/deploy/scheduler/constraint.go:35-45`), Nomad host volumes (`scheduler/feasible/feasible.go:313-322`), K3s `local-path` writing a PV node affinity at first bind (`local-path-provisioner@a08d929:provisioner.go:520-540`), and Fly volumes on one server
- Row [02] is Swarm's order after its resource filter (`swarmkit@a34f01e:manager/scheduler/filter.go:32-382`, `scheduler.go:708-734`), with Uncloud's preference for machines already running a replica (`uncloud@0d0abc4:pkg/client/deploy/strategy.go:142-160`) and no shuffle, since a plan is compared
- No peer with a scheduler asks for a default machine: every one treats each healthy machine as eligible (`<scratchpad>/agents/growth/placement/notes.md` section "Common rule")
- Adding a machine row moves nothing that runs: placements stay, and new or raised replicas go to the new machine
- Lowered counts remove replicas from the machine holding most of that process, then the last by name, and a removed machine's replicas take row [02]'s order
- Row [05] follows Uncloud's Caddy in global mode (`pkg/client/caddy.go:173`) and Kamal's proxy on every web host, so public records follow machines and never replicas
- Row [04] follows what a daemon is, a program of each host, as K3s leaves every host unit but its own alone (`k3s@v1.37.2+k3s1:install.sh:1036-1054`)

### [03.2]-[PRIVATE_NETWORK]

Machines of an environment join the account's tailnet, the member decision [190] names, and an environment with machines states `network` from its first machine, as it states `store` (decision [162]), so a second machine adds no account row:
- Each machine takes an index at creation, kept in state, and the container subnet `10.210.<index>.0/24`, Uncloud's plan (`uncloud@d1d496cf:internal/machine/cluster/ipam.go:11-13`)
- Each machine runs `tailscaled` in kernel TUN mode with the tag `tag:<backend>-<environment>`, `--advertise-routes` of its subnet, `--accept-routes`, which Linux leaves off (`tailscale@v1.104.7:ipn/prefs.go:789-798`), and `--snat-subnet-routes=false`, since the default masquerades every routed packet to the bridge address (`cmd/tailscale/cli/up.go:128`, `util/linuxfw/iptables_runner.go:246-252`), as K3s's flannel backend advertises pod ranges (`k3s@v1.37.2+k3s1:pkg/agent/flannel/setup.go:45-48`)
- Engine writes the tailnet policy through `tailscale_acl` of `tailscale/terraform-provider-tailscale` v0.30.0: grants naming the environment's tag and its subnets `10.210.0.0/16` in both `src` and `dst`, as Tailscale's site-to-site guide does (kb/1214), and `autoApprovers` for those subnets, so no route waits on a person; that policy is the one filter between containers, since `tailscaled` puts `ts-forward` first in `FORWARD` and accepts what it marks (`iptables_runner.go:154-165`, `:251`)
- Machines join with an auth key the engine makes from the account's OAuth client, and CI joins by workload identity federation with no stored key (`tailscale/github-action@v4.4.0:src/main.ts:862-870`)
- Userspace mode holds no interface address and routes no process out but `tailscaled` (`tailscale@v1.104.7:cmd/tailscaled/tailscaled.go:879-905`, `wgengine/netstack/netstack.go:1798-1802`), so it stays for CI and the deploying computer, which dial through its SOCKS5 listener
- Each machine's Docker network for the environment uses its subnet, `com.docker.network.bridge.trusted_host_interfaces=tailscale0`, a `DOCKER-USER -i tailscale0 -o <bridge> -j ACCEPT` rule, and a `POSTROUTING -s <subnet> -o tailscale0 -j RETURN` ahead of Docker's masquerade, which is Uncloud's recipe over its own WireGuard interface (`internal/machine/docker/controller_linux.go:75-169`), and an MTU of 1280, since Tailscale clamps the MSS of TCP alone (`iptables_runner.go:335-346`); Docker's raw-table drop runs before every filter rule, so `trusted_host_interfaces` stays
- Two Docker 29.10.1 machines in a trial, joined by plain routes and then by kernel WireGuard, reached an unpublished port with that recipe and saw the caller's own container address; default `nat` timed out, `routed` reached published ports alone, and `nat-unprotected` opened every port from every interface
- Both rules held through a `dockerd` restart on either machine, and a reboot cleared them while containers with `restart: always` ran before the unit did
- Baseline systemd unit `zirbana-network`, ordered after `docker.service` and `tailscaled.service` and before Docker starts its containers' restart, writes both rules again on every start
- Machines with no public address join as any other, since Tailscale traverses NAT and relays through DERP
- Under a cluster, K3s takes `--node-ip` and `--flannel-iface` on the machine's tailnet address and `tailscale0`, as its `--vpn-auth` integration sets them (`pkg/executor/embed/embed.go:100-131`)

### [03.3]-[ADDRESSES]

Apps reach a part, another app's process, or telemetry by a key of their `needs`, and `HOST` is a name the engine derives from the target's identity, a DNS label unique in its environment, under every value:

| [INDEX] | [FORM]                   | [NAME_RESOLVES_BY]                                                                                                  | [PROCESS_IS_HANDED]                       |
| :-----: | :----------------------- | :------------------------------------------------------------------------------------------------------------------ | :---------------------------------------- |
|  [01]   | Machines, one or several | CoreDNS on each machine's `.1`, zone `internal.`, a hosts file the engine writes with that machine's replicas first | `HOST` the name, `PORT` the target's port |
|  [02]   | Cluster                  | Service of that name in the environment's namespace                                                                 | Same name and port                        |
|  [03]   | Hosted                   | Vendor's host                                                                                                       | The vendor's host and port                |

- One machine runs the same CoreDNS and the same container settings, since `--dns`, `--dns-search`, and `--dns-option` are fixed at create and `docker update` changes none; with Docker aliases on one machine a second machine would recreate every container
- Containers take `--dns 10.210.<index>.1`, search `internal`, and `ndots:1`; a bare label went to CoreDNS first and returned every replica even with a local alias of the same name, Docker's own names still resolved, a rewritten file answered within 4 s, and CoreDNS idled at 8.82 MiB
- CoreDNS's `hosts` answers in file order and neither musl nor glibc reorders it, so each machine's file lists its own replicas first, as Uncloud's `nearest.` does, and callers spread as their own replicas spread
- Container addresses are the engine's inside their machine's subnet; a release starts the new container at a second address, writes it into every file, waits the reload and TTL the engine sets at 1 s each, and only then drains and stops the old one, so a kept-alive caller ends with the old container's stop
- `tend` on each machine drops a peer's lines when `tailscale status` reports that peer offline; until then, a dead machine cost a glibc caller 134 s (`tcp_syn_retries` 6) and a frozen one held a connected caller past 200 s, which only a caller's own timeout ends
- Moves and placement changes keep `HOST`, since the name is the engine's, so a self-hosted move changes no connection value and needs no release
- Identity comes with the address at machine grain: a tailnet node key binds each address to one machine, `WhoIs` returns its node and tags (`client/local/local.go:349-353`), and parts authenticate each share by its own credential; identity of one process to another (mTLS, SPIFFE) is the machine identity category of `coverage.md` row [49], which 2 of 10 meet in a first year

### [03.4]-[ROUTES]

Routes reach every replica of their process wherever it runs:
- Every machine with a public address runs Traefik where the environment holds a route, and each Traefik's service lists every replica by its container address, active health check at 2 s and 1 s, passive health check, a 1 s dial timeout, and `retry` on 502 and 504 for idempotent methods
- Measured over two replicas under 400 requests at 20 a second: defaults failed 160 to 163 for about 25 s, and those settings failed 0 on a crash or a freeze and 5 on a lost machine
- Response header timeouts cut long polls and uploads, so it is a value of a route and never of every service
- Each route's name holds one record per proxy machine, so a replica that moves or leaves changes no record

What reaches those machines, by the zone's vendor and the machines' addresses:

| [INDEX] | [EDGE]                        | [FAILOVER]                                                                       | [ORIGIN_CERTIFICATE]                                           | [COST]                |
| :-----: | :---------------------------- | :------------------------------------------------------------------------------- | :------------------------------------------------------------- | :-------------------- |
|  [01]   | Cloudflare, records proxied   | Cloudflare retries another origin on a failed connection, no health state        | Origin CA, free, 15 years, Full (strict)                       | Free plan             |
|  [02]   | Cloudflare Tunnel             | Nearest replica, retry to others; a machine with no public address served        | None at the origin                                             | Free to 1,000 tunnels |
|  [03]   | Zone with a DNS API, DNS-only | Client's own: Firefox 250 ms, Chrome's default path up to the OS connect timeout | One certificate per name by ACME DNS-01, ordered by the engine | Free                  |
|  [04]   | Hetzner Load Balancer         | Active 15 s, 10 s, 3 retries, and passive                                        | Its own, on a Hetzner DNS zone                                 | LB11 €7.49            |

- Row [01] is decision [530]'s hosted form, which answers open row [165]: TLS-ALPN-01 needs the CA's handshake at the origin, which a proxied record ends at Cloudflare's edge (RFC 8737), so the origin holds an Origin CA certificate through Cloudflare's API
- Row [02] is the form a machine with no public address takes, and a Tunnel's connector runs beside each proxy
- Row [03]'s certificate is the engine's: Pebble showed two Traefik instances under HTTP-01 one success and one 403, and Traefik's own documentation says several instances cannot hold Let's Encrypt; under DNS-01 each ordered its own, which spends Let's Encrypt's 5 per exact set of names per 7 days with each machine, since Traefik has no ARI
- Engine orders each name once by DNS-01 through the zone's vendor, holds it in the store, writes it to every proxy's file provider, and renews it in scheduled runs; Let's Encrypt's `classic` profile moves to 64 days on 2027-02-10, and `tlsserver` gives 45
- Under a cluster, Traefik's Gateway provider and cert-manager v1.21.3 take the same certificate sources, and ServiceLB holds the port on every node

### [03.5]-[CLUSTER]

What `scheduling: 'cluster'` derives that a consumer wrote before:

| [INDEX] | [FIELD]                                        | [K3S_V1_37_2_FORM]                                                                                                             | [STAGE]                         |
| :-----: | :--------------------------------------------- | :----------------------------------------------------------------------------------------------------------------------------- | :------------------------------ |
|  [01]   | `servers`                                      | One below three machines, three from three, chosen by name and kept; a lost server is replaced by the next agent by name       | GA                              |
|  [02]   | `registry`                                     | `--embedded-registry`, a `mirrors:` entry of a name no registry holds, a tar written to `agent/images/` of two nodes           | GA, Spegel 0.7.2                |
|  [03]   | `ephemeral()`                                  | Job, `restartPolicy: Never`, `ttlSecondsAfterFinished: 0`, deleted by the engine at session end                                | GA 1.23                         |
|  [04]   | `expiring(t)`                                  | Job with `activeDeadlineSeconds: t`, TTL 0, container restart policy `Always`                                                  | Container policy beta, on, 1.35 |
|  [05]   | `renew: 'activity'`                            | Engine counts connections in the node's conntrack with the node's own address left out, and raises a running Job's deadline    | GA                              |
|  [06]   | `restart: 'on-failure'`, `'never'`, `attempts` | Job, `OnFailure` or `backoffLimit`  , since workload controllers force `Always` (`pkg/apis/apps/validation/validation.go:227`) | GA                              |
|  [07]   | `ready`, `stop.within`                         | `startupProbe` and `readinessProbe`, `terminationGracePeriodSeconds`                                                           | GA                              |
|  [08]   | Daemon with no `on`                            | Systemd unit on every node, written over SSH  , including nodes that join later                                                | Not Kubernetes                  |

- Trials in K3s: a Job with `ttlSecondsAfterFinished: 30` left 25 to 32 s after completing; a running Job's deadline raised from 60 to 120 s held it to 123 s; a pod pinned to an agent pulled an image dropped into the server's `agent/images/` in 263 ms with no registry
- `ctr images import` at runtime writes no `containerd.io/distribution.source` label, so Spegel served nothing of it (`k3s-io/spegel@v0.7.2-k3s1:pkg/oci/containerd.go:144-160`), against `k3s-io/docs` `registry-mirror.md:121-128`
- Images live while a node holds them, so the engine writes each to two nodes and names it by digest
- `start: 'login'`, `ready: 'notify'`, and `stop.signal` have no workload form; the first two belong to a host's supervisor and stay with daemons, and `lifecycle.stopSignal` is alpha and off at 1.37, so a container's `stop.signal` under a cluster is the one refusal left, until that gate turns on
- K3s servers convert from SQLite only by a restart with `--cluster-init` (`docs/datastore/ha-embedded.md:64-66`), so every cluster starts on embedded etcd and grows from one server to three with no conversion
- Agents become servers by their unit's change, which a K3s maintainer states is all it needs (`k3s-io/k3s` discussion 9238) and k3s-ansible closed as not planned; three machines falling to two keep one server, the engine removing etcd members one at a time
- Activity is a connection from anywhere but the host's own address under both values: a Docker health check runs over loopback, the kubelet probes from the node's address, and `rxBytes` of the summary API counts the whole pod with every probe, so it would renew a container forever

### [03.6]-[HOSTED]

Each category refused by decision [450] and [484], with the vendor that serves the product's contract most fully, read 2026-11-24:

| [INDEX] | [CATEGORY] | [FORM]                       | [GIVES]                                                                                                                                                                 | [CANNOT_GIVE]                                                                                          | [FREE]                                        |
| :-----: | :--------- | :--------------------------- | :---------------------------------------------------------------------------------------------------------------------------------------------------------------------- | :----------------------------------------------------------------------------------------------------- | :-------------------------------------------- |
|  [01]   | Relational | `neon.postgres()`            | 19.0 listed from 2026-11-19 without its Data API, Realtime, or `anon`, pgvector 0.8.7, roles by SQL, PgBouncer host, replication both ways, official Terraform provider | pgmq, pg_partman on 19, pg_textsearch                                                                  | 100 projects, 1 GB each                       |
|  [02]   | Queue      | Share on the relational form | Product's pgmq SQL, installed     and upgraded by the engine                                                                                                            | Archive partitions where pg_partman 5.5.1 is absent                                                    | As row [01]                                   |
|  [03]   | Cache      | `upstash.redis()`            | Redis protocol to 8.4, ACL users with key patterns                                                                                                                      | LRU eviction: it samples at random and prefers keys with a TTL, against decision [263]'s `allkeys-lru` | 250 MB, 500K commands, one database           |
|  [04]   | Stream     | `upstash.redis()`            | `XACKDEL … ACKED` documented, eviction off by default                                                                                                                   | Nothing of the contract read                                                                           | As row [03]                                   |
|  [05]   | Kept KV    | `upstash.redis()`            | Eviction off, writes refused when full, locks                                                                                                                           | Nothing of the contract read                                                                           | Second database pay as you go, $0.20 per 100K |

- Aiven serves rows [01] (19.0 since 2026-11-19, pg_partman 5.5.0, no pg_cron, no pgmq, no pooler on its free plan) and [03] to [05] (Valkey 9.1, `noeviction` by default, 1 GB free, one service per type)
- Supabase alone ships pgmq, at 1.5.1 on 15 and 17, and no 19; RDS has 19.0 in its Preview Environment alone, deleted after 60 days; Hetzner and Cloudflare sell no PostgreSQL
- No vendor queue is a queue form: Cloudflare Queues renews no lease and dedups nothing, SQS dedups on FIFO queues within 5 minutes, QStash pushes HTTP with no lease
- Workers KV is eventually consistent and fails a lock, and Durable Objects and DynamoDB speak no Redis protocol
- Extensions an app requests that its form lacks (`pg_textsearch` under Neon) are refused by name, naming the vendors that hold it: no vendor gives every extension, and the refusal names a fact of the vendor
- Options are held per field by forms, as decision [531] annotates; `keep` and `on` of an instance that turns hosted stay in its row, inert, and the plan names each as held by the vendor, so a move back restores them, and a stated `major` the vendor does not serve is refused, since that is a conflict of fact

### [03.7]-[MOVES]

Moves are `move(<part>, <name>?)` rows under `moves` of the environment, naming an instance as `instance` does. A plan refuses a changed placement or form of a stateful instance with no row, naming the row to write. With the row:
1. Apply creates the target, applies structure, and starts the member's replication
2. Each later plan shows the move's phase and lag
3. First apply after lag reaches zero cuts over by the member's own switch, then repoints the name, or releases apps where a hosted form changes the host
4. Source stays stopped with its volume until the row leaves, and the commit removing the row removes it

Measured per member:

| [INDEX] | [MEMBER]   | [METHOD]                                                                                                                                               | [WRITES_HELD]                                                                       |
| :-----: | :--------- | :----------------------------------------------------------------------------------------------------------------------------------------------------- | :---------------------------------------------------------------------------------- |
|  [01]   | PostgreSQL | Logical replication `FOR ALL TABLES, ALL SEQUENCES`; PgBouncer `PAUSE`, catch-up, `REFRESH SEQUENCES`, `[databases]` to the target, `RELOAD`, `RESUME` | 0.82 s by a read-only fence under 200 transactions a second, 157 MB copied in 7.1 s |
|  [02]   | Valkey     | `REPLICAOF`, `FAILOVER TO <address>`, the name repointed, then `CLIENT KILL TYPE normal` on the source                                                 | 0.94 s to the failover, plus the name's 2 s; consumer groups whole                  |
|  [03]   | SeaweedFS  | `weed filer.sync -isActivePassive`, then switch                                                                                                        | Final catch-up, unmeasured                                                          |
|  [04]   | Cache      | None: a cache holds nothing kept                                                                                                                       | None                                                                                |

- Trial's fence was `default_transaction_read_only`, which a session can unset; PgBouncer's `PAUSE` waits for running transactions and holds new ones (`doc/usage.md:710-722`), so no pooled client reconnects, and `ALTER ROLE … NOLOGIN` with termination fences the direct `URL` that queues use
- Name repoint alone moved no open connection: after `FAILOVER`, a client on one held connection got `READONLY` 25 times of 25 until the source killed it, and PgBouncer holds a name for `dns_max_ttl`, 15 s by default, whatever the record's TTL (`doc/config.md:823-828`)
- Vendor targets on an older major take rows by protocol 4 and sequences by `setval` inside the hold, since `REFRESH SEQUENCES` needs a 19 publisher
- Neon enables logical replication once per project, setting `wal_level=logical` for good and restarting its computes
- Upstash takes no replica: a move into it is an RDB import with writes held from `BGSAVE` to import end; Aiven and ElastiCache act as replicas
- Into R2, Sippy copies on read and holds no write, and `filer.backup` or rclone hold a final pass

### [03.8]-[REGIONS]

Regions are a fact of each machine's vendor value, and two forms answer two needs:
- One environment over regions, for reach and recovery: placement spreads replicas over regions before machines, as PodTopologySpread's zone default does, stateful instances keep one primary, and a Tunnel sends each request to its nearest connector
- Under a cluster, servers sit in the region holding most machines and agents anywhere, since etcd wants an election timeout of ten times the round trip (`etcd-io/website:content/en/docs/v3.6/tuning.md:7-22`)
- Second environment, for residency and cells: its own machines, stores, and data, every app running there as in any environment, and its routes at their own names, since one address routed from two environments is refused (decision [161])

Which stores span regions:

| [INDEX] | [STORE]    | [ACROSS_REGIONS]                                                                                                                                             |
| :-----: | :--------- | :----------------------------------------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | PostgreSQL | Asynchronous physical replicas; a synchronous standby adds one round trip to every commit; both-way logical replication detects and never resolves conflicts |
|  [02]   | Valkey     | Asynchronous replicas alone; active-active is open (`valkey-io/valkey#512`)                                                                                  |
|  [03]   | SeaweedFS  | Active-active `filer.sync`, with no rule stated for two writes to one path                                                                                   |
|  [04]   | R2         | One location per bucket, a hint honored at first creation, jurisdictions for residency                                                                       |

- Peers split the same way: Fly and Uncloud keep one configuration over locations, and Kamal destinations, Nomad's open-source regions, and a Kubernetes cluster per region keep a copy per region
- What a consumer writes for a second environment is one `environment(...)` row with its machines and routes; for one environment over regions, machine rows alone

### [03.9]-[JOINS]

Each pair that must agree, and the one statement the engine makes it agree from:

| [INDEX] | [JOIN]                                                                                             | [STATED_BY]                           |
| :-----: | :------------------------------------------------------------------------------------------------- | :------------------------------------ |
|  [01]   | Machine's tailnet node, tag, and subnet route with the policy's grants and approvals               | The machine row and `account.network` |
|  [02]   | Docker network subnet and rules with `tailscale0`                                                  | The machine row                       |
|  [03]   | `HOST` of each `needs` key with its target's alias, hosts entry, Service, or vendor host           | The `needs` key                       |
|  [04]   | Each replica's container address with every proxy's server list and every resolver's hosts file    | `place` and the route                 |
|  [05]   | Route's name with one record per proxy machine, its certificate, and its edge form                 | The route and the zone's vendor       |
|  [06]   | Machine with no public address with a Tunnel connector for its routes                              | The machine row and the zone          |
|  [07]   | Cluster servers with etcd membership, and nodes with the engine's node label                       | `scheduling` and the machine rows     |
|  [08]   | Image digest with the tar on two nodes and every pod's reference                                   | The app's source                      |
|  [09]   | Hosted form with its vendor resource, its roles, the queue's SQL, and each app's connection values | `forms`                               |
|  [10]   | Move's source and target with a publication, a subscription or replica, the fence, and the name    | The `move` row                        |

Where two requests share a server, against the rule of `queue-model.md` section 05:
- Each machine's CoreDNS answers every container there, and its failure stops every lookup there, as Docker's embedded DNS already does; no setting bounds one container's share
- Each machine's Traefik holds every route landing there, as decision [529] already has it
- Upstash and Aiven give one database or service per instance, so a cache, a stream, and kept keys stay apart as decision [484] has them on a machine
- Neon projects run one compute per branch for every database on it, so two apps' databases share its CPU and memory as rows [05] and [08] of that section share a self-hosted instance, and an instance per app under `serves` is a project per app

### [03.10]-[COMPANIES]

Ten companies of `coverage.md` section 01 held against this form:

| [INDEX] | [COMPANY]          | [GROWS_INTO]                                     | [SERVED_BY]                                                   | [NOT_SERVED]                                |
| :-----: | :----------------- | :----------------------------------------------- | :------------------------------------------------------------ | :------------------------------------------ |
|  [01]   | Marketplace        | Read replicas in a second region, a service mesh | Machine rows, `place`, region spread                          | Instance replicas, `coverage.md` row [15]   |
|  [02]   | Tenant SaaS        | Full EU deployment                               | A second environment                                          | Routing a tenant to its region, app code    |
|  [03]   | AI product         | Own GPUs, a cheaper vector store                 | Machine rows                                                  | GPU machine values, `coverage.md` row [24]  |
|  [04]   | Ledger             | Cells, warm recovery in a second region          | An environment per cell, region spread                        | mTLS to partners, machine identity          |
|  [05]   | Device fleet       | Clusters per country                             | An environment per country, a cluster each                    | MQTT and TCP routes, `coverage.md` row [28] |
|  [06]   | Media pipeline     | Worker pools by resource profile                 | `place` rows with `on` per pool                               | Process limits and GPUs                     |
|  [07]   | Analytics product  | Cluster, then a hosted queue's place             | `scheduling`, Upstash stream                                  | ClickHouse hosted form, outside this topic  |
|  [08]   | Mobile backend     | Hosted PostgreSQL, then bare metal               | `forms: [neon.postgres()]`, a `move` back, owned machine rows | Shards per user                             |
|  [09]   | Shop               | Server and worker split, regional failover       | `place` counts, one environment over regions                  | Automatic failover of a primary             |
|  [10]   | Developer platform | Own hardware in four regions                     | Owned machine rows, an environment per region                 | Cells inside a region beyond environments   |

## [04]-[MEMBERS_AND_VENDORS]

| [INDEX] | [CONCERN]              | [MEMBER_OR_VENDOR]    | [RELEASE]                   | [LICENSE]                   | [MEASURED_HERE]                                 |
| :-----: | :--------------------- | :-------------------- | :-------------------------- | :-------------------------- | :---------------------------------------------- |
|  [01]   | Private network        | Tailscale             | v1.104.7, 2026-11-12        | BSD-3-Clause client         | `tailscaled` userspace idle 8.0 MiB             |
|  [02]   | Private network, other | NetBird               | v0.83.2, 2026-11-20         | BSD-3 client, AGPL-3 server | Client 32.4 MiB                                 |
|  [03]   | Private network, other | Headscale             | v0.29.7, 2026-10-30         | BSD-3-Clause                | Server 26.1 MiB                                 |
|  [04]   | Private network, other | Nebula                | v1.12.0, 2026-10-29         | MIT                         | Lighthouse 3.5 MiB                              |
|  [05]   | Names                  | CoreDNS               | v1.15.0, 2026-10-21         | Apache-2.0                  | 8.82 MiB, image 99.8 MB on `registry.k8s.io`    |
|  [06]   | Proxy                  | Traefik               | v3.8.0, 2026-11-23          | MIT                         | 22.7 MiB with one service                       |
|  [07]   | Edge                   | cloudflared           | 2026.11.2, 2026-11-23       | Apache-2.0                  | Not run                                         |
|  [08]   | Cluster                | K3s                   | v1.37.2+k3s1, 2026-11-03    | Apache-2.0                  | Server 568.8 MiB, agent 139.8 MiB, Ready in 8 s |
|  [09]   | Cluster TLS            | cert-manager          | v1.21.3, 2026-10-23         | Apache-2.0                  | Not run                                         |
|  [10]   | Relational, hosted     | Neon                  | PostgreSQL 19.0, 2026-11-19 | Service                     | None                                            |
|  [11]   | Redis, hosted          | Upstash               | Protocol to 8.4             | Service                     | None                                            |
|  [12]   | Relational, Redis      | Aiven                 | PostgreSQL 19.0, Valkey 9.1 | Service                     | None                                            |
|  [13]   | Load balancer          | Hetzner Load Balancer | `hcloud` provider v1.70.2   | Service                     | None                                            |
|  [14]   | Object move            | rclone                | v1.76.0, 2026-11-06         | MIT                         | Not run                                         |

Prices read on 2026-11-24:
- Tailscale Personal $0 for 6 users and 50 tagged resources; Standard $8 per user per month; $1 per tagged resource past 50
- NetBird Free €0 for 5 users and 100 machines; Team €6 per user per month
- Headscale and self-hosted NetBird each need a machine with a public address, Hetzner's floor €5.49, and a domain
- Cloudflare Load Balancing from $5 a month with monitors at least every 60 s on Pro; Hetzner LB11 €7.49, LB21 €21.49, LB31 €42.99, excluding VAT
- Neon Launch $0.106 per CU-hour and $0.35 per GB-month; Upstash pay as you go $0.20 per 100K commands, fixed 250 MB $10 a month

## [05]-[QUESTIONS]

Each line of `coverage.md` section 05, and what answers it:

| [INDEX] | [LINE]                                           | [ANSWER]                                                                           |
| :-----: | :----------------------------------------------- | :--------------------------------------------------------------------------------- |
|  [01]   | `on` required with several machines              | Derived placement of section 03.1, `on` a constraint alone                         |
|  [02]   | `network` required for placement across machines | Stated from the first machine, section 03.2                                        |
|  [03]   | Routed process refused on two machines           | Proxy on every machine with a public address, listing every replica, section 03.4  |
|  [04]   | Each record points at one machine's proxy        | One record per proxy machine, with an edge form per zone                           |
|  [05]   | Move when an instance's `on` changes             | `move` row of section 03.7                                                         |
|  [06]   | Second stream instance once kv and streams share | Gone: `kv()` has its own instance at `HEAD` (SHAPE:227)                            |
|  [07]   | Cluster refuses an environment's `on`            | One meaning under both: a node selector                                            |
|  [08]   | `servers` required                               | Derived, section 03.5 row [01]                                                     |
|  [09]   | `registry` required                              | Embedded registry, section 03.5 row [02]                                           |
|  [10]   | `ephemeral` and `expiring` rewritten             | Jobs, section 03.5 rows [03] to [05]                                               |
|  [11]   | Daemon `on` required                             | Every node, section 03.5 row [08]                                                  |
|  [12]   | `keep` values rewritten                          | Jobs for every restart value; `stop.signal` alone refused until its gate is on     |
|  [13]   | `on` and `place` turn into node constraints      | Same meaning under both values                                                     |
|  [14]   | Hosted relational, cache, stream, queue refused  | Neon and Upstash forms, section 03.6                                               |
|  [15]   | Hosted `kv()` refused                            | Upstash with eviction off                                                          |
|  [16]   | Request fields a hosted form cannot honor        | Refused by name with the vendors that hold them, a vendor's fact no form closes    |
|  [17]   | `keep` removed when an instance turns hosted     | Stays, inert and named by the plan, amending decision [172]'s refusal              |
|  [18]   | `forms` per category with two vendors            | Stands: one value per category is the stated choice                                |
|  [19]   | `host.docker.internal` under `local` alone       | Outside this topic: `local` runs apps through `exec` on this computer              |
|  [20]   | Another app's address as a setting               | `needs` key holding a process reference, decision [533], resolved per section 03.3 |

What stays open, each with the run or the choice that closes it:
- Whether TLS-ALPN-01 or HTTP-01 reaches Traefik behind a proxied record: one route on a real zone with `proxied: true`; row [01] of section 03.4's table needs neither
- How fast Cloudflare stops sending to a dead origin or Tunnel connector: two origins on a real zone, one killed under load
- Whether a container on a bridge reaches a peer's container over `tailscale0` subnet routes, and after `dockerd` and the host restart: two joined machines, a restart of each, `nc` across
- Why 5 requests failed a lost machine under `retry`: Traefik's access log in `<scratchpad>/agents/growth/balance/trial/`
- Whether the product's pgmq SQL installs and upgrades under Neon's `neon_superuser`, and Supabase's `postgres` role: one session on each free project
- What archive retention takes where pg_partman 5.5.1 is absent: the queue topic's owner, against `queue-model.md`
- Whether Aiven Valkey 9.1 and Redis Cloud accept `XACKDEL … ACKED`: one command on each free service
- How long a PgBouncer `PAUSE` cutover holds writes, and a `NOLOGIN` fence with termination for direct connections: `pg-trial.sh` again with PgBouncer 1.26.1 in front
- Whether a pgmq poll keeps a Neon Free compute awake: a free project with a 1 s poll, watched for 10 minutes
- How restarts of `tailscaled` and `dockerd` order `ts-forward` against `DOCKER-USER`, and how fast `tailscale status` marks a peer offline: two machines joined through Headscale with `--snat-subnet-routes=false`, each restarted and one stopped
- 18 subscriber on a 19 publisher: the same trial with `postgres:18` as target
- Whether Spegel serves a runtime import once its blobs carry `containerd.io/distribution.source.<name>`: `ctr content label` on each blob, then a pull from another node

## [06]-[DRAFTED_ROWS]

Rows in the form of `DESIGN.md` section 16, for the directing session:

> | [new-1] | Where no row constrains it, the engine places each thing of an environment on a machine with room for its stated memory, read from its plan or its baseline: a stateful instance or a container with a volume stays on the machine its volume is on, and a new one takes the machine with most free memory, then the first by name; process replicas stay where they run, new ones take the machine with fewest replicas of that process, then fewest in all, then the first by name, and a lowered count leaves the machine holding most, then the last by name; under `'cluster'` the same limits are requests and the engine writes its stateful choice as a node selector; replaces decisions [163] and the environment half of [159], amending [527] | Every scheduler peer treats each machine as eligible and pins state by its volume (Uncloud `constraint.go:35-45`, Nomad `feasible.go:313-322`, K3s `local-path` node affinity), Swarm filters by resources, then orders by tasks of a service and all tasks (`filter.go:32-382`, `scheduler.go:708-734`), and a plan is compared, so no shuffle enters (growth research and its second round, 2026-11-24) |

> | [new-2] | `on` of an environment, an instance, a container, or a daemon, and a `place` row's machines, are a hard constraint under both `scheduling` values, a node selector on the engine's node label under `'cluster'`, and an environment's `on` is never required | One field takes one meaning (`SHAPE.md` rule [04]), and a field valid under one value and refused under the other is a gap of a form (`BRIEF.md` section 05) (growth research, 2026-11-24) |

> | [new-3] | `replicas` leaves the process row: `place(process, { on, replicas })` of an environment states a count, one by default, and `place(process, machine)` stays its short form; replaces decision [40]'s first half and amends [527] | A count differs per environment (`local` runs one), Fly sets counts per region outside `fly.toml` and Kamal hosts per destination, and an app row that changes as its environment grows breaks decision [70] (growth research, 2026-11-24) |

> | [new-4] | An environment with machines states `network`, as it states `store`, and its machines join that tailnet in kernel TUN mode with the environment's tag, each advertising a container subnet `10.210.<index>.0/24` kept in state and accepting its peers'; the engine writes the policy's grants and `autoApprovers` through `tailscale_acl`, and each Docker network takes `trusted_host_interfaces=tailscale0`, a `DOCKER-USER` accept from it, and a `RETURN` ahead of masquerade, written again by a baseline unit; replaces decision [44] and amends [162], [190], and [258] | A trial of two Docker 29.10.1 machines reached unpublished ports by that recipe and saw the caller's own address (Uncloud `controller_linux.go:75-169`), userspace `tailscaled` holds no interface address and routes no other process out (`tailscaled.go:879-905`, `netstack.go:1798-1802`), K3s advertises pod ranges as tailnet routes the same way (`setup.go:45-48`), and a `network` first required by a second machine is a row growth adds (growth research, 2026-11-24) |

> | [new-5] | `HOST` of every `needs` key is a name the engine derives from its target's identity, a DNS label unique in its environment: on machines, one or several, a CoreDNS on each machine's subnet gateway serves zone `internal` from a hosts file the engine writes with that machine's replicas first, every container taking that resolver, search `internal`, and `ndots:1` from its first create; under `'cluster'` a Service of that name; under a hosted form the vendor's host; a release adds the new container's address and waits the file's reload and TTL before it drains the old, and `tend` drops an offline peer's lines; amends decisions [528] and [533] | DNS settings are fixed at create, so aliases on one machine would recreate every container when a second arrives, file order reaches every caller unchanged, a dead machine cost a caller 134 s, and a bare label reached CoreDNS before a local alias (growth trial and its second round, 2026-11-24) |

> | [new-6] | A routed process runs replicas on any machines: every machine with a public address runs the proxy where its environment holds a route, its service lists every replica by container address with an active health check of 2 s and 1 s, a passive check, a 1 s dial timeout, and retry on 502 and 504 for idempotent methods, and each route's name holds one record per proxy machine; replaces decision [40]'s second half and [529] | Two replicas under 400 requests failed 160 to 163 at Traefik's defaults and 0 on a crash or freeze with those settings (growth trial, 2026-11-24), and proxies that follow replicas rewrite public records at each scale, where Uncloud's Caddy runs on every machine (`caddy.go:173`, `caddyfile.go:44-58`) |

> | [new-7] | A route's certificate is the engine's: under a Cloudflare zone with records proxied, an Origin CA certificate made through Cloudflare's API; elsewhere one certificate per name ordered by ACME DNS-01 through the zone's vendor, held in the store, written to every proxy, and renewed by scheduled runs; under `'cluster'`, cert-manager with the same issuers; answers open row [165] and replaces row [02] of the presets of `DESIGN.md` section 06.3 | Two Traefik instances under HTTP-01 gave one certificate and one 403, Traefik's documentation refuses several instances on Let's Encrypt, Traefik has no ARI, Let's Encrypt allows 5 per exact set of names per 7 days, and TLS-ALPN-01 needs the CA's handshake at an origin a proxied record hides (growth trial and research, 2026-11-24) |

> | [new-8] | A machine with no public address takes a route through a Cloudflare Tunnel, one connector beside each proxy instance, where its zone is on Cloudflare, and is refused a route by name elsewhere | A Tunnel reaches any address its connector's host reaches over outbound connections, free to 1,000 tunnels and 25 replicas, sending each request to the nearest replica (Cloudflare's tunnel availability page, 2026-11-24) |

> | [new-9] | Under `'cluster'` the servers are derived: one below three machines, three from three, chosen by name and kept, every cluster started with `--cluster-init`; a lost server is replaced by the next agent by name through its unit, and a fall below three machines removes etcd members one at a time to one server; `servers` stays as an override and an even count is refused; replaces decision [165] and amends [158] | K3s converts SQLite to etcd only by a restart with `--cluster-init`, needs an odd count, promotes an agent by its unit per a maintainer, and k3sup takes the first three hosts by default (growth research, 2026-11-24) |

> | [new-10] | Under `'cluster'` no account states a registry: K3s runs `--embedded-registry` with a mirror of a name no registry holds, and the engine writes each image as a tar into `agent/images/` of two nodes and names it by digest; replaces decision [180] and the registry rows of `DESIGN.md` sections 07.4 and 09.2 | A pod on an agent pulled an image dropped on the server in 263 ms with no registry, and a runtime `ctr` import was served by nothing, since it writes no distribution source label (growth trial, 2026-11-24) |

> | [new-11] | Under `'cluster'` a container with `ephemeral()` is a Job with TTL 0 the engine deletes at session end, `expiring(t)` a Job with `activeDeadlineSeconds` whose deadline the engine raises on activity, and a `keep.restart` other than `'always'` or a stated `attempts` a Job; activity is a connection from any address but the host's own, counted from conntrack under both values; `stop.signal` is refused until `ContainerStopSignals` is on by default; replaces the lifetime half of decision [159] | Deployments and StatefulSets force `restartPolicy: Always` (`validation.go:227`), a Job's TTL removed it in 25 to 32 s, a raised deadline held a Job past its first one, and the summary API's `rxBytes` counts kubelet probes (growth trial and its second round, 2026-11-24) |

> | [new-12] | A daemon with no `on` runs on every machine of its environment, and on every node under `'cluster'`, as a unit of that host's supervisor, including machines that join later; replaces decision [155] | K3s writes no host unit but its own (`install.sh:1036-1054`), and a DaemonSet runs an image, which a daemon need not have (growth research, 2026-11-24) |

> | [new-13] | Module `zirbana/neon` holds `neon.postgres()`, a relational form at the vendor's newest major, and module `zirbana/upstash` holds `upstash.redis()`, a form of cache, stream, and kept key-value data, one database per instance; a queue on a hosted relational form is the product's pgmq SQL, installed and upgraded by the engine; an extension a form lacks is refused by name with the vendors that hold it, and `keep` and `on` of an instance that turns hosted stay inert and named by the plan; replaces decision [450] and the hosted half of [484], amending [172] and the extension-only install of `DESIGN.md` section 06.6 | Neon serves 19.0 since 2026-11-19 with pgvector, roles, a pooler, and replication both ways, Upstash documents `XACKDEL … ACKED`, ACL patterns, and no eviction by default, and no hosted 19 carries pgmq (growth research, 2026-11-24) |

> | [new-14] | A move of stored data is `move(<part>, <name>?)` under `moves` of an environment: apply starts the member's replication into the target, the first apply with no lag cuts over by the member's own switch (PgBouncer `PAUSE`, catch-up, `REFRESH SEQUENCES`, `[databases]` rewritten, `RESUME`, with `NOLOGIN` fencing direct connections; Valkey `FAILOVER`, the name repointed, `CLIENT KILL` on the source), releases apps only where a hosted form changes the host, and leaves the source stopped with its volume until the row leaves, the commit removing it removing the source; a cache takes no move | Logical replication held writes 0.82 s and Valkey's `FAILOVER` 0.94 s with consumer groups whole, a held connection kept writing to a demoted source until killed, and PgBouncer holds a name 15 s whatever its TTL (growth trials, 2026-11-24); `BRIEF.md` section 05 makes a move a declared value, so a placement change alone never moves data |

> | [new-15] | A machine's region is its vendor value's, placement spreads replicas over regions before machines, a cluster's servers sit in the region holding most machines, and residency is a second environment | etcd wants an election timeout of ten times the round trip, and every store but SeaweedFS spans regions as asynchronous replicas alone (growth research, 2026-11-24) |

Lines of `SHAPE.md` at `HEAD` that change:
- 104-105: `network` is required of an environment with machines, as `store` is, and joins every machine and its container subnet
- 112: removed
- 229: removed, with `replicas` in 181-182 and its row of section 05.3 moving to `place`
- 286-287 and 295: replaced by rows [new-11] and [new-12]
- 324-325, 329-335: replaced by rows [new-1] to [new-3], [new-6], [new-9]
- 336: stands, with `move` drawn beside it in section 03.5

Lines of `DESIGN.md` at `HEAD` that change: 145-148 and the placement rules of 04, 567-569, 584-588, 599-626, 952-954, 1130, 1211, 1215, and decisions [40], [44], [155], [158], [159], [163], [165], [172], [180], [190], [258], [450], [484], [527] to [530], and [533].

Landed code and tests that change, read at `HEAD` (`<scratchpad>/agents/growth/read-b/notes.md` section 1.3):
- `crates/resolver/src/lib.rs:156-157`, `:172-177`, `:206-208`, `:255`: the `On` and `Servers` refusals and the implied machine, replaced by derived placement
- `crates/resolver/src/lib.rs:242-257` and `crates/types/src/refusal.rs:197-198`: `By::Routed` leaves
- `crates/resolver/src/lib.rs:262-268`: `NoNetwork` leaves
- `crates/resolver/src/lib.rs:138-140`, `crates/document/src/account.rs:101-114`: `Form` gains Neon and Upstash
- `crates/document/src/app.rs:191-192`: `Process.replicas` moves to the place row
- `crates/document/src/environment.rs:36`, `:44-46`, `:361-362`: docs of `on` and `servers`, and `Unclustered`
- Tests `tests/src/placement.rs:146-158`, `:229-238`, `:317-335`, `:394-407`, `:572-586`, `tests/src/environments.rs:742-802`, `:1162-1164`, `tests/src/vendors.rs:208`, and the fixtures `environment-production` and `environment-fleet`

## [07]-[PHASES]

Work enters phases already in `STANDARD.md` section 06, each slice test-first, in the order each can be built:

| [INDEX] | [PHASE] | [SLICE]                                                                                   | [WAITS_ON]                                               |
| :-----: | :------ | :---------------------------------------------------------------------------------------- | :------------------------------------------------------- |
|  [01]   | [04]    | Derived placement, `on` as constraint, `replicas` in `place`                              | Rows [new-1] to [new-3] accepted; open rows [191], [192] |
|  [02]   | [04]    | Names of `HOST` per form, routed replicas on any machines                                 | Slice [01]                                               |
|  [03]   | [07]    | Tailnet join in the baseline, after S6: tags, subnet routes, policy, Docker network, unit | S3, S6, the restart trial of section 05                  |
|  [04]   | [07]    | CoreDNS per machine and its hosts file, before S11 creates a part                         | Slice [03]                                               |
|  [05]   | [07]    | Proxy on every public machine over every replica, engine-held certificates, in S12        | Slices [02] and [04], S4                                 |
|  [06]   | [07]    | Moves between machines for PostgreSQL and Valkey                                          | S11, S15                                                 |
|  [07]   | [10]    | Neon and Upstash forms, pgmq by SQL, refusals by extension                                | Slice [01], the pgmq trial of section 05                 |
|  [08]   | [10]    | Tunnel and Origin CA edge forms                                                           | Slice [05], the proxied trial of section 05              |
|  [09]   | [11]    | Derived servers, embedded registry, Jobs for lifetimes, daemons per node                  | Phase [11]'s K3s baseline                                |
|  [10]   | [11]    | Moves into a cluster, and spread over regions                                             | Slices [06] and [09]                                     |

- Open row [194] of `STANDARD.md` section 08 leaves with rows [new-1] to [new-15] accepted, and open row [165] with row [new-7]
- `ARCHITECTURE.md` section 09 gains four trials before their slices: subnet routes across restarts, a proxied route's challenge, the product's pgmq on Neon, and the strong fence

## [08]-[SECOND_ROUND]

Second agent, given this file and the purpose alone, attacked the draft with runs on two Docker 29.10.1 machines joined by kernel WireGuard, CoreDNS v1.15.0, Debian and Alpine callers, and two Valkey 9.2.0 servers (`<scratchpad>/agents/growth/round-two/notes.md`). What it changed:
- Names: file order reached every caller unchanged, so each machine's file now lists its own replicas first; a dead machine cost a caller 134 s and a frozen one over 200 s, so `tend` drops an offline peer's lines; a release now waits the file's reload before it drains, since two containers cannot share one fixed address
- One machine now runs CoreDNS from its first create, since DNS settings are fixed at create and Docker aliases would have recreated every container when a second machine arrived
- Tailscale recipe: `--snat-subnet-routes=false` and `--accept-routes` stated, grants naming the subnets, MTU 1280, and the policy named as the one filter between containers
- Moves: a name repoint moved no held connection, so PostgreSQL cuts over by PgBouncer `PAUSE` and `RESUME`, and Valkey kills the source's clients after the name moves
- Activity under a cluster now counts connections from outside the host, since `rxBytes` counts kubelet probes and would renew a container forever
- Proxies run on every machine with a public address, so public records follow machines and never replicas
- Placement filters machines by memory before its order, and states which replica leaves on a lowered count
- Costs: Neon Free suspends a polling queue's compute near day 17 and Upstash Free cannot hold a stream worker, so the company with no money stays self-hosted; Neon lists 19.0 with no GA label
- Servers: a replacement and a demotion rule

What it raised and this file refuses:
- Dropping the `moves` row for a move inferred from the placement change: `BRIEF.md` section 05 makes a move a declared value, and the commit that removes the row is the consent to delete the source
- `move(postgres)` as ambiguous between `api.db` and `billing.db`: both are shares of the one derived instance per category and member (decision [109]), which `move(postgres)` names

Same agent ran `docker volume prune -f` in cleanup, as did the flat-network trial before it, which removed anonymous volumes no container held, other agents' included.

Owner's ruling of 2026-11-24 changed section 03.2 before this round ended: Tailscale stays the member as decided and is built on as on its commercial plan, so an engine-held WireGuard mesh, drafted to avoid a paid tier, left the file, and no plan choice stays open.

## [09]-[UNVERIFIED]

- Unverified: the plan `cx23` and its memory at Hetzner today; the provider file of open row [51] names it, and Hetzner's server-type list settles its size
- Unverified: Cloudflare's price per extra origin and its Free-plan monitor interval; the signed-in dashboard's Load Balancing page settles them
- Unverified: memory of a joined `tailscaled` in kernel mode with peers; two joined nodes settle it
- Unverified: Hetzner LB failover time; an LB11 with two targets, one stopped under load, settles it
- Unverified: how SeaweedFS `filer.sync` resolves two writes to one path; a run of two filers settles it
- Unverified: CloudNativePG's import from a machine into a cluster; its documentation at the newest tag settles it, before a cluster form of PostgreSQL other than a StatefulSet
- Unverified: Neon's and Upstash's Terraform resources for a project and a database each; `neondatabase/terraform-provider-neon` and Upstash's provider at their newest tags settle them
- Unverified: the Rust ACME client the engine would name for DNS-01, its profile and ARI support; `research/crates.md` and the crate's source at its newest release settle it
