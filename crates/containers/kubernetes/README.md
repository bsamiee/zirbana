# [KUBERNETES_NAMESPACES]

`zirbana-kubernetes` runs versions of a program beside each other in a Kubernetes namespace. It asks first what the cluster would refuse, change or have no room for, says why a version does not become ready, and removes everything a version had. It also leads visitors from one version to the next, keeps data on claims, runs tasks once, reads and enters pods, and empties nodes. Objects of others in the namespace stay as they are.

## [01]-[REPLACE_A_VERSION]

```toml
[dependencies]
fs-err = { version = "3", features = ["tokio"] }
secrecy = "0.10"
serde_json = "1"
tokio = { version = "1", features = ["time"] }
zirbana-kubernetes = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>" }
```

`replace` takes the visitors of a web app from version `r1` to `r2`, with a database migration in between and uploads that stay. It needs the nightly Rust of [`rust-toolchain.toml`](../../../rust-toolchain.toml).

```rust
#![feature(default_field_values)]

use std::collections::BTreeMap;
use std::error::Error;
use std::num::NonZero;
use std::time::Duration;

use secrecy::SecretString;
use tokio::time::{Instant, sleep};
use zirbana_kubernetes::claims::{AccessMode, Claim, Storage};
use zirbana_kubernetes::program::{Listener, Mount, Program, User};
use zirbana_kubernetes::proposal::Finding;
use zirbana_kubernetes::routes::{self, Route, Share};
use zirbana_kubernetes::tasks::{Dispatch, Outcome};
use zirbana_kubernetes::traffic::{Backend, Origin, StableService, Traffic};
use zirbana_kubernetes::{Cluster, Namespace, Owner, kubeconfig};

const PORT: NonZero<u16> = NonZero::new(8080).unwrap();
const COPIES: u16 = 3;

async fn replace(login: &SecretString, image: &str, database: &SecretString) -> Result<(), Box<dyn Error>> {
    let within = |minutes| Instant::now() + Duration::from_mins(minutes);
    let cluster = Cluster::connect(kubeconfig(login, None).await?)?;
    let namespace = cluster.namespace("shop", Owner::new("deployer", "shop"));
    let storage = Storage::Provisioned { class: None, bytes: NonZero::new(10 << 30).ok_or("no size")? };
    let uploads = Claim { name: "uploads".to_owned(), access: AccessMode::ReadWriteMany, storage };
    let program = Program {
        image: image.parse()?,
        variables: [("DATABASE_URL".to_owned(), database.into())].into(),
        listener: Some(Listener { port: PORT, .. }),
        user: Some(User { id: 1000, group: Some(1000) }),
        memory: NonZero::new(256 << 20),
        mounts: [("/var/uploads".to_owned(), Mount { claim: uploads.name.clone(), .. })].into(),
        ..
    };
    namespace.provide(&uploads).await?;

    let (former, next) = (namespace.version("api", "r1"), namespace.version("api", "r2"));
    let workload = next.workload(&program);
    let findings = next.propose(&workload, COPIES).await?;
    findings.iter().for_each(|finding| println!("{finding}"));
    if findings.iter().any(Finding::prevents_start) {
        return Err("the cluster would not run this version".into());
    }
    if let Some(room) = next.room(&workload).await?.filter(|room| room.copies < usize::from(COPIES)) {
        return Err(room.to_string().into());
    }

    migrate(&namespace, &program).await?;
    let starting = async {
        next.apply(workload, COPIES).await?;
        next.wait_ready(within(5)).await
    };
    if let Err(failure) = starting.await {
        next.end(within(1)).await?;
        return Err(failure.into());
    }
    let (left, taken) = (traffic("r1"), traffic("r2"));
    if let Err(failure) = namespace.publish(&left, &taken, within(2)).await {
        namespace.publish(&taken, &left, within(2)).await?;
        next.end(within(1)).await?;
        return Err(failure.into());
    }
    while !namespace.leading(&backend("r1")).await?.is_empty() {
        sleep(Duration::from_secs(1)).await;
    }
    Ok(former.end(within(1)).await?)
}

async fn migrate(namespace: &Namespace, program: &Program) -> Result<(), Box<dyn Error>> {
    let migration = Program { arguments: vec!["migrate".to_owned()], listener: None, ..program.clone() };
    let task = namespace.prepare_task(migration.workload("migrate-r2", &BTreeMap::new())).await?;
    let start_by = Instant::now() + Duration::from_mins(10);
    let outcome = task
        .supervise(start_by, Some(Duration::from_mins(5)), async || {
            fs_err::tokio::write("migrate-r2.json", serde_json::to_vec(&task.attempt)?).await?;
            Ok::<_, Box<dyn Error>>(Dispatch::Start)
        })
        .await?;
    println!("{outcome}\n{}", task.output(20).await?.unwrap_or_default());
    task.remove().await?;
    match outcome {
        Outcome::Exited { exit, .. } if exit.is_success() => Ok(()),
        failed => Err(failed.to_string().into()),
    }
}

fn traffic(version: &str) -> Traffic {
    let share = Share { weight: NonZero::<u32>::MIN, backend: backend(version) };
    let route = Route {
        listener: routes::Listener { namespace: "infra".to_owned(), gateway: "edge".to_owned(), name: "https".to_owned() },
        hostname: "api.example.com".to_owned(),
        path: "/".to_owned(),
        timeout: None,
        split: [(version.to_owned(), share)].into(),
    };
    let service = StableService { origin: Origin::Created { port: PORT }, backend: backend(version) };
    Traffic { routes: [("api".to_owned(), route)].into(), services: [("api".to_owned(), service)].into() }
}

fn backend(version: &str) -> Backend { Backend::Service { name: format!("api-{version}"), port: PORT } }
```

