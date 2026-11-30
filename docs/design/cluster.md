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
- Its servers are 3 machines whose mutual tailnet round trips, measured at the facts phase, stay under 100 ms, else one
- Election timeouts of etcd, 1000 ms by default, need 10 times the round trip, and no country or region proves one, so the engine measures it
- Of such sets it takes the one in the location holding most of its machines, and with none it takes that location's first machine by name
- Every other machine joins as an agent
- Servers are kept by name and changed one member at a time while quorum holds
- K3s snapshots etcd on each server's own disk, and each server's housekeeping copies each new snapshot into the environment's backup bucket
- `--etcd-s3` speaks S3 alone, so the engine's own client for the backup vendor copies them, and every backup vendor holds them, Azure Blob among them
- Lost quorums restore by `--cluster-reset --cluster-reset-restore-path` of a snapshot the engine copies onto the server from the bucket
- K3s states that embedded etcd servers belong in one location, and a snapshot restores only with its original token
- Server tokens sit in the secret store, and a rotated one stays there until no kept snapshot was taken under it
- Servers in one location give no regional recovery, which a second environment gives

Each node takes K3s's flags from its machine row:
- `--node-ip` and `--flannel-iface` name its tailnet address and `tailscale0`, the values K3s's own `--vpn-auth` integration sets
- No node takes `--vpn-auth`, since it runs `tailscale up` with a key of its own over the baseline's join
- `--disable traefik`, since one Gateway API implementation of the environment replaces K3s's bundled Traefik
- `--embedded-registry`, with a mirror of a name no registry holds
- `--kube-apiserver-arg` and `--kubelet-arg` each turn on `ContainerStopSignals` through `feature-gates`
- Node labels name its machine and its location, which placement and spread read
- Location is a rented machine's region, an owned machine's `country`, else the machine's own name, since `DoNotSchedule` filters out a node lacking the label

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

| [INDEX] | [THING]                                                  | [BECOMES]                                                              |
| :-----: | :------------------------------------------------------- | :--------------------------------------------------------------------- |
|  [01]   | App process                                              | ReplicaSet per release the engine scales, or StatefulSet with a volume |
|  [02]   | Container restarting always with a stable lifetime       | Deployment, or StatefulSet with a volume                               |
|  [03]   | Such a process or container with no `replicas`           | DaemonSet, one copy per node `on` admits                               |
|  [04]   | Container restarting on failure with an `attempts` count | Job, `restartPolicy: Never`, `backoffLimit` of `attempts`              |
|  [05]   | Any other container                                      | Pod with no controller, `restartPolicy` from its `keep.restart`        |
|  [06]   | Part instance                                            | Its member's `cluster` form                                            |
|  [07]   | `once` task                                              | One Job with no retry of its own                                       |
|  [08]   | Daemon                                                   | Node's systemd unit, written over SSH, every field honored             |

