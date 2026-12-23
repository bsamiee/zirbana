# [CLUSTERS_AND_REGIONS]

Workloads on Kubernetes and hosted compute, automatic scaling, copies in more than one region, cells, and residency.

## [01]-[DEFINITION]

```ts
environment('production', {
    machines: [one, two, three],
    services: { compute: k3s() },
    overrides: [override(api, { processes: { web: { replicas: { min: 2, max: 20, cpu: 0.6 } } } })],
});

const frankfurt = region('frankfurt', { accounts: [aws.account('eu', { region: 'eu-central-1' })] });
const virginia = region('virginia', { accounts: [aws.account('us', { region: 'us-east-1' })], replicaOf: frankfurt });

environment('global', {
    regions: [frankfurt, virginia],
    services: { compute: aws.eks(), postgres: aws.rds({ class: 'db.m8g.large' }) },
});

environment('eu-tenants', { domain: 'eu.studio.dev', residency: 'eu', machines: [paris] });
```

## [02]-[COMPUTE]

| [INDEX] | [SUPPLIER]                                                      | [RUNS]                   | [BOUND]                       |
| :-----: | :-------------------------------------------------------------- | :----------------------- | :---------------------------- |
|  [01]   | `docker()`, the default                                         | Containers on machines   | Machine capacity              |
|  [02]   | `k3s()`                                                         | K3s on the same machines | 2 cores and 2 GB for a server |
|  [03]   | `kubernetes({ context })`                                       | Any existing cluster     | Its own access rules          |
|  [04]   | `aws.eks`, `google.gke`, `azure.aks`, `digitalocean.kubernetes` | Hosted cluster           | Node pools, or GKE Autopilot  |
|  [05]   | `aws.fargate`                                                   | ECS tasks                | 32 vCPU and 244 GB a task     |
|  [06]   | `google.cloudRun`                                               | Revisions                | Requests up to 60 minutes     |
|  [07]   | `azure.containerApps`                                           | Revisions                | Requests up to 240 seconds    |
|  [08]   | `digitalocean.appPlatform`                                      | Components               | One region per app            |

- Apps, routes and `overrides` read the same on each. Planning refuses a route `timeout` or size past a supplier's bound
- Changing `compute` starts copies on the new supplier, moves routes, then stops old ones. Services with data move by their own transfer

## [03]-[K3S]

1. Read each machine's kernel, K3s release and role, and measure round trips between machines
2. Start 3 servers with embedded etcd where round trips stay under 100 ms, else 1. Etcd's 1000 ms election timeout needs 10 round trips
3. Join every other machine as an agent, with `--node-ip` on the private network
4. Upgrade one node at a time, servers first: cordon, drain, install, wait for `Ready`, uncordon

- `--disable traefik` leaves the proxy to `ingress`. `--embedded-registry` passes images between nodes without a registry account
- Etcd snapshots go to the backup destination, each with its server token, and restore with no other
- Interrupted upgrades resume at the first unfinished node
- Clusters keep running while 2 of 3 servers answer. Losing quorum restores the newest snapshot with `--cluster-reset`

## [04]-[WORKLOADS]

| [INDEX] | [DECLARED]       | [KUBERNETES]                                                                            |
| :-----: | :--------------- | :-------------------------------------------------------------------------------------- |
|  [01]   | Process          | Deployment per release that the engine scales, StatefulSet with a volume                |
|  [02]   | Task             | Job with one completion. Tasks can start twice and receive release ID and attempt       |
|  [03]   | Daemon           | Unit on a K3s node, refused on a hosted cluster                                         |
|  [04]   | `memory`, `cpus` | Requests, with the memory limit equal to its request                                    |
|  [05]   | `gpus`           | `nvidia.com/gpu` and `runtimeClassName: nvidia`                                         |
|  [06]   | `on`             | Required node affinity                                                                  |
|  [07]   | Copies           | Spread over location and host, `maxSkew: 1`, `DoNotSchedule`, `nodeTaintsPolicy: Honor` |
|  [08]   | `stop`           | `preStop` sleep for drain, then `terminationGracePeriodSeconds`                         |
|  [09]   | Stateful service | `local` volume on its recorded node, or the hosted cluster's storage class              |

- Writes are server-side applies under field manager `zirbana`. Fields of another manager stop the plan with its name
- Differences compare the live object with a dry run, which includes API server defaults
- Schedulers choose nodes, and `inventory` reports the choice as observed

## [05]-[SCALING]

- Targets are `cpu`, `memory`, `requests` and `queue`. Copies become `ceil(current × measured ÷ target)`, the Horizontal Pod Autoscaler's formula
- Defaults are its own: a reading every 15 seconds, 10% tolerance, and the highest result of 300 seconds before removing copies
- Controllers apply it on machines, and suppliers with their own autoscaler receive the same numbers
- `min: 0` stops idle processes. Proxies hold the next request while one starts, within its route's `timeout`
- `count: { min: 2, max: 10 }` on a rented machine adds one when a copy finds no room, and removes the emptiest after that delay
- Limits are `max` and account quota. Copies with no room under both are reported as pending

## [06]-[REGIONS]

| [INDEX] | [ROUTING]                                                           | [CHOOSES]                         | [LEAVES_A_LOST_REGION] |
| :-----: | :------------------------------------------------------------------ | :-------------------------------- | :--------------------- |
|  [01]   | Own proxies with DNS records                                        | Any region                        | After the record's TTL |
|  [02]   | `aws.route53`, `azure.trafficManager`                               | Lowest latency with health checks | After the record's TTL |
|  [03]   | `google.loadBalancer`, `azure.frontDoor`, `cloudflare.loadBalancer` | Nearest healthy region            | Without a DNS change   |

- Regions run every app. `replicaOf` makes its databases read replicas, and writes go to the primary's region
- Queues, schedules and seeds run beside the primary alone. Buckets replicate one way
- `zirbana run evacuate production frankfurt` stops writes there, waits for a replica to reach the last position, promotes it, then moves routes
- With a region unreachable, plans state the replica's lag as loss and wait for a person. Old primaries return as replicas
- New regions receive images, data and proxies before their first route. Removed ones drain first and keep their data

## [07]-[CELLS_AND_RESIDENCY]

- Cells are environments with the same apps and their own stores, credentials and domain. Product data decides which tenant uses which
- Releases advance through `environments` in order, and a failed cell stops the ones after it
- `residency` is `eu` or an ISO 3166-1 alpha-2 code. Machines, stores, replicas, backups, trial restores, mail and telemetry must lie inside
- Providers offering a hint without a guarantee are refused. R2 guarantees `eu` through its jurisdiction setting, and its location hints do not count
- Owned machines state `country`. Hosted runners outside the jurisdiction never receive its data
- State holds no customer data and has no residency
- Changing `residency` plans a move for every store outside it
