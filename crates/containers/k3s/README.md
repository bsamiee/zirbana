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
use zirbana_k3s::configuration::{Cluster, Node, NodeName, Tokens};
use zirbana_k3s::membership::Topology;
use zirbana_k3s::release::Release;
use zirbana_k3s::snapshots::{Snapshot, Volume};
use zirbana_k3s::{Members, Policy};
use zirbana_kubernetes::Owner;
use zirbana_kubernetes::nodes::{Drain, Loss};
use zirbana_kubernetes::program::Program;
use zirbana_machine::Machine;

const PATIENCE: Duration = Duration::from_mins(30);

async fn run(machines: &BTreeMap<NodeName, Machine>, servers: &NEVec<Node>, password: &str, image: &str) -> Result<Snapshot, Box<dyn Error>> {
    let (current, next) = (declared("v1.36.8+k3s1", servers)?, declared("v1.37.4+k3s1", servers)?);
    let tokens = Tokens { declared: password.parse()?, .. };
    let policy = Policy { drain: Drain { accepts: [Loss::LocalData].into(), .. }, .. };
    let members = Members { topology: &current, tokens: &tokens, machines, policy: &policy, .. };
    members.converge(PATIENCE).finish().await??;

    let within = Instant::now() + Duration::from_mins(5);
    let namespace = members.connect().await?.namespace("shop", Owner::new("deployer", "shop"));
    namespace.create(within).await?;
    let api = namespace.version("api", "r1");
    api.start(api.workload(&Program { image: image.parse()?, .. }), 3, within).await?;

    let snapshot = members.take_snapshot("before-upgrade").await?;
    let mut upgrade = Members { topology: &next, ..members }.converge(PATIENCE);
    while let Some(action) = upgrade.next().await?? {
        println!("{action}");
    }
    Ok(snapshot)
}

fn declared(version: &str, servers: &NEVec<Node>) -> Result<Topology, Box<dyn Error>> {
    let cluster = Cluster { pods: nev!["10.42.0.0/16".parse()?], services: nev!["10.43.0.0/16".parse()?], .. };
    Ok(Topology::new(cluster, Release { version: version.parse()?, .. }, servers.clone(), Vec::new())?)
}

async fn replace(members: Members<'_>, lost: NodeName) -> Result<(), Box<dyn Error>> {
    let fenced = BTreeSet::from([lost]);
    Ok(Members { fenced: &fenced, ..members }.converge(PATIENCE).finish().await??)
}