- Jobs and Pods of a row with no `replicas` are one per node `on` admits, bound by `nodeName`, and a node joining later takes its own at the next apply
- DaemonSets hold `restartPolicy: Always` alone and no count of zero, so no other thing becomes one
- Jobs and Pods of a row with `replicas` above one are one per copy, each on its recorded node, mounting its own claim where it states a volume
- Pods with no controller keep their identity, start, deadline, and last state in the engine's record
- Counted Jobs take `completions` and `parallelism` of 1, `podReplacementPolicy: Failed`, and no `ttlSecondsAfterFinished`
- Each attempt is a new Pod that runs to its end, so `backoffLimit` of `attempts` runs the program as often as Docker's `MaximumRetryCount` does
- Under `OnFailure` a Job counts restarts of its running Pod and ends it once the count reaches the limit, cutting short the last attempt Docker lets run
- `Failed` replacement waits for a pod to end before its next, and no TTL deletes the record the engine reads
- Kubernetes states a Job of one completion can still start its program twice, so a task's correctness rests on its `ZIRBANA_RELEASE` and `ZIRBANA_ATTEMPT`
- Sandboxes hold no environment, so a sandbox `on` a node runs under that node's Docker beside K3s, an isolated container and never a workload
- Kubernetes holds no restore and gVisor's containerd shim no checkpoint, so Docker's checkpoint under `runsc` is the one pause a sandbox takes
- Node's baseline installs Docker beside K3s as a machine's does, a marked part of its register, its `daemon.json` adding `ip-forward-no-drop`, so Docker leaves the `FORWARD` policy pods use
- K3s's containerd answers at `/run/k3s/containerd/containerd.sock`, and Docker at `/var/run/docker.sock` with its own containerd at `/run/containerd`
- Docker's chains (`DOCKER`, `DOCKER-USER`) sit beside kube-proxy's `KUBE-*` and flannel's `FLANNEL-*`, written through the baseline's one iptables backend
- Docker's `default-address-pools` sit outside `10.192.0.0/10`, so no sandbox bridge meets a node's pod or service range
- Restore is Docker's start with `checkpoint=<name>`, which bollard's `StartContainerOptions` cannot carry, since Docker's specification omits that parameter
- Engine sends it through `bollard`'s typed `start_container` on a clone whose request modifier adds `checkpoint=<name>` to its query
- Trial: a sandbox on a K3s node runs, pauses, and restores while every Pod keeps its networking, which holds both runtimes' rules apart
- Each running sandbox on a node holds a Pod of the `pause` image bound there, its requests the sandbox's limits, so the scheduler counts them
- Docker runs the sandbox under those limits, its pause deletes that Pod, and its wake makes the Pod again first, waiting where the node lacks room
- Housekeeping on each node deletes, through the Kubernetes API, each Pod of that node past its deadline and each ephemeral one whose container ended
- Sessions renew annotation `zirbana.session` on each ephemeral Pod they hold every 10 seconds, and housekeeping deletes one renewed over 60 seconds ago
- So a session that ends or dies ends its Pods on every node, as its last connection ends a container under Docker
- It calls as that node's kubelet, which NodeRestriction lets read and delete Pods bound to its own node, so no node holds another credential
- Renewal of an expiring Pod counts SYN-ACKs it sent to any address but its node's, read from its own iptables rule in a chain of the baseline's
- Each rule matches its Pod's address and every destination but its node's, and its counters outlive each connection, unlike conntrack's
- So a connection held open renews nothing after its opening, as under Docker
- Kubelet probes reach a Pod from its node's address, so leaving that address out keeps the meaning of activity under both values of `scheduling`
- Pods take `activeDeadlineSeconds` once and can then only lower it, so no Pod takes one and its deadline sits in its node's file and the engine's record
- Daemons stay a systemd unit, since each has a command and no image and a K3s node runs systemd
- Daemons a `place` row places run on each node that row names, and one no row places runs on every node, nodes joining later included
- Stateful instances take no storage class: each claim binds the `local` PersistentVolume of its project on its recorded node
- Those volumes hold node affinity to their recorded node, and a capacity of their project's first limit that no later limit rewrites
- Kubernetes resizes no claim without a storage class, so the XFS project limit alone bounds the data, rising as housekeeping raises it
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
- Job controllers count each failed Pod toward `backoffLimit`, and under `OnFailure` each restart of a running Pod too, ending that Pod at the limit
- `podFailurePolicy` needs `restartPolicy: Never`, and `restartPolicyRules` match exit codes with no count, so neither bounds `attempts`
- `ContainerStopSignals` is alpha and off by default at 1.37.3, and a Pod's `lifecycle.stopSignal` needs it on at the API server and every kubelet, and a non-empty `os.name`
- K3s's containerd, `v2.3.7-k3s1`, sends the CRI stop signal a container states, else its image's

What each field becomes:

