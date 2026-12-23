# [PROCESSES]

Processes run until stopped, tasks run to completion, containers run an existing image and daemons run a host program. Fields mean the same on every supplier.

## [01]-[FIELDS]

```ts
const api = app('api', node('./apps/api'), {
    resources: { db, jobs: receive(jobs) },
    processes: {
        web: {
            command: ['node', 'dist/server.js'],
            port: 8080,
            ready: { http: '/health' },
            stop: { drain: '30s', timeout: '20s' },
            memory: '512MiB',
        },
        worker: { command: ['node', 'dist/worker.js'], replicas: 2 },
    },
    tasks: {
        migrate: { command: ['node', 'dist/migrate.js'], on: 'release' },
        seed: { command: ['node', 'dist/seed.js'], on: db },
        reconcile: { command: ['node', 'dist/reconcile.js'], schedule: '0 3 * * *' },
    },
});
```

| [INDEX] | [FIELD]                  | [DEFAULT]                        | [MEANING]                                            |
| :-----: | :----------------------- | :------------------------------- | :--------------------------------------------------- |
|  [01]   | `command`                | Start command of its source      | Argument list, run with no shell                     |
|  [02]   | `port`                   | None, and no route               | `PORT` holds it. App code listens on every interface |
|  [03]   | `ready`                  | Ready once started               | `{ http }`, `{ tcp }` or `{ command }`               |
|  [04]   | `restart`                | `'always'`                       | `'on-failure'` with an optional count, or `'never'`  |
|  [05]   | `stop`                   | Image's signal, `timeout: '10s'` | `drain` before the signal, `timeout` after it        |
|  [06]   | `replicas`               | 1                                | Count, or `{ min, max, cpu }`                        |
|  [07]   | `memory`, `cpus`, `gpus` | Unlimited, and named in the plan | Hard limits. Swap equals memory                      |
|  [08]   | `volumes`                | None                             | Name to path. One replica holds each volume          |

## [02]-[SUPPLIERS]

`services.compute` chooses who runs them. Omitted, Docker Engine on the environment's machines does.

| [INDEX] | [COMPUTE]                        | [PROCESS]   | [NO_PORT]           | [TASK]               | [STOP_LIMIT]                    |
| :-----: | :------------------------------- | :---------- | :------------------ | :------------------- | :------------------------------ |
|  [01]   | Docker on machines               | Container   | Container           | Container            | None                            |
|  [02]   | K3s, EKS, GKE, AKS, DigitalOcean | Deployment  | Deployment          | Job, CronJob         | None                            |
|  [03]   | `aws.fargate()`                  | ECS service | ECS service         | `RunTask`, Scheduler | 120 seconds                     |
|  [04]   | `google.cloudRun()`              | Service     | Worker pool         | Job, Cloud Scheduler | 10 seconds, fixed               |
|  [05]   | `azure.containerApps()`          | App         | App with no ingress | Job                  | `terminationGracePeriodSeconds` |
|  [06]   | `digitalocean.appPlatform()`     | Service     | Worker              | Job                  | 600 seconds                     |

Planning refuses a field its supplier lacks, naming both: `gpus` on Fargate and App Platform, `volumes` on App Platform, a longer `stop.timeout` than its limit.

## [03]-[READINESS]

- HTTP checks pass on a status below 400 without following a redirect. TCP checks pass on an accepted connection, commands on exit status 0
- Checks dial the address other containers use. A server bound to loopback inside its container never passes
- On Docker each check is a native health check (`HEALTHCHECK` fields of the create request) running a static prober mounted read-only
- Machine agents read `health_status`, `die` and `exec_die` events, with no polling
- Failing before `within` keeps the container for its logs, blocks its dependents alone and reports the last output and exit status
- Exiting with no restart due fails readiness at once
- `within` (60 seconds) bounds a start. Later checks take `every` (10 seconds), `timeout` (1 second) and `failures` (3), Kubernetes' defaults
- Replicas failing `failures` checks in a row leave every proxy and restart
- Hosted compute receives the check as its own probe: target group check, Cloud Run startup and liveness probe, Kubernetes readiness probe

## [04]-[STOP]

1. Every proxy drops the replica, and open requests finish for `drain`
2. Process receives its stop signal and closes its long connections itself
3. Process is killed after `timeout`

Images keep their own signal. A stated `SIGTERM` would turn PostgreSQL's fast shutdown into one waiting on every client.

## [05]-[TASKS]