async fn recover(members: Members<'_>, snapshot: Snapshot) -> Result<Vec<Volume>, Box<dyn Error>> {
    let mut convergence = members.recover(snapshot, PATIENCE);
    while let Some(action) = convergence.next().await?? {
        println!("{action}");
        if let Some(recovery) = convergence.recovery() {
            fs_err::tokio::write("recovery.json", serde_json::to_vec(recovery)?).await?;
        }
    }
    Ok(members.volumes().await?)
}
```

`Members` joins what should run with what you can reach:

| [INDEX] | [FIELD]      | [CONTENTS]                                                                                                          |
| :-----: | :----------- | :------------------------------------------------------------------------------------------------------------------ |
|  [01]   | `topology`   | Declared cluster: settings, release, servers and agents. It is checked when you build it, and reaches no host       |
|  [02]   | `tokens`     | Token every member gets, and [former ones](#032-tokens) that a host or a snapshot may still need                    |
|  [03]   | `machines`   | [Hosts](../../hosts/machine/README.md) that answer, by the name of their node. Include those that leave the cluster |
|  [04]   | `fenced`     | Nodes whose former host has [stopped for certain](#04-lost_hosts)                                                   |
|  [05]   | `unadmitted` | Nodes that may not join yet, such as those your database does not let in                                            |
|  [06]   | `recovery`   | [Return to a snapshot](#07-recovery)                                                                                |
|  [07]   | `policy`     | Time for an answer, a start and a drain, the losses a drain accepts, and the data that goes with a member           |

`Node` states a name and the addresses other members reach it at. K3s keeps that name for good, so state the same one for a host that you rename. `Token` is any password, and the only one that opens the [snapshots](#06-snapshots) of that time. Keep it outside the cluster.

## [02]-[HOSTS]

Hosts need systemd, control groups of version 2 on Linux 5.14 or later, and a login as `root` or `sudo` without a password. They download K3s from GitHub themselves and compare its SHA-256. `Release::downloads` names another server with the same files. A binary that reports another release ends the installation, before K3s starts with it. Take K3s `v1.33.1` or later, as older releases do not list their [certificates](#031-certificates) as JSON.

- K3s sends the traffic of pods through the interface that has the first address of the node
- `br_netfilter` and `wireguard` are loaded, or `vxlan` for `Traffic::Vxlan`. Where DNF has them in a package, it is installed
- Where SELinux is enforced, the package `k3s-selinux` is installed. Hosts without DNF end in `Unsuitable::Policy` then
- Hosts whose firewall belongs to `firewalld` or `ufw`, which drop the traffic of pods, end in `Unsuitable::Firewall` before a first installation
- `Unsuitable::Firewall` has the command that turns that firewall off
- K3s that somebody else installed stays as it is, and ends in `K3sError::Foreign`

Open the firewall yourself before the first member starts. `Topology::policy` says which ports a member opens to the others and to the pods, and which connections of pods it passes on, without a token or a host, as a `HostPolicy` of [`zirbana-firewall`](../../hosts/firewall/README.md).

Traffic between nodes is encrypted by WireGuard. Take `Traffic::Vxlan` where all members reach each other over a network that encrypts already, such as a mesh.

### [02.1]-[SETTINGS]

`Cluster::settings` and `Node::settings` take further options by their names in the configuration file of K3s. A node goes before its cluster. Options that follow from the declaration, such as `server` or `node-ip`, end in `ReservedOption`.

- `Node::reserved` holds memory and CPU back from the scheduler, for programs beside Kubernetes. It takes the place of the kubelet's `system-reserved`
- K3s checks a value when it starts. A name it does not know is a warning in its log and nothing more
- Traefik and the load balancer of K3s are off. State `disable` yourself to choose, as it replaces that list
- `registries` is the text of K3s's `registries.yaml`, with mirrors and logins by registry. K3s reads it at a start alone
- Each change here restarts the members it concerns, one after the other. Pods run on, and nothing is downloaded
- `pods` and `services` stay as they were at the first start, as K3s cannot change them

## [03]-[ORDER]

`converge` looks at all hosts, etcd and nodes, runs an action and looks again. Nothing is recorded, so after an interruption you call it again. The same call installs, adds and removes members, upgrades, gives the cluster another token and brings it back from a snapshot.

`Convergence::next` shows one action at a time, and carries it out when you ask for the next one. Stop asking, and it never runs. `finish` asks until the end.

| [INDEX] | [ANSWER]           | [MEANING]                                                                                  |
| :-----: | :----------------- | :----------------------------------------------------------------------------------------- |
|  [01]   | `Ok(Some(action))` | This `Action` comes next                                                                   |
|  [02]   | `Ok(None)`         | Every member is as declared                                                                |
|  [03]   | `Err(reason)`      | Nothing can be done until this `Reason` is gone, and your patience ended where it may pass |
|  [04]   | `K3sError`         | Action failed                                                                              |

Reasons that `is_transient` names pass by themselves, and `next` waits for them as long as you allow. Actions keep the limits of their `Policy`. With `Duration::ZERO`, the first `next` looks once and answers what would come, without a change.

`Members::observe` answers with the `Status` of each node: its declared role, what is installed on its host, its seat in etcd and its registration in Kubernetes. `Members::plan` decides over such an observation alone, as `next` does.

- Servers come before agents, and one joins at a time. K3s lets a server vote once it has copied the database
- Healthy servers that leave are drained first, and go after the new ones vote. Lost ones go before, as they count for the quorum
- While a server is away, no other one is restarted or removed if the rest would lose the quorum. `Reason::Margin` names them
- When no host has a state, `converge` starts a new cluster
- State `is_founded` in the `Cluster` of one that exists, and `converge` ends in `Reason::Stateless` then
- `Reason::NoQuorum` also names servers that lost their disk. When too many did, only a [recovery](#07-recovery) helps
- Clusters of fewer than `3` servers have no API while one of them restarts. Pods run on
- Once a server votes, systemd removes the setting that founded or joined it, also after your program ended
- With that setting, a server that loses its database could found a second cluster
- After a restart of a server, `converge` waits until one leads the controllers of Kubernetes. Services send visitors to pods that ended until then
- Keep the clocks of the servers in step, as that wait compares the last start of a server with the time in the leases
- If the server that a node joins through stops answering during the join, `converge` waits for it and lets the node join again
- `converge` never removes the last server. `uninstall` takes K3s from all hosts
- Upgrades go up by one minor release at a time, and never back. Take the newest patch of each minor release on the way
- Patch releases restart K3s under its pods. Minor releases drain each node before and let it take pods again afterwards
- Members whose [certificates](#031-certificates) end soon restart in their turn, without a drain. The step says so and names the time

Clusters with `3` servers survive the loss of `1`, and those with `5` the loss of `2`. `Quorum::fatal` counts by failure domain: give it the zone of each server, and it answers with those whose loss takes the quorum.

### [03.1]-[CERTIFICATES]

Certificates of K3s are valid for a year, and K3s renews them at a start in the last 120 days alone. A cluster that nobody touches would stop after a year, so `converge` also restarts members for that. Call it at least once a month, also when nothing changed.

- K3s says itself when its certificates end, through `k3s certificate check`. A renewal is a restart and downloads nothing
- Members restart when K3s warns and less than half is left of the time their certificates had at the last start, so none restarts in vain
- Where you told K3s to issue certificates for a shorter time, call `converge` at least twice within it
- When the certificates of all servers have ended, no server gets ready by itself. `converge` then restarts them one after the other
- Authorities of the cluster are valid for ten years, and no restart renews them. Events on each node warn a year before

### [03.2]-[TOKENS]

State another `declared` token to change that of the cluster, and keep the present one in `former`. A database opens with one token alone, and K3s compares that at each start with the copy on its own disk. The library reads from that copy which token it is, and starts no server with another one.

- `converge` changes the token through a server that knows the current one, and then restarts all members with the new one
- After a power failure in between, servers fail with the token they had. `converge` starts them with the one that opens their copy, and goes on
- Servers that were off during the change, or a former token that you declare again halfway, go the same way
- It looks for a token on the hosts first and then among `former`. `Reason::UnknownToken` has the hash of one that is nowhere
- Servers let new members in with the token they started with, so one of them restarts before a member joins with a new token
- Drop a former token once `converge` is through and no `Snapshot::token` has its `hash`

### [03.3]-[DRAINS]

Drains keep disruption budgets and move no pod whose loss you did not accept. `converge` ends in `K3sError::Occupied` with the pods that stay and the reason of each.

- Accept `Loss::LocalData` for minor releases, as the metrics server of K3s has an `emptyDir` volume and stays otherwise
- `Loss::Unmanaged` concerns pods without a controller, which nothing starts again
- `Loss::Progress` ends pods that would end by themselves, such as those of jobs

## [04]-[LOST_HOSTS]

Silent hosts can still run their pods and write to volumes, and K3s cannot tell. `converge` therefore ends in `Reason::Unfenced` until you know that the host stopped, and put its node into `fenced`:

| [INDEX] | [HOST]                      | [PROOF]                                                               |
| :-----: | :-------------------------- | :-------------------------------------------------------------------- |
|  [01]   | Answers over SSH            | `members::halt` succeeds, as K3s and all of its containers have ended |
|  [02]   | Silent, at a cloud supplier | Supplier reports the server as off or deleted                         |
|  [03]   | Silent, elsewhere           | Somebody switched it off                                              |

`converge` then marks the node `out-of-service`, so the cluster gives up its pods and volumes and starts them elsewhere. Nodes that hold nothing any more are deleted.

To replace the host, put the new one into `machines` under the same name, as `replace` in the example expects. Under another name, take the lost node out of the topology and declare the new one. `converge` drops the proof once the node is gone, and at the latest right before K3s starts on the new host. End your own record of it at that action, whose node `Action::starts` names, or it counts for that host in the next call.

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
use zirbana_k3s::membership::Absence;

async fn vacate(members: &Members<'_>, node: &NodeName) -> Result<Absence, Box<dyn Error>> {
    let absence = members.observe().await?.absence(node)?;
    members.drain(node).await?;
    Ok(absence)
}
```

