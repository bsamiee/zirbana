# [CLUSTER]

K3s over an environment's machines under `scheduling: 'cluster'`: its install and upgrade as operations, what each thing becomes, how Kubernetes places, keeps, and probes it, and the objects the `kubernetes` crate records.

## [01]-[CLUSTER]

Every cluster is K3s that this product installs on an environment's declared machines:
- Environments never share a cluster, since a machine sits in one environment
- `'cluster'` over one machine is valid, since K3s runs every control plane component in one process
- K3s servers need 2 cores and 2 GB of memory, and an agent 512 MB
- Nodes run every workload on K3s's embedded containerd, and Docker on a node serves sandboxes alone, so no Docker setting reaches a Pod
- No consumer meets the cluster's container runtime, and app rows never name the cluster
- Schema and engine hold `'cluster'` from the first release, and a change of `scheduling` is a move the plan derives
- Both runtimes stay on each machine until every move and release that change derives passes its `Cutover`, so no source retires before its data moves

Every cluster starts on embedded etcd with `--cluster-init`:
- Its servers are the machines of the location holding most of its machines, 3 where that location holds 3 or more, else one
- Owned machines take their `country` as their location, and those stating none count as one location of their own
- Every other machine joins as an agent
- Servers are kept by name and changed one member at a time while quorum holds
- K3s snapshots etcd to the environment's backup bucket by `--etcd-s3`, and the server token sits in the secret store
- Lost quorums restore by `--cluster-reset --cluster-reset-restore-path`
- K3s states that embedded etcd servers belong in one location, and a snapshot restores only with its original token
- Servers in one location give no regional recovery, which a second environment gives

Each node takes K3s's flags from its machine row:
- `--node-ip` and `--flannel-iface` name its tailnet address and `tailscale0`, as K3s's own `--vpn-auth` integration sets them
- `--disable traefik`, since one Gateway API implementation of the environment replaces K3s's bundled Traefik
- `--embedded-registry`, with a mirror of a name no registry holds
- `--kube-apiserver-arg` and `--kubelet-arg` each turn on `ContainerStopSignals` through `feature-gates`
- Node labels name its machine and its location, which placement and spread read

## [02]-[INSTALL]

Install and upgrade are operations of the plan graph over each node's SSH connection, as k0sctl splits them into phases:
1. Facts: each node's distribution, kernel, K3s release, and server or agent role, read into observed records
2. Validation: each existing node reachable and its ranges held, else the plan refuses naming the node, and a node the plan creates by its deferred `Read`
3. Install: servers first, the first with `--cluster-init`, then each agent with the server token, each by K3s's install script at a pinned release
4. Upgrade: one node at a time, servers first, each cordoned, drained, upgraded, and uncordoned once its node reports `Ready`

- Each node's upgrade is an operation with its own `Gate`, so an interrupted upgrade resumes at the first node with no outcome
- Drains honor each workload's disruption, and a drain past its stop bound fails its operation and blocks every later node
- K3s's release is the catalog's pin, and a release raising it upgrades every node in the plan that shows it
- No upgrade controller runs inside the cluster, so every upgrade is a plan a merge approves

## [03]-[WORKLOADS]

What each thing becomes under `'cluster'`:

| [INDEX] | [THING]                                                        | [BECOMES]                                                       |
| :-----: | :------------------------------------------------------------- | :-------------------------------------------------------------- |
|  [01]   | Process, or container restarting always with a stable lifetime | Deployment, or StatefulSet with a volume                        |
|  [02]   | Row with no `replicas`                                         | DaemonSet, one copy per node `on` admits                        |
|  [03]   | Container restarting on failure with an `attempts` count       | Job, `restartPolicy: OnFailure`, `backoffLimit` of `attempts`   |
|  [04]   | Any other container                                            | Pod with no controller, `restartPolicy` from its `keep.restart` |
|  [05]   | Part instance                                                  | Its member's `cluster` form                                     |
|  [06]   | `once` task                                                    | One Job with no retry of its own                                |
|  [07]   | Daemon                                                         | Node's systemd unit, written over SSH, every field honored      |

