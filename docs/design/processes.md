# [PROCESSES]

Processes run continuously, tasks end with a result and daemons run under a host supervisor. Docker, Kubernetes and hosted compute supply the workload operations they can honor.

Use the [definition model](../../crates/definition/project/README.md), [Docker package](../../crates/containers/docker/README.md) and [supervisor package](../../crates/hosts/service-manager/README.md) for current fields and operations. The [current stop policy](../../crates/definition/project/app/process.rs) takes `signal` and `within`. Deployments run workloads on Docker Engine. Kubernetes, hosted compute, scheduled tasks, a separate drain budget and sandboxes follow the target contract below.

## [01]-[DECLARATIONS]

| [INDEX] | [APP_PROCESS_FIELD]      | [DEFAULT]              | [EFFECT]                                                       |
| :-----: | :----------------------- | :--------------------- | :------------------------------------------------------------- |
|  [01]   | `entry`                  | Image or source entry  | Executable and arguments                                       |
|  [02]   | `port`                   | Source default or none | Listener exposed as `PORT`, if present                         |
|  [03]   | `keep.ready`             | Image check or start   | HTTP, TCP or command readiness                                 |
|  [04]   | `keep.stop.signal`       | Image signal or `TERM` | First signal during shutdown                                   |
|  [05]   | `keep.stop.within`       | Ten seconds            | Time to exit before forced termination                         |
|  [06]   | `run`                    | `continuous`           | `release` runs at release, `{ seed: 'db' }` for a new database |
|  [07]   | `memory`, `cpus`, `gpus` | Unspecified            | Memory, processor and accelerator requests                     |

Run a queue handler as an app process. Give it an entry and receiver access. A worker that serves no HTTP traffic needs no route. A daemon's `command` runs under the host supervisor with its own start and restart policies. Named environments reserve `outbox-relay` for PostgreSQL delivery and `backup` for scheduled archives, and `daemon status` reads both by these names. App code talks to the service a daemon exposes through its native protocol.

Set the copies of a continuous process with `place(process, { replicas: 2 })` in TypeScript or `place(process, replicas=2)` in Python. `replicas: 'each'` runs one copy on each eligible machine. One copy runs without `replicas`.

Remaining work covers scheduled app tasks, process volume mounts and separate traffic drain budgets. Record output and exit status with the workload identity.

Docker Engine repeats a command probe, or the image's own check, for as long as the container runs. HTTP and TCP probes run while a container starts, and a later apply asks no more once the app's release completed. Containers outside apps and local runs are asked at every run. State a command, or monitoring, to notice an app that hangs after days. A process with one copy on a machine is reached by its container name, which moves to the new container within milliseconds. Its predecessor keeps accepted connections for up to `keep.stop.within` before the stop signal.

## [02]-[COMPUTE]

| [INDEX] | [COMPUTE]            | [PROCESS]                 | [TASK]                           |
| :-----: | :------------------- | :------------------------ | :------------------------------- |
|  [01]   | Docker Engine        | Container                 | Container                        |
|  [02]   | Kubernetes           | Deployment or StatefulSet | Job, or CronJob under its policy |
|  [03]   | ECS on Fargate       | ECS service               | ECS task                         |
|  [04]   | Cloud Run            | Service or worker pool    | Job                              |
|  [05]   | Azure Container Apps | Container app             | Job                              |
|  [06]   | App Platform         | Service or worker         | Job                              |

Planning maps the declared command, replica count, ports, probes, stop budgets, limits, volumes and runtime credentials to the supplier's operations. A processor count can be both a placement request and a limit. Omitted limits stay visible as unbounded where supported. A setting the supplier cannot enforce is reported with its value and supplier. Host programs and their supervisors need explicit host access.

## [03]-[READINESS_AND_HANDOVER]

Observe the new replica's readiness at the address intended for its callers. A process can be started, ready, unready or terminal. Startup gives a separate budget from periodic readiness and liveness. Readiness controls traffic. Liveness can trigger a restart. The exact object and observed result survive an interrupted controller. Use native status and events where the runtime exposes them.

- New replicas start before old ones stop when port, device and volume ownership allows concurrent service
- Apply supported in-place updates to a running replica. A change of image, command, mounts or effective startup environment prepares a replacement
- With an exclusive attachment, the plan names the required stop and interruption before start
- Planned traffic draining stops new requests to a leaving replica and allows existing requests to finish within the drain budget
- Send the configured or image-defined stop signal, wait up to `keep.stop.within` and terminate any process left running
- Recover candidate, predecessor and live route identities after an interrupted switch before removing either workload
- Count consumers still receiving traffic until the dataplane or endpoint applies the route change

Ready processes can consume jobs. Worker shutdown stops leasing and reconciles outstanding deliveries. Applications own protocol-specific reconnects and resumable reads. [Job delivery](jobs-and-streams.md) · [Route behavior](routes.md)

## [04]-[TASKS]

Release task identity joins release and task. Seed identity joins the task and new database generation. Schedules identify each due time and retain missed-run and overlap policy. Each invocation receives an attempt identity. Record a result or native handle before deleting a completed workload.

Tasks with uncertain exit can repeat only under a defined repeat guarantee. A lost seed container does not establish a failed transaction. Failed release tasks leave predecessor workloads serving where still compatible. Rollback does not reverse release task side effects. Desired schema belongs to the [database contract](postgresql.md). Seeds and release tasks own application data changes separately.

## [05]-[HOST_SUPERVISORS]

| [INDEX] | [CONCERN]   | [SYSTEMD]                        | [LAUNCHD]                          |
| :-----: | :---------- | :------------------------------- | :--------------------------------- |
|  [01]   | Arguments   | `ExecStart` with native escaping | `ProgramArguments`                 |
|  [02]   | Scope       | User or system units             | LaunchAgents or LaunchDaemons      |
|  [03]   | Restart     | `Restart` and start limits       | `KeepAlive` and supervisor support |
|  [04]   | Schedule    | Service and timer                | Calendar interval or owned timer   |
|  [05]   | Observation | Journal and service properties   | Job status and output files        |

Supervisors own installed definitions, start policies and process state independently. Report which changed and name the native limits and scheduling rules. Resolve commands using the target supervisor's program search path. User scope follows the target session model. Inventory programs installed by the engine for update or removal.

Plans read each unit and its program on the host. A change states whether the process runs, which settings and variables differ, and the digest of the installed program. A daemon that matches its declaration is no change, whatever its record says. A daemon that nothing declares any more is listed as removed. The outbox relay and the backup timer of a machine are read the same way. When files of others override a unit, the plan names them before anything runs.

Daemon status reports installed units in user and system scopes on reachable machines. Named requests include machines that remain in deployment state. Restart requires one matching unit and returns the supervisor's acknowledgement. Select a machine to restrict either operation. Use status after restart to observe the new process.

## [06]-[SANDBOXES]

Sandbox requests state image, isolation, limits, lifetime and outbound access. Self-hosted gVisor and Kata and hosted E2B, Modal and Daytona implement supported operations. Suppliers describe execution, network and snapshot boundaries. Untrusted workloads requiring stronger isolation need a compatible sandbox.

- Start, execute, inspect, renew and stop a sandbox by its logical identity and native handle
- Keep host credentials, privileged sockets and other sandboxes outside its filesystem and network
- Preserve state on pause, snapshot and resume where supported
- Report configured expiry and the supplier's latest possible expiry
- Warm capacity provides isolated sandboxes for one request each. Reuse begins with a fresh instance or a known clean snapshot
- At expiry release compute and retain or remove snapshots under their own data policy
