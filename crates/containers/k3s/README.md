# [K3S_CLUSTERS]

`zirbana-k3s` keeps K3s clusters with embedded etcd as you declare them, on Linux hosts it reaches over SSH. It installs, joins, upgrades, replaces and removes one member at a time, and never takes the quorum from the servers itself. It also takes snapshots, and brings a cluster back from one after all servers were lost.

## [01]-[RUN_A_CLUSTER]

```toml
[dependencies]
fs-err = { version = "3", features = ["tokio"] }
nonempty-collections = "1"
serde_json = "1"
tokio = { version = "1", features = ["time"] }
zirbana-k3s = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>" }
zirbana-kubernetes = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>" }
zirbana-machine = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>" }
```

`run` takes hosts to a cluster with a first program, and then to the next minor release. `replace` and `recover` are for the days on which hosts are lost. The package needs the nightly Rust of [`rust-toolchain.toml`](../../../rust-toolchain.toml).

```rust
#![feature(default_field_values)]

use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;
use std::time::Duration;

use nonempty_collections::{NEVec, nev};
use tokio::time::Instant;
use zirbana_k3s::configuration::{Cluster, Node, NodeName, Token};
use zirbana_k3s::membership::{Step, Topology};
use zirbana_k3s::recovery::{Outcome, Stage};
use zirbana_k3s::release::Release;
use zirbana_k3s::snapshots::Snapshot;
use zirbana_k3s::{Members, Policy};
use zirbana_kubernetes::Owner;
use zirbana_kubernetes::nodes::{Drain, Loss};
use zirbana_kubernetes::program::Program;
use zirbana_machine::Machine;

async fn run(machines: &BTreeMap<NodeName, Machine>, servers: &NEVec<Node>, token: &Token, image: &str) -> Result<Snapshot, Box<dyn Error>> {
    let (current, next) = (declared("v1.36.8+k3s1", servers, token)?, declared("v1.37.4+k3s1", servers, token)?);
    let policy = Policy { drain: Drain { accepts: [Loss::LocalData].into(), .. }, .. };
    let members = Members { topology: &current, machines, policy: &policy, .. };
    converge(members).await?;

    let within = Instant::now() + Duration::from_mins(5);
    let namespace = members.connect().await?.namespace("shop", Owner::new("deployer", "shop")?);
    namespace.create(within).await?;
    let api = namespace.version("api", "r1");
    api.start(api.workload(&Program { image: image.parse()?, .. }), 3, within).await?;

    let snapshot = members.take_snapshot("before-upgrade").await?;
    converge(Members { topology: &next, ..members }).await?;
    Ok(snapshot)
}

fn declared(version: &str, servers: &NEVec<Node>, token: &Token) -> Result<Topology, Box<dyn Error>> {
    let cluster = Cluster { token: token.clone(), pods: nev!["10.42.0.0/16".parse()?], services: nev!["10.43.0.0/16".parse()?], .. };
    Ok(Topology::new(cluster, Release { version: version.parse()?, .. }, servers.clone(), Vec::new())?)
}

async fn converge(members: Members<'_>) -> Result<(), Box<dyn Error>> { Ok(members.converge(Duration::from_mins(30), async |step| println!("{step}")).await??) }

async fn replace(members: Members<'_>, lost: NodeName) -> Result<(), Box<dyn Error>> {
    let fenced = BTreeSet::from([lost]);
    converge(Members { fenced: &fenced, ..members }).await
}

async fn recover(members: Members<'_>, stage: Stage, token: &Token) -> Result<(), Box<dyn Error>> {
    let save = async |stage: Stage| {
        fs_err::tokio::write("recovery.json", serde_json::to_vec(&stage)?).await?;
        Ok::<_, Box<dyn Error>>(())
    };
    let before = async |step: &Step| {
        println!("{step}");
        Ok::<Option<String>, Box<dyn Error>>(None)
    };
    let outcome = members.recover(stage, token, Duration::from_hours(1), save, before).await?;
    println!("{outcome}");
    match outcome {
        Outcome::Recovered { .. } => Ok(()),
        Outcome::Undone | Outcome::Waiting(_) => Err("the cluster is not back".into()),
    }
}
```

`Members` joins what should run with what you can reach:

| [INDEX] | [FIELD]    | [CONTENTS]                                                                                                          |
| :-----: | :--------- | :------------------------------------------------------------------------------------------------------------------ |
|  [01]   | `topology` | Declared cluster: settings, release, servers and agents. It is checked when you build it, and reaches no host       |
|  [02]   | `machines` | [Hosts](../../hosts/machine/README.md) that answer, by the name of their node. Include those that leave the cluster |
|  [03]   | `fenced`   | Nodes whose former host has [stopped for certain](#04-lost_hosts)                                                   |
|  [04]   | `policy`   | Time for an answer, a start and a drain, the losses a drain accepts, and the data that goes with a member           |

`Node` states a name and the addresses other members reach it at. `Token` is any password, and the only one that opens the [snapshots](#06-snapshots) of the cluster. Keep it outside the cluster.

## [02]-[HOSTS]

Hosts need systemd, control groups of version 2, and a login as `root` or `sudo` without a password. They download K3s from GitHub themselves and compare its SHA-256. `Release::downloads` names another server with the same files. Take K3s `v1.33.1` or later, as older releases do not list their [certificates](#031-certificates) as JSON.

- K3s sends the traffic of pods through the interface that has the first address of the node
- `br_netfilter` and `wireguard` are loaded, or `vxlan` for `Traffic::Vxlan`. Where DNF has them in a package, it is installed
- Where SELinux is enforced, the package `k3s-selinux` is installed. Hosts without DNF end in `Unsuitable::Policy` then
- Hosts whose firewall belongs to `firewalld` or `ufw`, which drop the traffic of pods, end in `Unsuitable::Firewall` before a first installation
- `Unsuitable::Firewall` has the command that turns that firewall off
- K3s that somebody else installed stays as it is, and ends in `K3sError::Foreign`

Open the firewall yourself before the first member starts. `Topology::admissions` says which ports a member needs from the others, and `Cluster::forwarded` which connections of pods it passes on, both as rules of [`zirbana-firewall`](../../hosts/firewall/README.md).

Traffic between nodes is encrypted by WireGuard. Take `Traffic::Vxlan` where all members reach each other over a network that encrypts already, such as a mesh.

### [02.1]-[SETTINGS]

`Cluster::settings` and `Node::settings` take further options by their names in the configuration file of K3s. A node goes before its cluster. Options that follow from the declaration, such as `server` or `node-ip`, end in `ReservedOption`.

- K3s checks a value when it starts. A name it does not know is a warning in its log and nothing more
- Traefik and the load balancer of K3s are off. State `disable` yourself to choose, as it replaces that list
- `registries` has logins and mirrors by registry. K3s reads them at a start alone
- Each change here restarts the members it concerns, one after the other. Pods run on, and nothing is downloaded
- `pods` and `services` stay as they were at the first start, as K3s cannot change them

## [03]-[ORDER]

`converge` looks at all hosts, etcd and nodes, runs a command and looks again. Nothing is recorded, so after an interruption you call it again. The same call installs, adds and removes members, upgrades, and gives the cluster another token.

`converge` fails with a `K3sError` when a command fails. Its inner result is `Ok` once every member is as declared, and otherwise the `Reason` for which it waits. Reasons that `is_transient` names pass by themselves, and it waits for them as long as you allow. Commands keep the limits of their `Policy`.

Your closure sees each step first. Without an answer it only reports. With a `Result`, it can stop the call with an error of yours, or withhold a step with `Ok(Some(reason))`, such as a member that your database does not admit yet. The call then waits and ends in `Reason::Withheld` when that lasts.

`Members::next` looks once and answers the next step without a change. `Members::run` carries out the `Command` of a `Step::Run`. Nobody else can make one, so no server leaves without the check of the quorum before it. Run it right away, as it holds for that observation.

- Servers come before agents, and one joins at a time. K3s lets a server vote once it has copied the database
- Healthy servers that leave are drained first, and go after the new ones vote. Lost ones go before, as they count for the quorum
- While a server is away, no other one is restarted or removed if the rest would lose the quorum. `Reason::Margin` names them
- When no host has a state, `converge` starts a new cluster. Pass `Topology::founded` for one that exists, and it ends in `Reason::Stateless` then
- `Reason::NoQuorum` also names servers that lost their disk. When too many did, only a [recovery](#07-recovery) helps
- Clusters of fewer than `3` servers have no API while one of them restarts. Pods run on
- After an interruption, the next call restarts a server before others join, as the setting that founded or joined it could found a second cluster
- After a restart of a server, `converge` waits until one leads the controllers of Kubernetes. Services send visitors to pods that ended until then
- Keep the clocks of the servers in step, as that wait compares the last start of a server with the time in the leases
- `converge` never removes the last server. `uninstall` takes K3s from all hosts
- Upgrades go up by one minor release at a time, and never back. Take the newest patch of each minor release on the way
- Patch releases restart K3s under its pods. Minor releases drain each node before and let it take pods again afterwards
- Members whose [certificates](#031-certificates) end soon restart in their turn, without a drain. The step says so and names the time

Clusters with `3` servers survive the loss of `1`, and those with `5` the loss of `2`. `Exposure` counts by failure domain: give it the zone of each server, and `fatal` has those whose loss takes the quorum.

### [03.1]-[CERTIFICATES]

Certificates of K3s are valid for a year, and K3s renews them at a start in the last 120 days alone. A cluster that nobody touches would stop after a year, so `converge` also restarts members for that. Call it at least once a month, also when nothing changed.

- K3s says itself when its certificates end, through `k3s certificate check`. A renewal is a restart and downloads nothing
- Members restart when K3s warns and less than half is left of the time their certificates had at the last start, so none restarts in vain
- Where you told K3s to issue certificates for a shorter time, call `converge` at least twice within it
- When the certificates of all servers have ended, no server gets ready by itself. `converge` then restarts them at once
- Authorities of the cluster are valid for ten years, and no restart renews them. Events on each node warn a year before

### [03.2]-[TOKENS]

Declare another token to change that of the cluster. Its database opens with one token alone, and K3s compares that at each start with the copy on its own disk. The library reads from that copy which token it is, and starts no server with another one.

- `converge` changes the token through a server that knows the current one, and then restarts all members with the new one
- After a power failure in between, servers fail with the token they had. `converge` starts them with the one that opens their copy, and goes on
- Servers that were off during the change, or a former token that you declare again halfway, go the same way
- `Reason::UnknownToken` has the hash of a token that no host has any more. Declare that token first, and yours afterwards
- Servers let new members in with the token they started with, so one of them restarts before a member joins with a new token

### [03.3]-[DRAINS]

Drains keep disruption budgets and move no pod whose loss you did not accept. `converge` ends in `K3sError::Occupied` with the pods that stay and the reason of each.

- Accept `Loss::LocalData` for minor releases, as the metrics server of K3s has an `emptyDir` volume and stays otherwise
- `Loss::Unmanaged` concerns pods without a controller, which nothing starts again
- `Loss::Progress` ends pods that would end by themselves, such as those of jobs

## [04]-[LOST_HOSTS]

Silent hosts can still run their pods and write to volumes, and K3s cannot tell. `converge` therefore ends in `Reason::Unfenced` until you know that the host stopped, and put its node into `fenced`:

| [INDEX] | [HOST]                      | [PROOF]                                                                        |
| :-----: | :-------------------------- | :----------------------------------------------------------------------------- |
|  [01]   | Answers over SSH            | `members::halt` returns `Halted` once K3s and all of its containers have ended |
|  [02]   | Silent, at a cloud supplier | Supplier reports the server as off or deleted                                  |
|  [03]   | Silent, elsewhere           | Somebody switched it off                                                       |

`converge` then marks the node `out-of-service`, so the cluster gives up its pods and volumes and starts them elsewhere. Nodes that hold nothing any more are deleted.

To replace the host, put the new one into `machines` under the same name, as `replace` in the example expects. Under another name, take the lost node out of the topology and declare the new one. `converge` drops the proof once the node is gone, and at the latest right before the new host becomes a member. End your own record of it at that step, which `Action::new_member` names, or it counts for that host in the next call.

- Stopping the service `k3s` proves nothing, as containers outlive it
- `Reason::Reporting` says that the cluster still hears from a host you named as stopped
- Hosts that come back with a former database are cleared and join again
- `converge` removes the address a server joined through right before that server leaves etcd, or K3s would join again by itself

## [05]-[MAINTENANCE]

Ask before you restart a host for other reasons, such as an update of its kernel:

```rust
use std::error::Error;

use zirbana_k3s::Members;
use zirbana_k3s::configuration::NodeName;
use zirbana_k3s::membership::{Absence, Cordon, Departure};

async fn vacate(members: &Members<'_>, node: &NodeName) -> Result<Absence, Box<dyn Error>> {
    let absence = members.observe().await?.absence(node, Departure::Temporary)?;
    members.drain(node, Cordon::Maintenance).await?;
    Ok(absence)
}
```

`Absence::Interrupting` says that the API is away until the host is back. After the restart, `readmit` with the same `Cordon` lets the node take pods again. `converge` leaves a node alone that you cordoned for maintenance, and `readmit` leaves one alone that somebody else cordoned.

## [06]-[SNAPSHOTS]

Snapshots hold all objects of the cluster and its authorities, and no data of volumes. The token of that time encrypts the authorities alone. Kubernetes secrets are readable in them unless `settings` turns on `secrets-encryption`, so store snapshots as you store secrets.

- K3s takes one on each server every 12 hours and keeps five. `etcd-snapshot-schedule-cron` and `etcd-snapshot-retention` change that
- With `Cluster::snapshots`, K3s also uploads them to a bucket that speaks S3. Without it, they are lost with the disks of the servers
- `take_snapshot` takes one now, on a server that votes. K3s deletes it by itself only when its name begins with `etcd-snapshot`
- `snapshots` lists what the cluster knows, in the bucket and on all disks. `snapshots_on_disk` reads the disks when no server answers
- `expire_snapshots` deletes those you need no longer, and always keeps the newest complete one

Store the list elsewhere, as `Snapshot` can be written with serde. After the loss of all servers, nothing else tells what the bucket has.

`Snapshot::token` is the hash of the token that opens it, and `Token::hash` that of one you have. When you change the token of a cluster, keep the former one for as long as a snapshot needs it.

## [07]-[RECOVERY]

`Stage::from` makes the first stage of a recovery from a `Snapshot`. `Snapshot::opens_with` says beforehand whether you have its token.

`recover` takes that token and hands you each stage before it runs. Save the stage, and give the last one to `recover` with the same token after an interruption. Stages hold no secret. The second closure sees each step of `Rejoining` first, as the one of `converge` does.

| [INDEX] | [STAGE]     | [WORK]                                                                             | [ON_FAILURE]                |
| :-----: | :---------- | :--------------------------------------------------------------------------------- | :-------------------------- |
|  [01]   | `Checking`  | Find the snapshot whole on the disk of a server, or bring it there from the bucket | Nothing changed             |
|  [02]   | `Stopping`  | End K3s and its pods on every host                                                 | `Resuming` starts K3s again |
|  [03]   | `Restoring` | Replace the database of the first server                                           | Call again, no way back     |
|  [04]   | `Clearing`  | Delete the databases of the others                                                 | Call again                  |
|  [05]   | `Starting`  | Start the cluster with one server                                                  | Call again                  |
|  [06]   | `Rejoining` | Bring back all members, delete nodes that are gone, set the declared token         | Call again                  |

- Every declared member has to answer or stand in `fenced`, or the recovery waits before it changes anything
- K3s stops only after the token was compared and the whole snapshot was read, also one from the bucket
- When a host falls silent during `Stopping`, K3s starts again on the others at once, and on that host when it answers
- New hosts stand in `machines` under the declared names, and their former ones in `fenced`
- For the first server, the proof ends with the stage `Restoring`. End your own record of it when you save that stage
- Declare the release that took the snapshot, or a newer one up to the next minor release
- `Outcome::Recovered` names the persistent volumes the snapshot knows. Restore their data yourself
- `Outcome::Waiting` says what only you can do. Call `recover` again with the saved stage afterwards

## [08]-[ACCESS]

`Members::connect` returns a [`zirbana_kubernetes::Cluster`](../kubernetes/README.md) with the rights of an administrator. It reads the login from a server and reaches the API through SSH, so port 6443 needs no way from your program. When its server goes, it goes on with another one. `connect` at the root of the package does the same from the servers alone, for a program that declares no cluster.

That login is a certificate of K3s and ends after a year at the latest. Programs that run for longer connect again.

## [09]-[REMOVAL]

Take a node out of the topology and leave its host in `machines`: `converge` drains it, takes it out of etcd and removes K3s with its rules, networks and files. `uninstall` removes K3s from all of `machines` at once and drains nothing.

Snapshots and the volumes of the local path provisioner stay on the host in both cases. `Policy::deletes` names those that go. Folders where you mounted a disk stay too, without the files of K3s.