- Pods with no controller keep their identity, start, deadline, and last state in the engine's record
- Counted Jobs take `completions` and `parallelism` of 1, `podReplacementPolicy: Failed`, and no `ttlSecondsAfterFinished`
- `Failed` replacement waits for a pod to end before its next, and no TTL deletes the record the engine reads
- Kubernetes states a Job of one completion can still start its program twice, so a task's correctness rests on its `ZIRBANA_RELEASE` and `ZIRBANA_ATTEMPT`
- Sandboxes hold no environment, so a sandbox `on` a node runs under that node's Docker beside K3s, an isolated container and never a workload
- Kubernetes holds no restore and gVisor's containerd shim no checkpoint, so Docker's checkpoint under `runsc` is the one pause a sandbox takes
- Its creation installs Docker on the node as on a machine, its `daemon.json` adding `ip-forward-no-drop`, so Docker leaves the `FORWARD` policy pods use
- K3s's containerd answers at `/run/k3s/containerd/containerd.sock`, and Docker at `/var/run/docker.sock` with its own containerd at `/run/containerd`
- Docker's chains (`DOCKER`, `DOCKER-USER`) sit beside kube-proxy's `KUBE-*` and flannel's `FLANNEL-*`, written through the baseline's one iptables backend
- Docker's `default-address-pools` sit outside `10.192.0.0/10`, so no sandbox bridge meets a node's pod or service range
- Restore is Docker's start with `checkpoint=<name>`, which bollard's `StartContainerOptions` cannot carry, since Docker's specification omits that parameter
- Engine sends that one request over its own Docker transport through `hyper`'s `client::conn::http1`, decoding the answer by its status at the boundary
- Trial: a sandbox on a K3s node runs, pauses, and restores while every Pod keeps its networking, which holds both runtimes' rules apart
- Housekeeping on each node deletes a Pod of that node past its deadline, and an ephemeral one at its session's end, through the Kubernetes API
- It calls as that node's kubelet, which NodeRestriction lets delete Pods bound to its own node, so no node holds another credential
- Renewal of an expiring Pod counts bytes it received from any address but its node's, read from conntrack accounting
- Node baselines turn conntrack accounting on by `nf_conntrack_acct`
- Kubelet probes reach a Pod from its node's address, so leaving that address out keeps the meaning of activity under both values of `scheduling`
- Pods take `activeDeadlineSeconds` once and can then only lower it, so a renewed deadline sits in the engine's record and housekeeping, as under Docker
- Daemons stay a systemd unit, since each has a command and no image and a K3s node runs systemd
- Daemons a `place` row places run on each node that row names, and one no row places runs on every node, nodes joining later included
- Stateful instances take no storage class: each claim binds the `local` PersistentVolume of its project on its recorded node
- Those volumes hold node affinity to their recorded node and their project limit as capacity
- K3s's local-path provisioner ignores a claim's capacity, so no provisioner makes them

## [04]-[PLACEMENT]

Under `'cluster'` Kubernetes places, from the one requirements model the engine writes into each pod:

| [INDEX] | [REQUIREMENT]          | [KUBERNETES_FORM]                                                                                            |
| :-----: | :--------------------- | :----------------------------------------------------------------------------------------------------------- |
|  [01]   | Stated resources       | `resources.requests`, `limits.memory` at the request, measured writes as ephemeral storage                   |
|  [02]   | GPUs                   | `nvidia.com/gpu` limit and `runtimeClassName: nvidia`                                                        |
|  [03]   | Spread                 | `topologySpreadConstraints`, `maxSkew: 1`, `DoNotSchedule`, `nodeTaintsPolicy: Honor`, hostname and location |
|  [04]   | `on`                   | Required node affinity, `In` over the machine label of each machine it names                                 |
|  [05]   | Stateful machine       | Node selector on the machine label of the recorded machine, and its volume's node affinity                   |
|  [06]   | Which replica leaves   | `controller.kubernetes.io/pod-deletion-cost` from the lowered-count order                                    |
|  [07]   | What the scheduler did | Each pod's node read back and recorded as observed                                                           |

- Spread constraints bound feasibility and fix no node, so the scheduler's choice is an observation and never a wanted field
- Stateful bindings keep their node selector, so a stateful instance moves only by a move the plan derives
- `plan` prints the node the scheduler chose for each running pod, and `pending` for one it has not placed
- `NodeResourcesFit` reads allocatable capacity and requests, and Kubernetes's default spread constraints are soft with skews of 3 and 5
- Unset `nodeTaintsPolicy` counts a lost node as a domain holding none, so an evicted replica stays pending under `DoNotSchedule`
- Root filesystems keep the kubelet's `imagefs.available` threshold of 15 percent, below which the kubelet evicts pods

## [05]-[KEEP]

Kubernetes 1.37.3's own source decides which `keep` values a cluster holds:
- Workload controllers refuse any pod `restartPolicy` but `Always`, and a Pod with no controller takes `Always`, `OnFailure`, or `Never`
- `ContainerRestartRules`, beta and on by default since 1.35, adds a container-level `restartPolicy` and exit-code rules whose one action is `Restart`
- Job controllers sum the `restartCount` of a running Job's containers under `restartPolicy: OnFailure`, and fail the Job once that sum reaches `backoffLimit`
- Failed Jobs end their pods, so `backoffLimit` of `attempts` stops a container after as many restarts as Docker's `MaximumRetryCount`
- `podFailurePolicy` needs `restartPolicy: Never`, and `restartPolicyRules` match exit codes with no count, so neither bounds `attempts`
- `ContainerStopSignals` is alpha and off by default at 1.37.3, and a Pod's `lifecycle.stopSignal` needs it on at the API server and every kubelet, and a non-empty `os.name`
- K3s's containerd, `v2.3.7-k3s1`, sends the CRI stop signal a container states, else its image's