- Runs receive `RELEASE_ID` and `TASK_ATTEMPT`, happen at least once and are never reversed by a rollback
- Release tasks (`on: 'release'`) run before processes are replaced and suit Prisma, Drizzle, Alembic, EF Core and Django migrations
- Database tasks (`on: db`) run once per database the engine creates, recorded under that database's identity
- Schedules are five-field cron expressions in UTC, or `{ cron, zone }` under daylight saving rules. One run is active at a time
- Exit status and output are recorded before the container is removed. A failed release task ends the release with old processes serving

## [06]-[CONTAINERS_AND_DAEMONS]

```ts
environment('production', {
    machines: [box],
    containers: [container('metabase', { image: 'metabase/metabase:v1', port: 3000, volumes: { data: '/data' } })],
    daemons: [daemon('exporter', { command: ['node_exporter'], file: './bin/node_exporter', on: box, limits: { memory: '128MiB' } })],
});
```

Containers take process fields. Daemons default to `restart: 'on-failure'`, system scope on a machine and user scope on a laptop.

| [INDEX] | [FIELD]    | [SYSTEMD]                                       | [LAUNCHD]                                          |
| :-----: | :--------- | :---------------------------------------------- | :------------------------------------------------- |
|  [01]   | `command`  | `ExecStart=:`, `%` doubled                      | `ProgramArguments`                                 |
|  [02]   | `scope`    | `/etc/systemd/system`, `~/.config/systemd/user` | `/Library/LaunchDaemons`, `~/Library/LaunchAgents` |
|  [03]   | `env`      | `EnvironmentFile=`, mode 0600                   | `EnvironmentVariables`, file mode 0600             |
|  [04]   | `restart`  | `Restart=`, `StartLimitBurst=`                  | `KeepAlive`                                        |
|  [05]   | `schedule` | Timer, `Persistent=true`                        | `StartCalendarInterval`                            |
|  [06]   | `limits`   | `MemoryMax=`, `CPUQuota=`, `LimitNOFILE=`       | Engine's `supervise` parent process                |
|  [07]   | `after`    | `After=`, `Wants=`                              | Engine's `supervise` parent process                |
|  [08]   | Output     | Journal                                         | File truncated in place                            |

- Programs resolve along the supervisor's search path while planning. Uploads go to `/usr/local/sbin`, which SELinux lets systemd run
- Lingering is never enabled, as it turns each login daemon into a boot daemon
- Daemons in user scope run while their user has a session, on a machine as on a laptop
- Working folders in Documents, Desktop and Downloads are refused on a Mac, which closes them to daemons
- Replacement under launchd waits for its label to leave, as `launchctl bootout` returns before a job ends

## [07]-[SANDBOXES]

```ts
resources: { runs: sandboxes({ image: 'python:3.15-slim', expires: '1h', egress: ['pypi.org'], warm: 5 }) }
```

| [INDEX] | [SUPPLIER]            | [ISOLATION]                                   | [LIMIT]                                              |
| :-----: | :-------------------- | :-------------------------------------------- | :--------------------------------------------------- |
|  [01]   | `selfHosted.gvisor()` | User-space kernel `runsc`, no `/dev/kvm`      | Restores into the container that made the checkpoint |
|  [02]   | `selfHosted.kata()`   | Virtual machine per sandbox, needs `/dev/kvm` | Nested virtualization on rented machines             |
|  [03]   | `e2b.sandboxes()`     | Virtual machine                               | 24 hours running, longer through a pause             |
|  [04]   | `modal.sandboxes()`   | Virtual machine or gVisor                     | 24 hours                                             |
|  [05]   | `daytona.sandboxes()` | Container or virtual machine                  | Pause on virtual machines alone                      |

Sandboxes have no outgoing network beyond `egress`, no engine socket and no credential. Accepted connections and `exec` renew `expires`. At its deadline a sandbox pauses with memory and files where its supplier can, else it is removed. `warm` keeps that many paused ones ready.

## [08]-[CHANGES]

| [INDEX] | [EVENT]                                   | [EFFECT]                                                                          |
| :-----: | :---------------------------------------- | :-------------------------------------------------------------------------------- |
|  [01]   | Limit, restart rule changed               | Updated in place. Docker clears no limit, and removing one replaces the container |
|  [02]   | Image, command, variable or mount changed | New container is started and ready before the old one stops                       |
|  [03]   | Host port or single volume held           | Old container stops first. Plan prints the interruption                           |
|  [04]   | Compute supplier changed                  | New supplier serves before routes move, then the old one is removed               |
|  [05]   | Client lost during replacement            | Labels name the predecessor. Next run finishes or restores it                     |
|  [06]   | Unit file edited by hand                  | Bytes on disk differ, `drift` reports the file, `apply` rewrites it               |
|  [07]   | Declaration removed                       | Drain, stop, remove. Volumes stay listed until their removal is approved          |
