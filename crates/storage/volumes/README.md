# [VOLUMES]

`zirbana-volumes` keeps directories on a disk or an NFS filesystem of Linux machines and records whose they are. It publishes versions of a dataset to every machine that mounts the filesystem, captures a volume with a pause of its programs, and restores one. The NFS filesystem comes from a machine of your own, or from Amazon EFS, Filestore or Azure Files.

Each operation takes a [`Machine`](../../hosts/machine/README.md), which is this computer or one behind SSH. After an interruption, repeat the call with the same arguments. What a Zirbana deployment does with volumes is in the [design](../../../docs/design/machines.md#051-volumes).

## [01]-[PUBLISH_A_DATASET]

```toml
[dependencies]
jiff = "1"
uuid = "1"
zirbana-machine = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>", features = ["ssh"] }
zirbana-volumes = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>", features = ["machine"] }
```

| [INDEX] | [FEATURE]  | [ADDS]                                          |
| :-----: | :--------- | :---------------------------------------------- |
|  [01]   | `machine`  | Mounts, volumes and the NFS server, on Linux    |
|  [02]   | `archives` | `Summary` of a `tar` archive, without a machine |
|  [03]   | `aws`      | Amazon EFS                                      |
|  [04]   | `google`   | Filestore                                       |
|  [05]   | `azure`    | Azure Files                                     |

Without any feature, the package is `Export`: the address, path, NFS version and transport of a filesystem to mount. Use the nightly Rust in [`rust-toolchain.toml`](../../../rust-toolchain.toml).

This function exports a directory of the machine `files` and mounts it on `first` and `second`. It publishes a folder of this computer from `first` and returns a file of the version as each of them reads it.

```rust
use core::error::Error;
use core::net::{IpAddr, Ipv4Addr};
use core::time::Duration;
use std::path::Path;

use jiff::Timestamp;
use uuid::Uuid;
use zirbana_machine::Machine;
use zirbana_volumes::catalog::{Catalog, Entry, OwnedEntry, Volume};
use zirbana_volumes::mounts::Mount;
use zirbana_volumes::server::{self, Access, Client, Exports, Security};
use zirbana_volumes::versions::Versions;
use zirbana_volumes::{Contents, Export, Host, Network, Permissions, Tree, VolumeError};

const FILES: Ipv4Addr = Ipv4Addr::new(100, 64, 0, 2);

const WITHIN: Duration = Duration::from_mins(5);

async fn open(machine: &Machine, export: Export, volume: Uuid) -> Result<Versions, Box<dyn Error>> {
    let (mount, _) = Mount::share(machine, Path::new("/mnt/files"), export, None, WITHIN).await?;
    let opening = async |catalog: Catalog<String>| match catalog.entry("models").await? {
        Entry::Vacant(entry) => entry.create(volume, Contents::Versions, &Permissions { owner: None, mode: None }, "search".to_owned()).await,
        entry => entry.owned().map(OwnedEntry::volume),
    };
    match mount.catalog::<_, _, VolumeError>(machine, opening).await? {
        Volume::Versions(versions) => Ok(versions),
        Volume::Data(_) => Err("`models` holds no versions".into()),
    }
}

async fn publish(files: &Machine, owner: Uuid, volume: Uuid, [first, second]: [(&Machine, IpAddr); 2], folder: &Path) -> Result<[Option<Vec<u8>>; 2], Box<dyn Error>> {
    let directory = Path::new("/mnt/media/files");
    let client = Client { host: Host::Ipv4(FILES), access: Access { write: true, root: true } };
    let clients = [first, second].map(|(_, address)| (address, client.clone())).into();
    let exports = Exports { directories: [(directory.to_owned(), clients)].into(), security: Security::Plain(Network::Mesh) };
    server::reconcile(files, [(owner, Some(&exports))], WITHIN).await?;
    let export = |address| exports.export(directory, address).ok_or("the machine is no client");

    let (publisher, reader) = (open(first.0, export(first.1)?, volume).await?, open(second.0, export(second.1)?, volume).await?);
    let version = publisher.publish(&Tree::new(Machine::LOCAL, folder), Timestamp::now()).await?;
    let file = reader.tree(version).await?.path().join("labels.json");
    Ok([first.0.read(&file).await?, second.0.read(&file).await?])
}
```

Store `owner` and `volume` before the first call. A folder that did not change has the version it had before, so a repeated `publish` returns the same `VersionId`.

## [02]-[MOUNTS]

`Mount::share` mounts an `Export` and `Mount::disk` a whole disk. Both install the programs they need, write an automount unit that starts before Docker, and wait until the filesystem answers. `Mount` is a value you can store. `observe` says whether the right filesystem is there, how its path is encrypted and whether it comes back after a restart. `release` unmounts it and removes the units.

| [INDEX] | [EXPECTED_DISK]      | [BLANK_DISK]            | [DISK_WITH_A_FILESYSTEM]               |
| :-----: | :------------------- | :---------------------- | :------------------------------------- |
|  [01]   | `Expected::Any`      | Refused                 | Mounted if it has this format          |
|  [02]   | `Expected::Ordered`  | Formatted with the UUID | Mounted if it has this UUID and format |
|  [03]   | `Expected::Recorded` | Refused                 | Mounted if it has this UUID and format |

- Growth: a disk that grew at its supplier grows its filesystem with the next `Mount::disk`
- Clones: a second disk with the same UUID, such as a clone, is refused with `MountRefusal::Duplicate`
- Programs wait for a server that is away and go on when it returns. Operations of this package answer `MountRefusal::Unresponsive` after 5 seconds
- `mounts::release` leaves a list of mounts at once, also those of a server that is gone for good. Unmount the clients before you stop such a server
- Mounts of one server share its connection
- When a mount needs another encryption, `Mount::share` fails with `MountRefusal::OtherTransport` and names the mount that has the connection

Each mount opens 4 connections, or fewer where the `Export` says so. The machine then hands each file back to its server once a program closes it, also on other mounts of NFS 4. With the default of Linux, another machine can wait without end for a file that a program replaces many times a second. For a server with `Security::Mutual`, pass the `handshake::Identity` of the machine to `Mount::share`.

## [03]-[CATALOG]

`Catalog` lists the volumes of one mount with the owner you recorded for each, which is any type that `serde` can write and read. `Mount::catalog` has a lock while your closure runs, which counts on every machine that mounts the filesystem. Name the types of the owner and the error, as in the example. On an NFS export, the machine needs `write` and `root` in its `Access`.

| [INDEX] | [ENTRY]             | [MEANS]                             | [NEXT]                               |
| :-----: | :------------------ | :---------------------------------- | :----------------------------------- |
|  [01]   | `Entry::Vacant`     | No volume has the name              | `create`                             |
|  [02]   | `Entry::Owned`      | Volume and owner are recorded       | `volume`, `assign` for another owner |
|  [03]   | `Entry::Lost`       | Recorded, and its files are missing | Bring them back, or `removal`        |
|  [04]   | `Entry::Unrecorded` | Volume without an owner             | `adopt`                              |

`Catalog::entry` takes the catalog along, and an entry makes one change, so read `owners` and `unrecorded` before it. The change is recorded when its call returns, and the lock stays until your closure ends.

Draw a UUID for each volume, store it, and pass it to `create`. After an interruption, call `create` with the same UUID, and it answers the volume it made. Never use the UUID of a removed volume again.

`Entry::removal` refuses a volume that this machine has mounted elsewhere, for example in a container, or that another machine fills right now. It cannot see the programs of other machines, so stop them first. After an interruption the entry is `Lost`, and a repeated removal finishes it.

Machines that serve the disk themselves do not see the locks of their clients. If such a machine uses the volumes too, mount the export on it as well, and open catalogs through that mount. A catalog on the disk mount is refused with `MountRefusal::Exported` when the whole mount is exported.

### [03.1]-[FILES_ON_THE_MOUNT]

| [INDEX] | [PATH]                             | [HOLDS]                                                                   |
| :-----: | :--------------------------------- | :------------------------------------------------------------------------ |
|  [01]   | `.volumes/lock`                    | UUID of the current record, 36 characters at its start                    |
|  [02]   | `.volumes/<record>.json`           | UUID and owner of each volume, by its name                                |
|  [03]   | `.volumes/<volume>/lock`           | UUID of the current record of this volume                                 |
|  [04]   | `.volumes/<volume>/<record>.json`  | Name of the volume, and which folder has its data or each of its versions |
|  [05]   | `.volumes/<volume>/<folder>/files` | Data, or a version. Its manifest stands beside `files`                    |

To see by hand which folder is `models`, read the record that the `lock` of the volume names. If the catalog is lost, or its `lock` names no record, the next call builds it again from the records of the volumes, with their names and without owners.

Volumes whose `lock` names no record are refused with `VolumeRefusal::Unreadable`, and nothing creates, fills or removes them. A power cut in the middle of that one write could leave a volume so. Its files are whole, and so are its records: the one before the change, and the one the change would have made. Both are safe to choose, as no folder that either of them names is deleted before the write is through. Take the newer to have the change, and write its UUID into the file as root with `echo <record> 1<>lock`.

Files get their final path before a record names them, and nothing is renamed or written over. A machine that lost its lock in an outage therefore changes nothing when it returns: its last step goes through the lock and fails. `VolumeError::Superseded` says that another machine changed the record meanwhile, and `Unwritten` that this one may have lost its lock or its disk failed. Make the same call again after either. Leave the `lock` files where they are, as machines that wait for one would go on beside each other.

Folders that no record names are left over from something that stopped. The next transfer into the volume deletes them, and so do `discard`, a `retain` that changes a version and a removal, as long as no transfer runs.

### [03.2]-[LOOK_AND_CHANGE]

- `Mount::volumes` lists all volumes by UUID, with names, owners, folders, versions, snapshots and restores
- That list takes no lock and changes nothing, so it can be one change behind. Decide nothing from it that writes
- `Mount::volume` opens a volume by its UUID without the catalog, and answers `None` when its directory is gone
- `OwnedEntry::rename` gives a volume another name and moves no file
- `permit` changes `Permissions`. On data it changes the folder itself and none of its files, and restored data gets the same
- On versions, `permit` counts for the next ones, as published files are shared
- `Data::assign` gives the volume to the machine of this handle, and `unassign` to nobody. It stops no program by itself
- `Data::claim` gives it to this machine unless another one has it, and answers whether this machine has it now
- `Mount::directory` and `subpath` answer the paths of a UUID and a folder you stored, without a look
- Reads share the lock of a volume, so they wait for changes alone

`Mount::while_assigned` starts a program that must have the files alone. It runs your future if this machine has the volume, and nobody can take the volume away until the future has ended. For another machine or nobody it answers `None`.

- Its limit covers everything, also a server that does not answer. After the limit it returns an error, so stop what you started
- Keep the limit shorter than the lease of the server, 90 seconds by default. A machine that is cut off for longer loses the lock

## [04]-[VERSIONS]

`Versions::publish` copies a `Tree` of any machine beside the published versions and records it in one step, so no program reads half a version. Files that did not change are hard links to the version before. The name is a digest of all paths, permissions and contents. If the source changes meanwhile, it fails with `VolumeError::Changed` and publishes nothing.

- `review` reads the source and answers its `Summary`: `VersionId`, files and bytes, and how much of it is missing in the volume
- `Publication::publish` publishes exactly what was reviewed
- `list` returns the versions with their size and time of publication
- `tree` and `capture` read one of them, to copy or archive it. `Tree::path` is where programs mount it
- `retain` asks you which versions are needed and deletes those that nobody needed for the duration you state
- While every version stays as it is, `retain` writes nothing
- `renew` starts that duration again. Call it right before programs take an older version, so that no `retain` deletes it meanwhile
- Versions mounted on this machine count as needed
- Versions hold files, folders and links. A socket or device is refused with `VolumeError::SpecialFile`

Files of a version belong to the owner in the `Permissions` of the volume. Do not write to them, as versions share files. One volume takes one transfer at a time, and a second one waits. Readers never wait for it.

## [05]-[CAPTURE_AND_RESTORE]

`Data::snapshots` captures the files of a volume while the programs that write to it stand still. `capture` takes the future that pauses them and awaits it at the right moment, so they stop for the last step alone.

| [INDEX] | [METHOD] | [FILESYSTEM]   | [PROGRAMS_RUN]                        | [PROGRAMS_STAND]                  | [EXTRA_SPACE]                   |
| :-----: | :------- | :------------- | :------------------------------------ | :-------------------------------- | :------------------------------ |
|  [01]   | Clone    | Like XFS       | Nothing                               | Clones all files                  | Changes until `discard`         |
|  [02]   | Copy     | Like ext4, EFS | Copies changes since the last capture | Checks all files, copies the rest | All files, also after `discard` |

`capture` tries on the filesystem itself whether it clones files, as XFS does and ext4 and EFS do not. A copy stays when its capture is discarded, so that the next one sends changes alone.

State the longest time programs may stand still. If a look at all files takes longer than that, `capture` ends with `VolumeError::Slow` and has paused nobody. If the last step takes longer, it ends with the same error at the limit, so programs can go on. On a shared filesystem, `at_server` captures on the machine that serves it, where a look is fastest. Name each machine and mount that writes, as `capture` first flushes what they have not sent yet. This function copies the files of one volume into another and returns where programs find them:

```rust
async fn copy(data: &Data, files: &Machine, writer: (&Machine, &Mount), program: &str, id: Uuid, restored: &Data) -> Result<PathBuf, VolumeError> {
    const LIMIT: Duration = Duration::from_mins(1);
    let snapshots = data.snapshots().at_server(files, Path::new("/mnt/media/files"));
    let pausing = async { Ok::<_, VolumeError>(writer.0.exec(["docker", "pause", program]).await.map(drop)?) };
    let captured = snapshots.capture(id, &[writer], LIMIT, WITHIN, pausing).await;
    drop(writer.0.run(["docker", "unpause", program]).await);
    let capture = captured?;
    let restoration = restored.restoration(id);
    restoration.stage(capture.read().await?).await?;
    let restored = restoration.install().await?;
    restoration.discard().await?;
    capture.discard().await?;
    Ok(restored.path())
}
```

Give each capture a UUID. A repeated call with the same one answers the capture it made and pauses nobody. If a program woke too early, `discard` that capture and take it again. `Snapshots::list` returns captures that were never discarded, for example after an interruption.

`stage` receives a `tar` archive into a folder of its own, while programs go on with the present files. `install` makes that folder the current one and refuses while a program of this machine has the former files mounted. The path of the data changes, so mount what `install` returns. `Restoration::former` has the files from before until `discard` deletes them. `replace` exchanges the files at the path they have, for programs that keep their mount. Use it on a disk alone, as another machine can still see the former files behind that path of a shared filesystem. `Data::empty` works the same way with an empty folder.

`Restoration::copy` takes the files of a mounted folder in place of an archive, for a move to another filesystem. Copy once with `Writers::Running` while programs go on, stop them, and copy again with `Writers::Stopped`, which transfers the difference alone. Only the last one can be installed. It takes the machines and mounts that wrote and flushes them first, as a closed file can still wait on its client. Files the volume already has are cloned or copied from its present folder, so a move back sends little, and no write reaches the files from before. An NFS source is read past the cache of its attributes, so the last copy has what other machines wrote until they stopped. `Tree::copy` does the same between folders of a machine that belong to no catalog.

Where the filesystem takes no access control lists or extended attributes, as NFS at Amazon EFS, files are copied without them and the answer names what is missing. The copy with running programs finds that out, so the one with stopped programs reads the files once. `Tree::copy` returns it in `Copied::attributes`, to pass to the next copy.

Both answer the words of `rsync` or `tar` about attributes the target cannot keep, such as access lists on EFS, and an empty text if it keeps all. Store them, as a repeated call has none. Labels of SELinux belong to the host and are left out. Contents that do not arrive are an error.

Volumes with versions restore the same way, and `install` returns the version the archive was made of. `Summary::read` computes the `VersionId` of an archive while it passes, also on a Mac. It is the one a machine computes for the unpacked files, so it proves a stored archive without unpacking it. Pipes and devices have no content to compare, and `uncovered` counts them.

## [06]-[OWN_SERVER]

`server::reconcile` exports directories of mounted disks to the machines you name, as in the [example](#01-publish_a_dataset).

Give each project or environment that exports from a machine an owner UUID that stays the same. `reconcile` takes everything an owner exports from that machine, for one owner or more at once. Call it again to change directories, clients or the certificate, and with `None` to end the exports. An owner that exports nothing there has nothing to end, so you can name each one that may have left. Files stay in every case.

- Clients are named by the address the server sees. Open `server::PORT` in your firewall for these addresses alone
- `Client::host` is the address or name of the server as this client dials it, and becomes `Export::host`
- `Access::root` lets `root` of the client act as `root` on the files, which programs in containers and changes of ownership need
- Export a directory below the mount, by its own path and not through a link
- Records of the server stand in `.nfsd` at the top of the disk, which clients of the whole disk could change

`reconcile` reads the table of the kernel's exports when it is done. `ServerError::Closed` names a client that does not get in, with what `exportfs` said about it, and `ServerError::Open` a line of another file that opens a directory of yours to somebody you did not name, or to a client of yours with other rights. `exportfs` takes the first line for a directory and client, so one in `/etc/exports` would replace yours.

### [06.1]-[HOST_NEEDS]

`obstacles` changes no setting and installs nothing. It returns what stands in the way as `Obstacle` values, which you can store and print. `reconcile` returns the same ones in `ServerError::Obstacles` before it changes anything.

| [INDEX] | [NEEDED]                                        | [FOR]                                                                      |
| :-----: | :---------------------------------------------- | :------------------------------------------------------------------------- |
|  [01]   | `root` with rights over the kernel, and systemd | Kernel server, which containers without privileges may not start           |
|  [02]   | Module `nfsd` of the kernel                     | Every export                                                               |
|  [03]   | `nfs-utils` 2.6.3 or later                      | Server scope that stays the same on another machine                        |
|  [04]   | `/` on a filesystem, not on an overlay          | NFS 4, which exports each folder above yours, up to `/`                    |
|  [05]   | No exports of somebody else                     | Versions and records of the one server a host has, set by the first export |
|  [06]   | TLS handshake in the kernel, and `ktls-utils`   | `Security::Mutual`, on the server and on each client                       |

Debian 13, Ubuntu 24.04 and EL 10 have such an `nfs-utils`. Debian 12, Ubuntu 22.04 and EL 9 do not. The package is installed from the distribution. On Debian and Ubuntu, `rpcbind` comes along and answers at port 111, which NFS 4.2 does not use, so close it in the firewall.

### [06.2]-[ENCRYPTION]

`Security::Plain` says why the path needs no TLS and goes into the plan. `Security::Mutual` takes an `Identity`: the certificate of this machine, and the authorities whose certificates it accepts. The server then refuses every client without TLS or without such a certificate. Each certificate of these authorities passes, so the addresses still say which machine mounts what.

- Each client has one connection to a server for all it mounts there, with the transport of its first mount
- Owners can choose different transports for different clients. `Obstacle::Transport` names clients that another owner serves over another one
- To change the transport of your own exports, unmount their clients first. `Obstacle::Connected` names those that are still there
- Clients pass their own identity to `Mount::share`, which gives it to `tlshd`
- Other programs that mount call `handshake::reconcile` with `Role::Client`
- `tlshd` has one certificate for each `Role` of a machine. When it has more than one owner, it takes the one that all accept and that ends last
- `HandshakeError::Authorities` names owners that accept no common certificate
- `Authentication::Server` encrypts without a certificate of the client. `handshake::trust` names the authorities, or takes those of the machine
- Authorities that a machine trusts for its mounts never let a client into its server
- Certificates are read at each new connection. A renewed one ends no mount, and connections made before go on with their keys
- While an authority is replaced, give each side the certificates of the former and the next one

### [06.3]-[ANOTHER_MACHINE]

File handles come from the filesystem and its UUID. The records of the clients and the scope of the server stand on the disk, as do its [exclusions](#064-clients). To move a disk to another machine:
1. Call `reconcile` on the former machine with `None` for every owner that leaves, all in one call, and detach the disk
2. Attach it to the other machine at the same path, and call `reconcile` there with every owner that exports from it
3. Move the address, or the name the clients dial. Programs wait meanwhile

Programs go on with their open files and locks when all served disks of a machine move together to one that serves nothing yet. State all of their owners in one call, once the last disk is attached. The records of all clients stand on one of these disks, and the first call decides which records the new server begins with. It also begins to answer then, and a client gets an error for a filesystem that is not exported yet.

- Former machines that were lost need step 1 when they come back. The disk can be gone by then
- Clients that reach a server without their export get an error in place of a wait, so export before you move the address
- Move the address right after. Clients have the grace period of the server to claim their locks, 90 seconds by default
- Client records stand on one disk of a server. When its last directory leaves, they move to a disk that stays, and the server restarts
- Disks that leave alone, or join a machine that already exports, bring no client records, so their clients lose their locks
- While the disk with the client records is away, the server does not start. `ServerError::Detached` names it with its owners

### [06.4]-[CLIENTS]

`observe` returns the exports of an owner with their transport, whether the server and `tlshd` run as `reconcile` left them, and the sessions of its clients. `Observation::admits` compares the exports with the ones you want. A session has the name a client gives itself, the time since it last renewed its lease, and its `Presence`. `Confirmed` holds files or can take them, `Courtesy` has been silent for longer than its lease.

NFS 4 reports sessions per server and not per directory. Unmount the clients that `observe` lists before you end their export or stop the machine, as a program with an open file cannot end while its server is away.

`exclude` proves that a machine can no longer write, also one that is only cut from the network and returns later. The answer is an `Exclusion`, which only this function makes.

1. Addresses leave the export, and the server asks for the rights of every request again
2. Answers from before the change cannot arrive late, as the process that gives them restarts
3. Sessions of these addresses end in the kernel, which waits for the requests they had under way

Open files and locks of the machine end with its sessions, on every filesystem of that server. The exclusion stands on the disk. It holds through restarts, through another call of `reconcile` and on every machine that takes over the disk, until `Exclusion::lift` on the one that serves it. Store it as JSON to lift it later, and find those of an owner in `Observation::exclusions`, by the UUID of their `request`. Give `exclude` a request UUID and repeat it with the same one after a lost reply. It fails with `ServerError::Open` while a line of another file still lets the machine in. It also fails with `ServerError::Sessionless` when somebody turned NFS 3 on again, as nobody can wait for requests without a session.

### [06.5]-[HOST_CHANGES]

| [INDEX] | [PATH]                                                     | [HOLDS]                                                       |
| :-----: | :--------------------------------------------------------- | :------------------------------------------------------------ |
|  [01]   | `/etc/exports.d/zirbana-volumes.exports`                   | Exports of all owners                                         |
|  [02]   | `/etc/exports.d/zirbana-volumes.json`                      | Record of these exports, with owners and disks                |
|  [03]   | `/etc/nfs.conf.d/zirbana-volumes.conf`                     | Scope, NFS 4.2 as only version, folder for the client records |
|  [04]   | `/etc/systemd/system/{nfs-server,nfsdcld,tlshd}.service.d` | Order after the disks, and the settings of `tlshd`            |
|  [05]   | `/etc/tlshd/zirbana-volumes`                               | Certificate with key, and authorities, of each role           |
|  [06]   | `<mount>/.nfsd`                                            | Client records, scope and exclusions, also after the last one |

Exports and settings that others add later stay as they are, and count for the same server. The last owner takes the first five along and stops the server. If exports of others are left, it starts again with the settings of the distribution.

## [07]-[SUPPLIERS]

`SharedFilesystem`, `MountTarget` and `Snapshot` are resources of [`zirbana-accounts`](../../cloud/accounts/README.md), which orders, finds, adopts, changes and removes them. This function orders a filesystem at Amazon EFS with a mount target in one subnet, and mounts it on a machine.

```rust
use zirbana_accounts::Supplier;
use zirbana_accounts::aws::Account;
use zirbana_volumes::Locality;
use zirbana_volumes::filesystems::{Files, MountTarget, MountTargetRequest, Redundancy, Request, SharedFilesystem, Throughput};

async fn order(account: &Account, [owner, target]: [Uuid; 2], subnet: &str, machine: &Machine, place: &Locality) -> Result<Mount, Box<dyn Error>> {
    let (filesystems, targets): (&dyn Supplier<SharedFilesystem>, &dyn Supplier<MountTarget>) = (account, account);
    let request = Request { redundancy: Redundancy::Regional, throughput: Some(Throughput::Elastic), .. };
    let (_, filesystem) = filesystems.order(&request, owner, None, &[request], WITHIN).await?;
    targets.order(&MountTargetRequest { filesystem: &filesystem, subnet, security_groups: None }, target, None, &[], WITHIN).await?;
    let export = account.export(&filesystem, place).await?;
    Ok(Mount::share(machine, Path::new("/mnt/assets"), export, None, WITHIN).await?.0)
}
```

Store both UUIDs before the first call. A repeated order finds what the first one bought, also after a lost reply. The request is stated as a change as well, because EFS refuses connections without TLS only by a policy that a finished filesystem takes. Mount targets are refused until then.

Each `Request` has the same settings, whatever the supplier. A setting you leave out is chosen by the supplier in an order and kept in a change. `Capabilities` name the settings that an order needs, those that are fixed by it and those that can change. Any other setting is refused before a request is sent. Where `Tls` can change, every request requires it.

| [INDEX] | [SUPPLIER]  | [NEEDED]                 | [FIXED_BY_THE_ORDER]      | [CHANGEABLE]                      |
| :-----: | :---------- | :----------------------- | :------------------------ | :-------------------------------- |
|  [01]   | Amazon EFS  | None                     | Redundancy                | `throughput`, `automatic_backups` |
|  [02]   | Filestore   | `capacity`, `connection` | Redundancy, tier, network | `capacity`, `iops`                |
|  [03]   | Azure Files | `capacity`               | Redundancy                | `capacity`, `iops`, `throughput`  |

| [INDEX] | [SUPPLIER]  | [MOUNT_TARGETS]      | [OWNER_OF_A_TARGET]                             | [ENCRYPTION] | [SNAPSHOTS] |
| :-----: | :---------- | :------------------- | :---------------------------------------------- | :----------- | :---------- |
|  [01]   | Amazon EFS  | One per zone         | Tag `owning-request/<subnet>` on its filesystem | Tunnel       | None        |
|  [02]   | Filestore   | Part of the instance | None                                            | None         | Yes         |
|  [03]   | Azure Files | One per network      | Tag of the private endpoint                     | Tunnel       | Yes         |

`Files::export` returns what a machine mounts. State its network and zone as a `Locality`: a mount target of another network is left out, and one in the same zone comes first. `SharedFilesystem::export_at` gives the export of a single target without a request. `Files::mount_targets` and `Files::snapshots` list what belongs to a filesystem.

Once `Observation::is_ready` holds for a `Snapshot`, its supplier has taken it and programs can write again. `Snapshot::path` is its folder below the mount. Azure shows that folder about 30 seconds later, and only for a share that was mounted before the snapshot, so wait until it is there before you read it.

`automatic_backups` turns the daily backups that AWS makes of an EFS filesystem on or off. With `None`, AWS decides: it makes them for a new filesystem that is `Zonal`, and none for a `Regional` one. `compare` then names no difference, whatever the filesystem has. AWS keeps each backup for 35 days and charges for it, also after you turn them off or delete the filesystem. Reading a filesystem takes the right `elasticfilesystem:DescribeBackupPolicy`, and a change `elasticfilesystem:PutBackupPolicy`.

Amazon EFS puts a `Zonal` filesystem into the zone of its account, which `Account::in_zone` takes as a name or an ID. EFS takes names alone, so an ID also needs the right `ec2:DescribeAvailabilityZones`.

### [07.1]-[PRICES_AND_LIMITS]

`Offers::offer` says what an order costs and which limits of the account it takes from. It orders nothing. This function refuses an order that the account has no room for, and otherwise returns what to show before it is placed:

```rust
use jiff::Timestamp;
use zirbana_accounts::aws::Account;
use zirbana_volumes::filesystems::Request;
use zirbana_volumes::offers::{Offers, Order};

async fn review(account: &Account, request: Request<'_>) -> Result<String, Box<dyn Error>> {
    let offer = account.offer(Order::Filesystem { request, current: None }, Timestamp::now()).await;
    match offer.exceeded().next() {
        Some(quota) => Err(quota.to_string().into()),
        None => Ok(offer.to_string()),
    }
}
```

`Order` is a filesystem, a mount target or a snapshot. It may lack what does not exist yet, such as the network of a `Request`. With its `current`, the order of a filesystem is a change: settings you leave out stay as they are, the price is the one after the change, and limits count what is added.

| [INDEX] | [SUPPLIER]  | [FIXED]                                                | [BY_USE]                                                         |
| :-----: | :---------- | :----------------------------------------------------- | :--------------------------------------------------------------- |
|  [01]   | Amazon EFS  | Provisioned throughput                                 | Stored files, elastic throughput, backups, traffic between zones |
|  [02]   | Filestore   | Capacity, with `iops` also instance and each of them   | Traffic between zones                                            |
|  [03]   | Azure Files | Size, performance above the free one, private endpoint | Endpoint traffic, snapshots beyond the size of the share         |

- `Offer::estimate` is an [`Estimate`](../../cloud/costs/README.md#04-prices). `fixed` adds up what is due however much you use
- `Estimate::metered` returns the rate of everything that follows from use. `Estimate::rate` has no answer while there is such a part
- `Estimate::gaps` name a price list that could not be read as `Gap::Unread`, and what the list does not state as `Gap::Omitted`
- `Offer::quotas` has a `Quota` or an error for each limit. Prices and limits are read apart, so one can fail without the other
- Limits of a single filesystem name it, such as `Mount targets per Availability Zone euc1-az2 of fs-1`
- Largest size or throughput of such a filesystem is listed only when the order goes beyond it
- `Offers::estimate` asks for the price alone, and `Offers::quotas` for the limits

What a supplier does by itself counts too:
- AWS makes daily backups of a new filesystem in one zone and charges for them. Their price names `automaticBackups`, which turns them off
- AWS takes off provisioned throughput what the stored files include, so the amount is the one of an empty filesystem
- Azure picks `iops` and `throughput` that you leave out. The estimate asks it which
- Snapshots of Filestore take their space from the instance and cost nothing beside it
- Filestore rates that fall with the amount are named in `gaps`, as the amounts of all your instances count together

| [INDEX] | [SUPPLIER]   | [RIGHTS]                                                                                        |
| :-----: | :----------- | :---------------------------------------------------------------------------------------------- |
|  [01]   | AWS          | `pricing:GetProducts`, `ec2:DescribeSubnets`                                                    |
|  [02]   | AWS          | `servicequotas:ListServiceQuotas`, `servicequotas:ListAWSDefaultServiceQuotas`                  |
|  [03]   | Google Cloud | `roles/file.viewer` and `roles/cloudquotas.viewer`, with Cloud Billing and Cloud Quotas enabled |
|  [04]   | Azure        | Actions of `Microsoft.FileShares/locations`                                                     |

## [08]-[ERRORS]

Errors answer `kind()` with a `std::io::ErrorKind`, and suppliers with `ProviderError`.