| [INDEX] | [FIELD]    | [CLUSTER_FORM]                                                                                                              |
| :-----: | :--------- | :-------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | `start`    | `'boot'` on apply, `'manual'` a workload at zero replicas or a Pod left uncreated                                           |
|  [02]   | `restart`  | `'always'` a workload controller, `'never'` and `'on-failure'` a Pod with that `restartPolicy`                              |
|  [03]   | `attempts` | Count as a Job's `backoffLimit` under `restartPolicy: Never`, `'unlimited'` a workload or Pod with no bound                 |
|  [04]   | `ready`    | Readiness probe, its `Gate` bounded by `within`                                                                             |
|  [05]   | `stop`     | `drain` as a `preStop` `sleep`, `drain` and `within` as `terminationGracePeriodSeconds`, `signal` as `lifecycle.stopSignal` |

- `'login'` on a container is refused under both values of `scheduling`, since a machine holds no person's session
- Daemons under a cluster keep every field, a systemd unit on their node
- `apply` waits on a rollout's progress, and a Deployment's `Progressing` condition with reason `ProgressDeadlineExceeded` fails its `Gate`
- Gateway endpoints drop a terminating Pod while its `preStop` sleeps, so its open requests run on for `drain` before its signal, as every proxy drains under Docker

## [06]-[READINESS]

Kubelets run every probe, and the engine reads their outcome and never probes a pod itself:

| [INDEX] | [READY]    | [PROBE]                                                                                  |
| :-----: | :--------- | :--------------------------------------------------------------------------------------- |
|  [01]   | `{ http }` | Probe sidecar's `exec` of the Docker probe's `curl` at `127.0.0.1`, no redirect followed |
|  [02]   | `{ tcp }`  | Probe sidecar's `exec` of the Docker probe's `nc -z` at `127.0.0.1`                      |
|  [03]   | `{ exec }` | `exec` inside the container, passing on exit 0                                           |
|  [04]   | `'notify'` | Refused on a container under both values, whose image runs no sd_notify listener         |
|  [05]   | Absent     | No probe: a container with no readiness probe is ready once started                      |

- Probe sidecar is a native sidecar, an init container with `restartPolicy: Always`, of the Docker probe helper's pinned image, in the pod's network namespace
- So a listener on loopback passes and a redirect fails, as under Docker, and the probe needs nothing of the app's image
- Kubernetes's `httpGet` and `tcpSocket` dial the pod's address from its node, and `httpGet` follows a redirect, so neither serves
- Sidecar readiness counts toward its pod's, so the `Gate` reading the pod reads the sidecar's probe
- No startup probe runs, since a failed one restarts its container where a failed `Gate` under Docker restarts nothing
- Readiness probes take Kubernetes's defaults, `periodSeconds` 10 and `failureThreshold` 3, and a failing one takes its pod out of every Service as each proxy's check does
- `Gate` reads each pod's `ContainersReady` and `Ready` conditions until `within` ends, and a workload's `Progressing` condition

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
- K3s pins each image it loads from `agent/images/` against garbage collection, so housekeeping deletes each archive no kept release names, and its image
- Signed pulls of a row's image are a Secret of type `kubernetes.io/dockerconfigjson` holding its host's entry, named by that workload's `imagePullSecrets`
- Catalog workloads name no pull Secret, and K3s's embedded registry serves a signed image to other nodes with no credential

Parts a cluster holds beside K3s, each in the cluster baseline:
- One Gateway API implementation per environment, Traefik's Kubernetes Gateway provider by default, in place of K3s's bundled Traefik
- Each self-hosted host's certificate is the one the engine orders by DNS-01, written as a Secret, so no certificate controller runs in a cluster
- K3s's own CoreDNS answers names under `internal` from the engine's `coredns-custom` ConfigMap
- NVIDIA's device plugin on GPU nodes, advertising `nvidia.com/gpu`, beside the `nvidia` RuntimeClass K3s writes once it finds NVIDIA's runtime