`image` names a digest, as in `ghcr.io/acme/api@sha256:<digest>`. After an interruption, `apply`, `publish` and `end` can be repeated as they are. Requests fail when the cluster has not answered within 90 seconds, also on a connection that died, except for logs. A migration must not run twice, so [follow the recorded attempt](#07-tasks) first.

`Cluster::connect` takes any `Config`. `kubeconfig` reads one from the text of a file, and a program inside the cluster passes `Config::incluster()`. Names in `Owner` become labels and a field manager, and the cluster refuses the first change when they are no label values.

`Namespace::create` makes a namespace that the owner has to itself, and returns once the cluster accepts pods in it. `Namespace::observe` gives the UID of a namespace, and the owner its labels name.

`Namespace::terminate` removes the namespace with the versions and tasks of its owner. It refuses while pods, claims or services of others are in it, which `Namespace::others` names. It also refuses while the owner has a claim there, as the data would go too. [Delete claims](#06-claims) yourself first.

## [02]-[PROGRAM]

`Program` can be stored with serde and started later. The stored form has its secrets in it. `Debug` hides them.

| [INDEX] | [FIELD]                | [IN_THE_CLUSTER]                                                                                                |
| :-----: | :--------------------- | :-------------------------------------------------------------------------------------------------------------- |
|  [01]   | `variables`, `files`   | Immutable secrets, named by their contents. Files are mounted singly and read-only, beside those of the image   |
|  [02]   | `command`, `arguments` | Entry point and arguments, taken literally. `$(NAME)` is not replaced                                           |
|  [03]   | `readiness`            | Decides who gets visitors, for as long as the program runs. By default a connection to the port each second     |
|  [04]   | `ready_within`         | Time the copies of a new version have from the start of their program until they are ready. No limit by default |
|  [05]   | `min_ready`            | Time a program without `readiness` and `listener` runs before its copy counts as ready. 5 seconds by default    |
|  [06]   | `liveness`             | Restarts the program after its failures in a row. `delay` is the time it has before the first counts            |
|  [07]   | `listener.drain`       | Time from leaving the addresses to the stop signal. The cluster waits for all of it, also without connections   |
|  [08]   | `stop`                 | Signal and time before the program is killed. Before Kubernetes 1.38, clusters drop the signal by default       |
|  [09]   | `user`                 | Without it the image decides, the `restricted` level refuses the pod, and root alone reads files of mode `0600` |
|  [10]   | `memory`, `millicpus`  | Requested and limited alike                                                                                     |
|  [11]   | `gpus`                 | Resource `nvidia.com/gpu`                                                                                       |
|  [12]   | `mounts`               | Persistent volume claims by name. Unless all are shared, another workload first stops the copies that run       |

- Ask in `readiness` for what the program needs, such as its database
- Ask in `liveness` for the program alone, or a database that is down restarts every copy
- `Check::Grpc` without a service needs a connection alone. With one, it asks the health service of the server, and `""` stands for all of it
- Without a `group` in `user`, the image says which one its user has
- Copies spread over nodes and zones by the default of the scheduler, which needs no zone on the nodes
- Disruption budgets let a node drain take one copy at a time

What an image says for itself does not all apply in a cluster:
- Nothing reads its `HEALTHCHECK`. Give the same command, interval, limit and count of failures in `readiness`
- Data at its `VOLUME` paths is gone after a restart. Mount a claim at each path whose data has to stay

For anything else a pod can have, change `Workload::template` between `workload` and `propose`. Readiness, exit status and output are those of its container `Program::CONTAINER`, also beside containers of yours.

## [03]-[VERSIONS]

- `apply` brings a version to its copies, and `resize` changes their number without the program, down to zero and up again
- `wait_ready` returns when all copies are ready and the pods of those that leave are gone, with their volumes unmounted
- `Rollout::runs` answers whether the pods of a version are those of this workload
- Another `apply` of such a workload changes at most the service, as for another `Exposure`, and restarts nothing
- `end` removes the version with its secrets, service and budget, and returns when its programs have stopped
- `observe` answers where a version stands, with its copies and its [`progress`](#031-without_waiting). `Namespace::versions` lists all the owner runs
- `Rollout::pods` has the pods of a version, oldest first, with their nodes and a `Progress` of their own
- Each version has the progress of its worst part
- `PodStatus`, `Progress` and `Obstacle` implement `Serialize`, `Deserialize` and `JsonSchema`
- `backends` lists addresses for callers in the cluster, and with `Exposure::Nodes` those of every ready node, by its name
- Nodes under maintenance are left out of `backends` while others are ready. Ask again after the nodes of a cluster changed
- Without the right to list nodes, `backends` has only those that run a ready copy
- Versions without a `listener` have no backends, and `backends` fails with `Absent`
- `node_ports` has the port each node opens for a version with `Exposure::Nodes`, by the port of its program
- Kubernetes draws the port of the nodes as soon as the version is applied

### [03.1]-[WITHOUT_WAITING]

`apply` and `resize` do not wait. A program that holds a lock, or that may be stopped at any moment, asks where the version stands whenever it likes. Any process can ask, as all it takes stands in the cluster.

```rust
use zirbana_kubernetes::KubernetesError;
use zirbana_kubernetes::program::Workload;
use zirbana_kubernetes::versions::{Progress, Version};

async fn is_serving(version: &Version, workload: &Workload, copies: u16) -> Result<bool, KubernetesError> {
    let Some(rollout) = version.observe().await?.filter(|rollout| rollout.runs(workload)) else {
        return version.apply(workload.clone(), copies).await.map(|()| false);
    };
    println!("{}", rollout.progress);
    Ok(rollout.progress == Progress::Ready)
}
```

| [INDEX] | [PROGRESS] | [MEANING]                                                                                         |
| :-----: | :--------- | :------------------------------------------------------------------------------------------------ |
|  [01]   | `Ready`    | All copies are ready, and the pods of those that left are gone. With no copies, no pod is left    |
|  [02]   | `Pending`  | It can still come right by itself. The caller decides how long to wait for that                   |
|  [03]   | `Failed`   | It will not come right by itself, and never had all its copies. End it, or apply another workload |

`Failed` has one of these reasons. `wait_ready` ends with `KubernetesError::RolloutFailed` for them:
- For 15 seconds the cluster refuses a pod, or a container cannot start or its program exits, which is enough for a second attempt
- Programs run for longer than `ready_within`, in whole seconds, and were never ready. One that restarts gets that time again
- For 15 seconds nobody finishes an `apply` that was cut off (`Obstacle::Interrupted`). Apply it again

Nothing else fails a version early. A node that fits can still appear, and a copy that was ready once can become ready again, as after an outage of its database. A copy without a check was ready if its last run took `min_ready` or longer. A version that had all its copies once stays `Pending` whatever happens to it, also with another workload or number of copies. A version applied without copies has proved nothing, so its first ones can still fail.

At its deadline, `wait_ready` ends with `KubernetesError::Pending`, which has the `Obstacle` in the words of pods and events. `apply` and `resize` answer with it while a version of the same name still ends. Call `end` again to wait for that.

`is_ready` puts such a limit on `progress`: it is `false` while a version can still come right, and fails with the obstacle once the time you give it is over.

All times are those the cluster recorded, compared by the clock of its API server. How long a program runs comes from the clock of its node alone. The clock of the caller decides about nothing but the deadline it gives.

## [04]-[PROPOSAL]

`propose` changes nothing. It asks the server for each right a start and an end take, and sends every object of a start as a dry run. With them goes a pod as the cluster would make it, which it compares with the one that comes back.

| [INDEX] | [FINDING]    | [MEANING]                                                                                                     |
| :-----: | :----------- | :------------------------------------------------------------------------------------------------------------ |
|  [01]   | `Refused`    | Answer of the API server, a policy or a webhook in its own words, also for a right the login lacks            |
|  [02]   | `Absent`     | Claim or namespace that does not exist yet                                                                    |
|  [03]   | `Limited`    | Quota or claim that allows fewer copies than wanted, however little of it is used, with its `Room`            |
|  [04]   | `Crowded`    | Fewer nodes than copies are large enough for one, or a claim that one node at a time can mount                |
|  [05]   | `Changed`    | Part of the pod that the cluster leaves out, adds or sets otherwise, by its path                              |
|  [06]   | `Unreadable` | File for root alone, while nothing says which user the image runs as                                          |
|  [07]   | `Unknown`    | Question the login has no right to ask, a webhook does not answer in a dry run, or a full quota keeps from it |

`Finding::prevents_start` tells which of them keep a version from starting. Rights on the namespace are enough. Without the right to list nodes, their size is `Unknown`.

Ask before the namespace exists too. Each right the login lacks is then a `Refused` of its own, beside one `Absent` for the namespace. Policies, webhooks and quotas answer once the namespace is there, so propose again after `create`.

`Namespace::propose` asks the same for the namespace itself, and `propose_claim` for a claim. A claim without a class is `Refused` where the cluster gives it none by default, as nothing would bind it.

`room` says how many copies fit beside the other versions at this moment, and which quota, claim or version with GPUs limits them. Without a limit, it answers `None`. To make room, `resize` the former version before you `apply` the next one.

Free space on nodes is no part of it, as the scheduler alone decides that and many clusters add nodes when they need them. Where no node fits, `wait_ready` fails at its deadline with `Obstacle::Unschedulable` in the words of the scheduler, and the former version still serves.

## [05]-[TRAFFIC]

`Traffic` says who leads where: routes on a gateway, with a weight for each version, and services as stable names inside the cluster. `publish` takes the cluster from one `Traffic` to the next. Swap both to go back.

Record both before you publish. After an interruption, call `publish` with them in either order, as often as needed. It waits for pods of each version that is new in `next`, reads the services, and refuses before its first change what cannot lead there. Then it changes services and routes, and returns once the gateway has taken every route. What `next` leaves out is removed last.

- Services lead to one version, as Kubernetes gives them no weights
- `Share::leading` picks the largest weight of a split, and at a tie the version its service led to before
- Nodes learn of a new service on their own, mostly within a second, and no request says when all have
- Programs cannot connect to a new service until their node knows it. Later changes leave no such gap
- `Backend::External` leads to sockets outside the cluster. It takes the right to create `endpointslices`, which the role `admin` lacks
- `Namespace::propose_external` says before a change whether the login has that right
- Without a version in its split, a route stays and visitors get 503. `Backend::NOBODY` leads a service to nobody
- State `Protocol::Http2` in `Listener` or `Backend::External` for a gRPC program, or a gateway sends it HTTP/1.1
- `propose_routes` has the [findings](#04-proposal) for each route by its name
- Gateways that are missing or do not serve yet are `Refused`, and so is a route after an older one for the same hostname and path
- `listener` gives the scheme, port and addresses of a gateway
- Without the right to read the gateway, `listener` fails with `PermissionDenied`, and routes work all the same

To take over the name of a service somebody else made, record the `Origin` that `Namespace::adoption` returns and pass it on. `publish` changes the selector of that service and nothing else. Leave it out of `next` to give it back: it leads to its former pods again, and its owner can change the selector without a conflict. Refused are a service another project of yours leads, one that was made again since, and a version whose pods declare no container port for each port of the service.

`leading` names what still leads to a version, routes and services of others included. End the version once that is nothing. Kubernetes then waits for `Listener::drain`, sends the stop signal and gives open connections the time in `stop`.

## [06]-[CLAIMS]

`provide` creates a claim or enlarges it, and `Program::mounts` names it. Claims outlive every version.

- `Storage::Provisioned` takes a storage class, or the default one of the cluster
- `Storage::Nfs` takes a server, a path and mount options. It needs the right to create a `PersistentVolume`
- `Binding::AwaitsConsumer` is no fault, as such a class creates the volume with the first pod
- `Binding::Bound` has the size of the volume, and what the cluster says while it grows
- `consumers` names the pods that mount a claim. End them before you copy its data
- `delete_claim` refuses while pods name the claim, and when somebody made another one under its name
- Ended pods count as well, as the cluster keeps a claim for them. Remove ended tasks first
- Storage classes decide whether data goes with a claim. Files on an NFS server stay

### [06.1]-[FILES]

`open_claim` starts a pod that mounts a claim, to fill, read and remove folders in it while programs go on. Give each content a folder of its own, and let programs mount it with `Mount::folder`.

```rust
use tokio::io::AsyncRead;
use zirbana_kubernetes::files::Folder;

async fn restore(namespace: &Namespace, claim: &str, uid: &str, tools: &Program, archive: impl AsyncRead + Send) -> Result<(), Box<dyn Error>> {
    let within = || Instant::now() + Duration::from_mins(5);
    let files = namespace.open_claim(claim, uid, tools, within()).await?;
    let written = files.write(&Folder::new("restored-7")?, archive).await;
    files.close(within()).await?;
    println!("{}", written?);
    Ok(())
}
```

`tools` names an image with `sh`, GNU `tar` and GNU coreutils. Its login, architectures, memory and processor limits count too, and nothing else of it. Kubernetes gives a new volume with all its files to the group of the first pod that mounts it. State the `user` of your programs, and that pod is this one, so what you write keeps its owners. Without `user`, it takes the group of a pod that mounts the claim at that time.

- `write` fills a hidden folder and gives it its name once everything is on the disk. After a failure, a full volume has its space back
- Archives that stop before their end marks are refused, also between files
- `write` answers with the words of `tar`, such as an attribute the volume cannot keep. It needs Kubernetes 1.30 or later
- When the connection was lost at the very end, `folders` says whether the folder got there. One that is there is whole
- `read` gives an archive of one folder, or of the whole claim without one. It fails when a file changed meanwhile, or the connection was lost
- Archives keep owners by number, modes, links, holes, access lists and attributes, as in [`zirbana-volumes`](../../storage/volumes/README.md)
- `remove` refuses while a running pod mounts the folder, or the whole claim

Programs that mount a whole claim get other files in these steps:
- `stage` loads an archive under a name of yours beside the present files, while programs go on
- It refuses with `Room` when the `needed` bytes are not free, and changes nothing when that name is loaded already
- `exchange` waits until no program mounts the claim, at most until its deadline, and replaces all files. Call it again after an interruption
- `discard` removes what was staged and returns `true`. It returns `false` once `exchange` has begun, which then has to be finished
- `room` says how large the volume is and how much of it is free

Owner and mode of the claim's own folder stay, as Kubernetes would otherwise change those of all files at the next mount. After an exchange, an empty hidden folder remains until the next one. `read` leaves such folders out.

Calls that change files of one open claim take turns, also when you start them at once.

One caller has a claim open at a time. The next `open_claim` waits for it until the deadline and then fails with `InUse`. A pod that never came up goes once the deadline of its own caller has passed. A pod of somebody else under the name `<claim>-files` is `Foreign`.

- Its pod runs as root, as data belongs to the numbers in the archive. Namespaces that admit no root refuse it with `PermissionDenied`
- When its image cannot be pulled, `open_claim` fails with `Refused` after 15 seconds
- With `ReadWriteOnce`, it goes to the node where a program has the claim. With `ReadWriteOncePod`, `open_claim` refuses while a program runs
- When its caller is gone, the pod removes what was filled halfway and ends within 2 minutes. `open_claim` and `delete_claim` remove ended ones
- Callers that lost their pod touch nothing in the pod of the next one. Their operations fail, and they open the claim again

## [07]-[TASKS]

Tasks are programs that end, such as a migration. `prepare_task` creates the pod behind a scheduling gate, so nothing runs before you have recorded its `Attempt`. One that still waits is replaced when its contents changed, such as a renewed login. The cluster runs an attempt once at most, whoever follows it.

After an interruption, give the recorded attempt to `Namespace::task` and supervise it again, from any process and on any day. `before_start` is called while the program has not started. `Dispatch::Retire` withdraws the task then, and lets a running program go on.

| [INDEX] | [OUTCOME] | [MEANING]                                                                                                          |
| :-----: | :-------- | :----------------------------------------------------------------------------------------------------------------- |
|  [01]   | `Exited`  | [`Exit`](../../hosts/service-manager/README.md#08-runs), with a cause where memory, time or the cluster ended it   |
|  [02]   | `Refused` | Program never ran, for the `Obstacle` it has. A refused image gets 15 seconds, a node that fits until the deadline |
|  [03]   | `Retired` | Program never ran, as the task was withdrawn                                                                       |
|  [04]   | `Unknown` | Program may have run. Its node was lost before it reported the end, or somebody removed the pod                    |

- Exit status 0 with a cause is no success, as `Exit::is_success` says. Programs often answer a stop signal with 0
- Tasks have ended once all of their pod has. Nodes often report the end of a container before they know that memory ran out
- Beside a container of yours that runs on, the first report of the node counts
- Where the node never learns why it killed a program, the cause says so. Look at the memory first
- With `KubernetesError::Pending`, the node is silent and the program may still run. Supervise the task again once the node is back or out of service
- Limits count from the start of the program. While nobody follows the task, the cluster ends it after the limit and the time to start together
- `Attempt` prints as one text and is read from it, for records that hold no more
- `Task::progress` answers where a task stands and does not wait
- `Failed` is a task that will not start by itself, as `Refused` says after `supervise`
- `Silent` is a task whose node should have reported the end 50 seconds ago. Its program may still run
- `Task::output` reads the last lines. The cluster drops the log of a pod it ended. Of a failed program, the end stays
- Whoever looks at tasks from time to time can drop `supervise` at any moment and call it again
- `start` and `withdraw` each do one step without a wait. `withdraw` leaves a program that runs alone
- `end` stops a program and waits until it has ended. Its outcome stays readable
- Pods of tasks stay until `Task::remove`. `Namespace::tasks` lists them, also those whose attempt was never recorded

## [08]-[SESSIONS]

- `logs` reads all containers of the pods with your labels, also what they printed before their last restart
- `PodLine` names the pod and the container beside the [`Line`](../../hosts/terminal/README.md#07-logs)
- Kubernetes mixes both streams of a container, so each line counts as standard output
- Without a time from the cluster, a line has the one in `since`, or 1970
- With `follow`, `logs` reads later pods too, up to the time in `until` or until you drop it
- `pod_logs` reads one pod, and ends with it
- With `follow`, it goes on with new pods and restarted containers, and reconnects after a failure. Without it, the stream ends with what is there
- `commands` runs programs in a pod, or in the container of it you name
- `exec` returns what a program printed and fails unless it exits with 0
- `run` returns the status and both streams whole
- `exec` and `run` end after 2 minutes unless `within` says otherwise, and `with_input` gives them their input
- `open` starts a program and returns its [`Process`](../../hosts/terminal/README.md#03-run_with_pipes), a stream without a time limit
- Pass one `Process` to `success` of another to join pods by a pipe
- Kubernetes cannot end a command, so it goes on after the time or once you drop its `Process`
- `interact` connects a command to a terminal or to streams. It answers `None` when the reader of the output left
- `port` opens one connection to a port of a pod

## [09]-[NODES]

`Cluster::drain` cordons a node, evicts its pods and returns the ones that still stand there with the reason. An empty answer means that the node can go.

- Disruption budgets are kept. A pod they hold back is asked again until `Drain::within` is over
- Pods with data in an `emptyDir` volume or without a controller stay, unless `Drain::accepts` names that loss
- Runs that end by themselves are left to finish, unless it names `Loss::Progress`
- Daemon sets, static pods and finished pods do not count
- `take_out_of_service` lets the cluster give up the pods and volumes of a node that is not ready. `return_to_service` undoes it
- Prove first that the machine is off. Otherwise its programs and their replacements write to the same volume