`Absence::Interrupting` says that the API is away until the host is back. After the restart, `readmit` lets the node take pods again. `converge` leaves a node alone that you drained, and `readmit` leaves one alone that somebody else cordoned.

## [06]-[SNAPSHOTS]

Snapshots hold all objects of the cluster and its authorities, and no data of volumes. The token of that time encrypts the authorities alone. Kubernetes secrets are readable in them unless `settings` turns on `secrets-encryption`, so store snapshots as you store secrets.

- K3s takes one on each server every 12 hours and keeps five. `Cluster::schedule` says how often it takes one and how long it keeps it
- With `Cluster::snapshots`, K3s also uploads them to a bucket that speaks S3. Without it, they are lost with the disks of the servers
- `take_snapshot` takes one now, on a server that votes. K3s deletes it by itself only when its name begins with `etcd-snapshot`
- `snapshots` lists what the cluster knows, in the bucket and on all disks. When no server answers, it reads the disks and adds the list you stored
- `expire_snapshots` deletes those you need no longer, and always keeps the newest complete one

Store the list elsewhere, as `Snapshot` can be written with serde. After the loss of all servers, nothing else tells what the bucket has.

## [07]-[RECOVERY]

`Members::recover` brings the cluster back from a `Snapshot`, and every member with it. State the `Recovery` that you stored in `Members`, and both `recover` and `converge` go on where it stands. These actions come before the usual ones:

| [INDEX] | [ACTION]  | [WORK]                                                                                                | [STAGE]    |
| :-----: | :-------- | :---------------------------------------------------------------------------------------------------- | :--------- |
|  [01]   | `Halt`    | Find the snapshot whole on a server or fetch it from the bucket, then end K3s and its pods everywhere | `Asked`    |
|  [02]   | `Restore` | Replace the database of the first server, and delete those of all others                              | `Begun`    |
|  [03]   | `Start`   | Start the first server                                                                                | `Restored` |

`Convergence::recovery` says where the recovery stands, from the moment the next action would replace a database. Store it before you ask for that action, and give what you stored to `Members` after an interruption, as `recover` in the example does. A restore can then run twice, and never once the cluster is back at work. End your record when the cluster is settled.

- Every declared member has to answer or stand in `fenced`, or nothing is changed
- K3s ends only after the whole snapshot was read and one of `tokens` opens it. `K3sError::UnknownToken` has the hash of the one it needs
- When K3s cannot be ended on a host, it starts again on all others, unless the restore has begun
- No former database starts again beside the restored one, as K3s starts only after all others are deleted
- New hosts stand in `machines` under the declared names, and their former ones in `fenced`
- Declare the release that took the snapshot, or a newer one up to the next minor release
- When all servers were lost again after `Restored`, `recover` restores the snapshot once more, and `converge` ends in `Reason::Stateless`
- `volumes` names the persistent volumes that the cluster knows. Restore their data yourself

## [08]-[ACCESS]

`Members::connect` returns a [`zirbana_kubernetes::Cluster`](../kubernetes/README.md) with the rights of an administrator. It reads the login from a server and reaches the API through SSH, so port 6443 needs no way from your program. When its server goes, it goes on with another one. `connect` at the root of the package does the same from the servers alone, for a program that declares no cluster.

That login is a certificate of K3s and ends after a year at the latest. Programs that run for longer connect again.

## [09]-[REMOVAL]

Take a node out of the topology and leave its host in `machines`: `converge` drains it, takes it out of etcd and removes K3s with its rules, networks and files. `uninstall` removes K3s from all of `machines` at once and drains nothing.

Snapshots and the volumes of the local path provisioner stay on the host in both cases. `Policy::deletes` names those that go. Folders where you mounted a disk stay too, without the files of K3s.