What each field becomes:

| [INDEX] | [FIELD]    | [CLUSTER_FORM]                                                                                        |
| :-----: | :--------- | :---------------------------------------------------------------------------------------------------- |
|  [01]   | `start`    | `'boot'` on apply, `'manual'` a workload at zero replicas or a Pod left uncreated                     |
|  [02]   | `restart`  | `'always'` a workload controller, `'never'` and `'on-failure'` a Pod with that `restartPolicy`        |
|  [03]   | `attempts` | Count as a Job's `backoffLimit`, `'unlimited'` a workload or Pod with no bound                        |
|  [04]   | `ready`    | Startup probe bounded by `within`, and a readiness probe                                              |
|  [05]   | `stop`     | `within` as `terminationGracePeriodSeconds`, `signal` as `lifecycle.stopSignal` with `os.name: linux` |

- `'login'` on a container is refused under both values of `scheduling`, since a machine holds no person's session
- Daemons under a cluster keep every field, a systemd unit on their node
- `apply` waits on a rollout's progress, and a Deployment's `Progressing` condition with reason `ProgressDeadlineExceeded` fails its `Gate`

## [06]-[READINESS]

Kubelets run every probe, and the engine reads their outcome and never probes a pod itself:

| [INDEX] | [READY]    | [PROBE]                                                                         |
| :-----: | :--------- | :------------------------------------------------------------------------------ |
|  [01]   | `{ http }` | `httpGet` at the pod address, 200 to 399 passing, a same-host redirect followed |
|  [02]   | `{ tcp }`  | `tcpSocket`, passing on a connect                                               |
|  [03]   | `{ exec }` | `exec` inside the container, passing on exit 0                                  |
|  [04]   | `'notify'` | Refused, since a pod holds no systemd                                           |
|  [05]   | Absent     | No probe: a container with no readiness probe is ready once started             |

- Startup probes take `periodSeconds` 1 and `failureThreshold` of `within` in whole seconds, so a start gets `within` before its container restarts
- Readiness probes take Kubernetes's defaults, `periodSeconds` 10 and `failureThreshold` 3
- Failed startup probes restart their container under its pod's `restartPolicy`
- `Gate` reads each pod's `ContainersReady` and `Ready` conditions, and a workload's `Progressing` condition
- `httpGet` follows a redirect to its own host and judges where it lands, where a Docker probe passes on the 3xx itself, which `plan` names under `'cluster'`

## [07]-[OBJECTS]

Cluster objects are records of the `kubernetes` crate, written through `kube` and its `k8s-openapi` feature `v1_37`:
- Every write is a server-side apply under the stable field manager `zirbana`, and no write forces ownership unless a plan states it
- Fields another manager owns refuse the write by its conflict, which the plan names with each field and its manager
- Observation reads the live object, and a server-side apply dry-run under that manager renders the wanted object as the API server would store it
- Diff compares both, so a cluster object's diff stays pure like every other kind
- Each mutation carries its object's `resourceVersion` and UID as preconditions, read immediately before it
- Objects carry `zirbana.backend` and `zirbana.environment` labels, the ownership mark a list reads them back by
- Kubernetes answers `429` with `Retry-After`, which holds the cluster endpoint's limiter until the time it names

Images reach nodes with no registry stated:
- Engine writes each image as an archive into `agent/images/` of up to 2 nodes, and the embedded registry serves it to every other node
- Every image a kept release names is kept as an archive by digest in the environment's backup bucket
- Engine writes an image from that archive to a node whenever no node holds it
- Images `ctr images import` loads take no `containerd.io/distribution.source` label, so the embedded mirror serves archives in `agent/images/` alone
- Signed pulls of a row's image are a Secret of type `kubernetes.io/dockerconfigjson` holding its host's entry, named by that workload's `imagePullSecrets`
- Catalog workloads name no pull Secret, and K3s's embedded registry serves a signed image to other nodes with no credential

Parts a cluster holds beside K3s, each in the cluster baseline:
- One Gateway API implementation per environment, Traefik's Kubernetes Gateway provider by default, in place of K3s's bundled Traefik
- Each self-hosted host's certificate is the one the engine orders by DNS-01, written as a Secret, so no certificate controller runs in a cluster
- K3s's own CoreDNS answers names under `internal` from the engine's `coredns-custom` ConfigMap
- NVIDIA's device plugin on GPU nodes, advertising `nvidia.com/gpu`, beside the `nvidia` RuntimeClass K3s writes once it finds NVIDIA's runtime
