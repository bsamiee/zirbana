# [CLUSTERS_AND_REGIONS]

Kubernetes, hosted compute, autoscaling and regional placement preserve application interfaces. K3s and hosted compute are target designs. The current scheduler uses machines, and a Kubernetes choice alone does not deploy a cluster.

## [01]-[CLUSTERS]

| [INDEX] | [COMPUTE]                    | [OWNERSHIP]                                   |
| :-----: | :--------------------------- | :-------------------------------------------- |
|  [01]   | Docker on machines           | Engine owns workloads on each host            |
|  [02]   | K3s                          | Engine installs and owns the declared cluster |
|  [03]   | Existing Kubernetes context  | Engine uses or adopts declared objects        |
|  [04]   | EKS, GKE, AKS, DOKS          | Provider owns the control plane               |
|  [05]   | Fargate, Cloud Run           | Provider schedules workloads and revisions    |
|  [06]   | Container Apps, App Platform | Provider schedules workloads and jobs         |

K3s uses the declared machines and network. One server can run a single-node deployment. High availability requires declared control-plane placement and an etcd voting topology able to lose the stated failure domain. Plan quorum, storage and network requirements from the pinned K3s and etcd versions. Install servers, then join agents by their private addresses. The chosen ingress and registry stay independent from the cluster's packaged components.

Upgrades stage a supported version, cordon and drain a node, wait until its workloads can be replaced, then install and return it to service. Recovery resumes from the recorded node and role. A quorum loss uses the recorded snapshot and server token on a fenced control plane. Cluster snapshots cover the API data. Persistent volumes have separate owners and backup methods. [K3s backup and restore](https://docs.k3s.io/datastore/backup-restore)

## [02]-[WORKLOADS]

| [INDEX] | [DECLARATION]    | [KUBERNETES_OPERATION]                                   |
| :-----: | :--------------- | :------------------------------------------------------- |
|  [01]   | Process          | Deployment, or StatefulSet where stable identity matters |
|  [02]   | Task             | Job with execution identity and retained result          |
|  [03]   | Daemon           | Host unit on a declared host the engine can manage       |
|  [04]   | Placement        | Resource requests, limits, affinity and spread rules     |
|  [05]   | Stateful service | Persistent volume with declared location and access mode |
|  [06]   | Stop             | Endpoint drain and termination grace, including preStop  |

Server-Side Apply attributes fields by manager. Dry-run results include defaults and admission mutations. Plan differences against owned fields and report conflicts. The cluster's UID and declared namespace qualify object identities. Current state and ownership include native UIDs and resource versions. Adoption of one object does not claim its namespace, storage or independently managed objects. [Kubernetes Server-Side Apply](https://kubernetes.io/docs/reference/using-api/server-side-apply/)

Scheduling observes actual Pod placement, readiness and volume identity. CPU and memory limits must preserve the stated contract. The controller observes disruption budgets, Pod termination and dataplane cutover. Migration to another compute supplier stages compatible workloads, moves stateful attachments with each service's method, then switches routes.

## [03]-[SCALING]

Replica ranges select a target and bounds. CPU and memory targets require meaningful resource requests. Request or queue targets measure demand independently from how many replicas happen to exist. Native autoscalers can own a declared target when their units, stabilization and convergence match. A controller owns it otherwise. Autoscaling and release operations share replica ownership to avoid fighting over the desired count.

Scale from zero requires a wake-capable ingress or durable trigger, plus a startup deadline the provider can meet. Report whether the first request waits or receives a retry response. Idle scale-down drains readers and in-progress work through their release and lease policies. Machine pools add capacity when eligible workloads cannot fit, up to the declared maximum and quota. Removing capacity detaches workloads first, and retains storage tied to its location until a move completes.

## [04]-[REGIONS]

Each region supplies its own accounts, cells, machines or hosted targets. A region can reference a primary for replication. Each stateful request declares or inherits its own writer placement, replica policy and failover mode. Some stores support regional write ownership or independent partitions. Others need one writer or operate with no replica. A change of region plans the method and exposes affected reads, writes, jobs and backups.

- Regional ingress sends traffic to ready targets with the data and credentials for that request
- Health-based DNS failover waits for cached answers to expire. A hosted global load balancer can shift new connections at the same address
- Controlled evacuation fences writers, establishes the last committed position, catches up the target and moves route ownership
- If the source is unreachable, report observed position and possible data loss before an explicit divergent promotion
- Rejoin or restore the former primary after establishing one active writer and fencing the other side

## [05]-[CELLS_AND_RESIDENCY]

Cells have separate stores, backup targets, secrets, queues and failure limits. The same release can serve many cells. A company-provided tenant map directs requests on one hostname by trusted routing identity or a verified tenant claim. Moving a tenant coordinates directory, queue, storage, audit and routing ownership. Release progression can pause on a failing cell without moving unrelated tenants.

Residency includes primary data, replication, backups, restores, temporary transfer files, directory, telemetry and any other copy containing customer information. A provider's selected jurisdiction or supported location is evidence. An approximate location preference is insufficient when the declaration requires a guarantee. Owned machines declare their location. Where control-plane records or worker logs contain customer identifiers or data, the same rule applies. A provider or runner with conflicting capabilities is reported before placement.
