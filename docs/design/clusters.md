# [CLUSTERS]

Clusters are another place where the processes of an app can run. The definition of the app stays the same, and a [placement](machines.md#06-placement) rule names the cluster:

```ts
import { app, backend, cluster, environment, kubernetes, machine, node, place, postgres, ssh } from 'zirbana';

const shop = app('shop', node('./shop'), {
    resources: { db: postgres() },
    processes: {
        web: { entry: ['node', 'web.ts'], port: 8080, keep: { ready: { http: '/health' } } },
        migrate: { entry: ['node', 'migrate.ts'], run: 'release' },
    },
});

const data = machine('data', ssh('10.20.0.7'));
const main = cluster('main', kubernetes({ egress: ['10.20.8.0/24'] }));

export default backend('studio', shop, environment('production', data, main, place(shop, { on: main })));
```

`kubernetes` stands for a cluster your team runs, and `k3s` for one the engine installs on machines of the environment. Rust programs can use the same operations without a definition through [`zirbana-kubernetes`](../../crates/containers/kubernetes/README.md) and [`zirbana-k3s`](../../crates/containers/k3s/README.md).

## [01]-[CLUSTER_OF_YOUR_TEAM]

Supply the kubeconfig of `cluster:main` as `ZIRBANA_CLUSTER_MAIN_KUBECONFIG`, with its contents and not a path. `context` selects one of its contexts.

- `apply` creates the namespace `studio--production`, named after the backend and the environment. Plans name every right the login lacks for it
- Releases on machines wait for that namespace where programs of the cluster call them, as their names stand there
- `namespace` names an existing one in its place. `apply` only reads it, and the plan refuses one that does not exist
- Plans refuse a namespace with the name of this environment that belongs to somebody else, and name its owner
- `egress` lists the ranges your cluster connects from. Machines and hosted databases admit them, and without them no server outside is reached
- With a range of a declared [network](networks.md) in `egress`, programs of the cluster reach the machines there at private addresses
- Nodes, add-ons and the objects of others stay as they are

State records the server, the namespace and its UID. Plans refuse a declaration that leads to another namespace while the former one still holds copies, tasks or volumes of this environment.

## [02]-[K3S]

```ts
const own = cluster('own', k3s('v1.37.4+k3s1', [a, b, c], { agents: [d] }));
```

`apply` installs K3s on the machines, joins them one at a time and keeps the quorum of the control plane. `servers` hold the state of the cluster, and `agents` run workloads alone. With `3` servers, the cluster survives the loss of one, and with `5` that of `2`. Evaluation refuses an even number, as it survives no more.

- Change `version` to upgrade, by one minor version at a time. Members change in turn, servers first. Minor versions drain each node before
- `pods` and `services` are the ranges of the cluster. It keeps those it started with
- `settings` takes further options of K3s, such as `kube-apiserver-arg`. Traefik and the load balancer of K3s are off unless you state `disable`
- `upkeep.firewall` opens a machine for the other members and the pods before its member starts
- Members take Docker workloads only where a rule names them. What those need of CPU and memory is held back from the scheduler
- K3s that somebody else installed stays as it is, and `apply` refuses the machine
- Machines that you rename through `aliases` keep the name of their node. State records it with the token before K3s starts

Plans note when one place takes the quorum with it, judged by `site` of a machine or the zone of its supplier. The engine draws the token of the cluster and keeps it in the state of the environment. `rotate` shows what another one changes. With `--apply`, it draws one and restarts the members in turn. Repeat the command after an interruption. A [controller](releases.md#041-controllers) goes on with it too.

```sh
zirbana cluster status production
zirbana cluster rotate production cluster:own --apply
```

`status` lists the members with their release, whether they vote, and the snapshots of the cluster.

### [02.1]-[MEMBERS]

[Maintenance and replacement](machines.md#07-loss) of a machine include its part in the cluster:
- Members are drained before their host restarts, and take pods again afterwards
- Restarts wait while the other members would lose the quorum without this one, and while somebody else changes the cluster
- Machines that leave the environment, or go to a new server on purpose, leave the cluster while their host still answers
- Pods of a lost member start elsewhere once its supplier or a person says that its server has stopped, as for [other writers](machines.md#07-loss)
- Services lead no visitor to these pods from then on
- Kubernetes alone notices a silent member after 50 seconds. Until then, some visitors have to try again
- One server always stays. To replace the last one, add another and let it join first
- Certificates of K3s end after a year, and a restart in time renews them
- [Controllers](releases.md#041-controllers) look after these certificates every 12 hours. Without one, apply at least once a month

## [03]-[AT_AN_APPLY]

Apps move with their next release. The release that serves and the next one stand in different places for that time:
1. Release tasks run where the next version runs. An app that only moves [repeats none](processes.md#04-tasks)
2. Copies start beside those that serve, and each has to get ready
3. Routes and callers switch to them in one step
4. Former copies drain and end

If a copy never gets ready or the switch fails, the former version serves on where it ran, and nothing of the next one stays. The next `apply` tries the move again. The way back from a cluster to machines is the same. Change the rule and apply.

After an interrupted `apply` the former version serves, and the next `apply` goes on from there:
- It continues with the version that has started and creates no second one. If its copies are not ready in time, they are removed again
- Release tasks whose pod never started have not run. State has the attempt, and the next `apply` settles it
- Claims that were created and not recorded yet are found by their name

Versions go on serving while their number of copies grows. If the cluster has no room for all copies, it keeps those it has, and the command says why.

One rule places an app with its tasks and the volumes its programs mount. Until the app itself is applied, it stays where it runs.

| [INDEX] | [PART]                        | [IN_A_CLUSTER]                                                                 |
| :-----: | :---------------------------- | :----------------------------------------------------------------------------- |
|  [01]   | Continuous process            | One `Deployment` for each version, with a budget for disruptions               |
|  [02]   | Release task                  | One pod for each run, started once it is recorded                              |
|  [03]   | Settings, secrets and files   | Kubernetes secrets of that version, for whoever may read secrets there         |
|  [04]   | Volume                        | Claim with the `size` and `access` you state, from the default storage class   |
|  [05]   | Address of a process it calls | Service with the name of the app and the process, such as `shop--web`          |
|  [06]   | Address of its database       | Same as on a machine beside that of the database                               |
|  [07]   | Image                         | Pulled by digest. Images you build need `registry` and a machine to build on   |
|  [08]   | Daemon                        | Not possible. It stays with the [supervisor](processes.md#05-host_supervisors) |

Self-hosted databases, caches and buckets stay on machines. Files do not move with an app. Plans refuse a program in a cluster that mounts a volume of a machine, and the other way round, as it would start on an empty one. Move the files through an archive:
1. Archive them with `zirbana backup create production volume:uploads`
2. Take the app and its volume out of the definition and apply
3. Remove the volume with `zirbana destroy production --delete volume:uploads --apply`
4. Declare both again with the rule for the new place, and apply
5. [Restore](#07-recovery) the archive there

From step 2 to step 4, the app is away.

`service` in a placement rule names a service that your cluster already has. From then on it leads to the process. Only the pods it selects change, and it gets its former ones back once the process or `service` leaves.

## [04]-[ROUTES]

[Entrances](routes.md) on machines lead into a cluster over the ports of its nodes. In a cluster your team runs, a [`Gateway`](routes.md#011-gateways) can answer public routes itself, beside the machines or as the only entrance:

```ts
ingress([gateway(main, 'public', 'https')]);
```

On a machine that is a member of K3s, the port of a version is open to its containers, those of other projects included.

Proxies and gateways switch together with a release, and all go back when one fails. Callers on machines keep the address they have, whether the process runs beside them or in a cluster.

## [05]-[GUARANTEES]

Kubernetes decides on which node a copy runs and when it is moved. Some of a declaration has another form there, and plans note where that concerns a process:

| [INDEX] | [DECLARED]                       | [IN_A_CLUSTER]                                                                |
| :-----: | :------------------------------- | :---------------------------------------------------------------------------- |
|  [01]   | `keep.drain`                     | Copies wait for its whole length, as nobody counts their open connections     |
|  [02]   | `keep.reload`                    | New contents of a file start new copies                                       |
|  [03]   | Port on `127.0.0.1` of a machine | None. Programs in the cluster dial its service, and others a route            |
|  [04]   | `HEALTHCHECK` of an image        | Becomes the readiness probe where `keep.ready` states none                    |
|  [05]   | Memory and CPU                   | Requested and limited per copy. A quota or limit of the namespace can be less |
|  [06]   | Copies on machines of their own  | Spread over zones and nodes where the scheduler finds room                    |
|  [07]   | `keep.live`                      | Restarts a copy also when that probe never passed                             |
|  [08]   | One copy                         | Is away while Kubernetes moves it to another node                             |
|  [09]   | Address of a process it calls    | Can be unreachable for about a second when new, until each node knows it      |
|  [10]   | Program without probe or port    | Ready after 5 seconds. One that ends before is a failed version               |

Plans ask the cluster about every version they would start and every claim it does not have yet:
- They refuse what a policy, a webhook or the login refuses, in the words of the cluster
- They note what the cluster changes, limits or adds, and a quota or nodes that are too small for all copies
- For an app that is built for the first time, a refusal is a note, as its image is in no registry yet
- They ask nothing of a K3s cluster that is not installed yet

Plans refuse what would not start or could lose data:

| [INDEX] | [REFUSED]                                              | [WHAT_TO_DO]                                        |
| :-----: | :----------------------------------------------------- | :-------------------------------------------------- |
|  [01]   | Process on a schedule or by hand                       | Keep it on a machine                                |
|  [02]   | App built from source, without `registry`              | State `registry` in the environment                 |
|  [03]   | App built from source, without a machine               | Add one, as it builds the image                     |
|  [04]   | File with an `owner` other than root                   | Leave it out. Files get root and the user's group   |
|  [05]   | Volume without `size`                                  | State it                                            |
|  [06]   | Volume on a disk                                       | Leave out `storage` and state `size`                |
|  [07]   | Volume on a shared filesystem or with versions         | Keep the app on machines                            |
|  [08]   | Volume with `owner` or `mode`                          | Leave both out                                      |
|  [09]   | Machine without a private network to a calling cluster | Declare the network and state its range as `egress` |

`apply` ends before the first copy when an image has a `VOLUME` that no declared volume covers, as its data would end with the copy.

Plans report as drift a namespace that is gone or was made again, and a version that is gone, was scaled by hand or has fewer copies ready. They refuse a claim that is gone or that somebody made again.

### [05.1]-[OPERATION]

`logs` and `connect` take the same addresses as on machines, or that of one copy in a cluster:

```sh
zirbana logs app:shop/process:web production --follow
zirbana connect cluster:main/app:shop/process:web/replica:2 production -- env
zirbana release status production
```

- Copies of a process count from the oldest, over all its versions. With more than one, `connect` asks for one and lists their addresses
- Kubernetes keeps errors and output in one log, so `logs` writes all of it to standard output. `--follow` also reads copies that start later
- `release status` shows how many copies of each version are ready, the node of each one and what is in its way

## [06]-[REMOVAL]

Objects of the engine name its environment, and it removes no others.

- Versions, tasks, secrets and services end once their app moves away, and with `destroy` once it left the definition
- `destroy` takes routes and services out first and gives an adopted service back. Then it ends copies and running tasks
- Claims stay until you select them, as in `zirbana destroy production --delete volume:uploads --apply`
- `destroy` compares the UID of a claim first, so one that somebody made again under the same name stays
- `destroy production --workloads --apply` ends all programs of the environment and deletes the namespace the engine created
- `destroy` also deletes that namespace once the cluster has left the definition
- While a claim or objects of others are in the namespace, it stays, and `destroy` names them. Repeat the command once they are gone
- Nothing deletes a namespace you named
- K3s leaves its machines with `destroy` once the cluster has left the definition. Snapshots stay on the disks of its servers

When a cluster of your team is gone for good, take it out of the definition and name it with each volume recorded in it:

```sh
zirbana destroy production --delete cluster:main --delete volume:uploads --apply
```

State forgets them then, and nothing is deleted there. Without its volumes, the cluster stays, and the answer names them.

Keep the kubeconfig of a cluster set until nothing of the environment is left there. State remembers its declaration for that long, and no kubeconfig.

## [07]-[RECOVERY]

Volumes in a cluster belong to the [backups](backup-and-movement.md) of the environment. `backup create` reads them at once, and a [controller](releases.md#041-controllers) follows `schedule`, as no machine has their files. Restores work as for a volume on a machine:

```sh
zirbana backup restore production volume:uploads --keep-until 2027-02-01T00:00:00Z --apply
```

- Archives are loaded beside the present files while programs go on. Free as much space in the claim, or raise its `size`
- Then its programs stop, the present files are archived, and those of the archive replace them
- Interrupted restores go on with the same command
- `--withdraw` leaves the claim with its former files or with the restored ones, and never with a part
- Archives do not depend on the place. After an app moved, one from a machine restores into the cluster, and the other way round
- Files are read while programs write, so stop writers when files must agree
- For that time, the claim is mounted in a pod of the engine, which runs as root. Namespaces that admit no root refuse it

### [07.1]-[K3S_SNAPSHOTS]

Copies return by themselves when a node is lost. For a K3s cluster that lost its quorum or its objects, K3s takes snapshots on every server.

With `backup` in the environment, it also uploads them to that store, below `<project>/<cluster>/`:
- `schedule` sets when it takes one and for how long it keeps them. Without `schedule`, that is twice a day, and the last five stay
- K3s signs in with an S3 access key alone, so the store has to be S3 with a key, R2, B2 or another S3-compatible one
- For Azure, Google or a role of AWS, `apply` warns, and snapshots stay on the disks of the servers

State records the list after each `apply` and `cluster snapshot`, and the controller does so every 12 hours. If all servers are lost, a later snapshot is missing from it.

```sh
zirbana cluster snapshot production cluster:own
zirbana cluster recover production cluster:own <snapshot>
```

`snapshot` takes one now and prints its name. `recover` shows what it would do, and does it with `--apply`:
1. Hosts are asked, and the snapshot is read and compared with the token of the cluster. Nothing has changed until then
2. K3s and all of its pods end on every member
3. One server starts with the snapshot, and the others join it again

If a member does not answer before the snapshot is restored, K3s starts again as it was. From then on there is no way back: the same command goes on after an interruption, and so do `apply` and a controller.

- Repeat the command when somebody else finished. It restores nothing again, names the volumes and ends the recovery
- After all servers were lost once more, the same command restores the snapshot again. Another snapshot is always a new recovery
- Without `--apply`, `recover` says which of these it would do
- Snapshots open only with the token of their time. State keeps former ones while a listed snapshot needs them, and `recover` takes the right one
- Supply a token this state never had as `ZIRBANA_CLUSTER_OWN_TOKEN`. It is kept from then on
- Without a bucket, recovery needs a server whose disk still has the snapshot
- Snapshots hold no data of volumes. `recover` names those to [restore](backup-and-movement.md) separately
- Secrets are readable in a snapshot unless `settings` turns on `secrets-encryption`

If all servers are lost, replace their machines and then recover the cluster from a snapshot in the bucket. `machine replace` waits until then and names that command. An `apply` refuses in the meantime and never starts an empty cluster in place of the lost one.

## [08]-[NOT_BUILT]

- Run processes on a schedule or by hand in a cluster. No command starts one there yet
- Ask the cluster in a plan about release tasks
- Upload snapshots of K3s to Azure, Google or with a role of AWS. K3s takes no such login
- Move the files of a volume with its app, without the [way over an archive](#03-at_an_apply)
- Let programs stand still while a [capture](backup-and-movement.md) reads their volume in a cluster. Today it can mix their changes
- Fill a volume in a cluster with `copy`
- Run autoscalers of the cluster beside a [range](machines.md#06-placement) of copies. Both would set the same count
- Run daemons in a cluster. They need the host they look after
- Join a cluster your team runs to a [mesh](networks.md#042-meshes). Its nodes belong to others
