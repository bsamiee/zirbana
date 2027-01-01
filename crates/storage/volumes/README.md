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

Without any feature, the package is `Export`, the address, path, NFS version and transport of a filesystem to mount, and `Throughput`, the rate a filesystem at a supplier is ordered with. Use the nightly Rust in [`rust-toolchain.toml`](../../../rust-toolchain.toml).

This function exports a directory of the machine `files` and mounts it on `first` and `second`. It publishes a folder of this computer from `first` and returns a file of the version as each of them reads it.

```rust
use core::error::Error;
use core::net::{IpAddr, Ipv4Addr};
use core::time::Duration;
use std::path::Path;

use jiff::Timestamp;
use uuid::Uuid;
use zirbana_machine::Machine;
use zirbana_volumes::mounts::Mount;
use zirbana_volumes::server::{self, Access, Exports};
use zirbana_volumes::{Dataset, Export, Host, Permissions, Tree, Volume};

const FILES: Ipv4Addr = Ipv4Addr::new(100, 64, 0, 2);

const WITHIN: Duration = Duration::from_mins(5);

async fn open(machine: &Machine, export: Export, volume: Uuid) -> Result<Volume<Dataset>, Box<dyn Error>> {
    let mount = Mount::share(machine, Path::new("/mnt/files"), export, None, WITHIN).await?;
    Ok(mount.create(machine, volume, &Permissions { .. }, &"search").await?)
}

async fn publish(files: &Machine, owner: Uuid, volume: Uuid, [first, second]: [(&Machine, IpAddr); 2], folder: &Path) -> Result<[Option<Vec<u8>>; 2], Box<dyn Error>> {
    let directory = Path::new("/mnt/media/files");
    let clients = [first, second].map(|(_, address)| (address, Access { write: true, root: true })).into();
    let exports = Exports { directories: [(directory.to_owned(), clients)].into(), .. };
    server::reconcile(files, [(owner, Some(&exports))], WITHIN).await?;
    let export = exports.export(directory, Host::Ipv4(FILES)).ok_or("the directory is not exported")?;

    let version = open(first.0, export.clone(), volume).await?.publish(&Tree::new(Machine::LOCAL, folder), Timestamp::now()).await?;
    let file = open(second.0, export, volume).await?.tree(version)?.path().join("labels.json");
    Ok([first.0.read(&file).await?, second.0.read(&file).await?])
}
```

Store `owner` and `volume` before the first call. A folder that did not change has the version it had before, so a repeated `publish` returns the same `VersionId`.

## [02]-[MOUNTS]

`Mount::share` mounts an `Export` and `Mount::disk` a whole disk. Both install the programs they need, write an automount unit that starts before Docker, and wait until the filesystem answers. `Mount` is a value you can store. `observe` says whether the right filesystem is there, encrypted as its `Export` asks, and whether it comes back after a restart. `release` unmounts it and removes the units.

`Mount::review` answers before a change what `Mount::disk` would do: the filesystem it would mount, or the `MountRefusal` in its way. For NFS, `Mount::shows` says whether a mount you stored is the one an `Export` asks for. Release it first if it is not. A `Mount::share` that fails takes back what it installed, so you can try another `Export` at the same path.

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

State the `Version` a server speaks. For one you do not know, `Version::Negotiated` lets `mount.nfs4` begin with the highest version of NFS 4 and step down until the server agrees.

Each mount opens 4 connections, or fewer where the `Export` says so. The machine then hands each file back to its server once a program closes it, also on other mounts of NFS 4. With the default of Linux, another machine can wait without end for a file that a program replaces many times a second. For a server with an identity, pass the `handshake::Identity` of the machine to `Mount::share`.

## [03]-[RECORDS]

Each volume has a UUID, a directory for its files and one record beside that directory, with the owner you gave it. An owner is any value that `serde` can write and read. `Volume<Data>` holds one set of files that programs write, and `Volume<Dataset>` published versions that they read. The type you ask for decides what `create` makes, and a volume that holds the other one is refused. Changes of a volume take its lock, which counts on every machine that mounts the filesystem. On an NFS export, the machine needs `write` and `root` in its `Access`.

| [INDEX] | [METHOD]               | [RESULT]                                                                       |
| :-----: | :--------------------- | :----------------------------------------------------------------------------- |
|  [01]   | `Mount::create`        | New volume, or the one this owner has under the UUID                           |
|  [02]   | `Mount::volume`        | Volume by its UUID, and `None` when nobody created it or its directory is gone |
|  [03]   | `Mount::records`       | All volumes by UUID, with owner, versions, captures and restores               |
|  [04]   | `Volume::change_owner` | Same volume under another owner. No file moves                                 |
|  [05]   | `Mount::removable`     | Owner of a volume that nothing uses, for a review before its removal           |
|  [06]   | `Mount::remove`        | Asks your closure about the owner and deletes the volume, both under its lock  |

Draw a UUID for each volume, store it, and pass it to `create`. After an interruption, call `create` with the same UUID and owner, and it answers the volume it made. Never use the UUID of a removed volume again.

| [INDEX] | [REFUSAL]    | [MEANS]                                                 | [NEXT]                                             |
| :-----: | :----------- | :------------------------------------------------------ | :------------------------------------------------- |
|  [01]   | `Vacant`     | Nobody created a volume with this UUID                  | `create`                                           |
|  [02]   | `Taken`      | `create` found the volume of another owner              | `change_owner`, if that owner gave it up           |
|  [03]   | `Missing`    | Its directory is gone, or its removal stopped half way  | Bring the directory back, or `remove`              |
|  [04]   | `Unreadable` | Its files are there, and no record that anyone can read | [Choose a record](#031-files_on_the_mount) by hand |
|  [05]   | `Data`       | It holds files that programs write, and no versions     | Open it as `Volume<Data>`                          |
|  [06]   | `Dataset`    | It holds versions, which no program writes to           | Open it as `Volume<Dataset>`                       |

`VolumeError::Volume` has such a `VolumeRefusal` with its host and path. Refusals of single operations stand with those below.

`remove` refuses a volume that this machine has mounted elsewhere, for example in a container, or that another machine fills right now, with `InUse` or `Busy`. It cannot see the programs of other machines, so stop them first. Its closure gets the recorded owner, or `None` when nobody created the volume, and an error from it keeps everything. A machine that lost its lock meanwhile deletes nothing.

`Volume::contents` is what the volume held when your last call on this handle ended, as each call brings it up to date. `read` does that alone, for what other machines changed since. `records` takes no lock and changes nothing, so it can be one change behind. Decide nothing from it that writes.

Machines that serve the disk themselves do not see the locks of their clients. If such a machine uses the volumes too, mount the export on it as well, and open volumes through that mount. A volume on the disk mount is refused with `MountRefusal::Exported` when the whole mount is exported.

### [03.1]-[FILES_ON_THE_MOUNT]

| [INDEX] | [PATH]                             | [HOLDS]                                                      |
| :-----: | :--------------------------------- | :----------------------------------------------------------- |
|  [01]   | `.volumes/<volume>.lock`           | UUID of the current record at its start. Empty once removed  |
|  [02]   | `.volumes/<volume>.<record>.json`  | Owner, and which folder has the data or each of the versions |
|  [03]   | `.volumes/<volume>.*.transfer`     | Lock of the machine that fills a folder, one per direction   |
|  [04]   | `.volumes/<volume>/<folder>/files` | Data, or a version. Its `manifest` stands beside `files`     |
|  [05]   | `.volumes/<volume>.removed`        | What a removal that stopped has not deleted yet              |
|  [06]   | `.volumes/<volume>/<folder>/<id>`  | Files from before the restore `<id>`, while `install` runs   |

To see by hand whose a volume is and which folder has its files, read the record that its `lock` names.

Volumes whose `lock` names no record are refused with `VolumeRefusal::Unreadable`, and nothing creates, fills or removes them. A power cut in the middle of that one write could leave a volume so, as could a deleted `lock`. Its files are whole, and so are its records: the one before the change, and the one the change would have made. Both are safe to choose, as no folder that either of them names is deleted before the write is through. Take the newer to have the change, and write its UUID into the file as root with `echo <record> 1<>.volumes/<volume>.lock`.

Files get their final path before a record names them, and on a shared filesystem nothing in a volume is renamed or written over. A machine that lost its lock in an outage therefore changes nothing when it returns: its last step goes through the lock and fails. `VolumeRefusal::Superseded` says that another machine changed the record meanwhile, and `Unwritten` that this one may have lost its lock or its disk failed. Make the same call again after either. Leave the `lock` files where they are, as machines that wait for one would go on beside each other. `remove` leaves it too, as an empty file, so a `create` that waited for it makes the volume anew.

Folders that no record names are left over from something that stopped. The next transfer into the volume deletes them, and so do `discard` and `retain`, as long as no transfer runs.

### [03.2]-[PERMISSIONS_AND_MACHINES]

- `permit` changes `Permissions`. On data it changes the folder itself and none of its files, and restored data gets the same
- On versions, `permit` counts for the next ones, as published files are shared
- `assign` gives a `Volume<Data>` to the machine of this handle, and `unassign` to nobody. It stops no program by itself
- `claim` gives it to this machine unless another one has it, and answers whether this machine has it now
- `Mount::directory` and `subpath` answer the paths of a UUID and a folder you stored, without a look
- Reads share the lock of a volume, so they wait for changes alone

`Mount::while_assigned` starts a program that must have the files alone. It runs your future if this machine has the volume, and nobody can take the volume away until the future has ended. For another machine or nobody it answers `None`.

- Its limit covers everything, also a server that does not answer. After the limit it returns an error, so stop what you started
- Keep the limit shorter than the lease of the server, 90 seconds by default. A machine that is cut off for longer loses the lock

## [04]-[VERSIONS]

`Volume::publish` copies a `Tree` of any machine beside the published versions and records it in one step, so no program reads half a version. Files that did not change are hard links to the version before. The name is a digest of all paths, permissions and contents. If the source changes meanwhile, it fails with `VolumeRefusal::Changed` and publishes nothing.

- `review` reads the source and answers its `Summary`: `VersionId`, files and bytes, and how much of it is missing in the volume
- `Publication::publish` publishes exactly what was reviewed
- `contents` has the versions with their size and time of publication
- `tree` reads one of them. `Tree::path` is where programs mount it, and `Tree::archive` makes a `tar` archive of it
- `unpack` publishes the version of an archive again. If that holds another one, it fails with `VolumeRefusal::OtherVersion` and publishes nothing
- `retain` asks you which versions are needed, deletes those that nobody needed for the duration you state and returns their IDs
- While every version stays as it is, `retain` writes nothing
- `renew` starts that duration again. Call it right before programs take an older version, so that no `retain` deletes it meanwhile
- Versions mounted on this machine count as needed
- Versions hold files, folders and links. A socket or device is refused with `VolumeRefusal::Special`

Files of a version belong to the owner in the `Permissions` of the volume. Do not write to them, as versions share files. A volume takes one version at a time, and a second one waits. Readers never wait for it.

## [05]-[CAPTURE_AND_RESTORE]

Beside the files its programs use, a `Volume<Data>` keeps other sets of files, each under a UUID you give it. Repeat a call with the same UUID after an interruption, and it goes on or answers what is there already.

| [INDEX] | [METHOD]  | [RESULT]                                                                  |
| :-----: | :-------- | :------------------------------------------------------------------------ |
|  [01]   | `capture` | Present files as they were at one moment, as a `Tree`                     |
|  [02]   | `stage`   | Files of a `tar` archive, ready to install                                |
|  [03]   | `copy`    | Files of a mounted folder as they were at one moment, ready to install    |
|  [04]   | `empty`   | No files, ready to install                                                |
|  [05]   | `install` | Puts what is ready in the place of the present files and answers its path |
|  [06]   | `former`  | Path of the files from before an `install`                                |
|  [07]   | `discard` | Deletes what stands under the UUID. After an `install`, the former files  |

Programs that write have to stand still for a capture. `capture` takes the future that pauses them and awaits it at the right moment, so they stop for the last step alone.

| [INDEX] | [METHOD] | [FILESYSTEM]   | [PROGRAMS_RUN]                        | [PROGRAMS_STAND]                  | [EXTRA_SPACE]                   |
| :-----: | :------- | :------------- | :------------------------------------ | :-------------------------------- | :------------------------------ |
|  [01]   | Clone    | Like XFS       | Nothing                               | Clones all files                  | Changes until `discard`         |
|  [02]   | Copy     | Like ext4, EFS | Copies changes since the last capture | Checks all files, copies the rest | All files, also after `discard` |

`capture` tries on the filesystem itself whether it clones files, as XFS does and ext4 and EFS do not. A copy stays when its capture is discarded, so that the next one sends changes alone.

`Pause::limit` is the longest time programs may stand still, one minute unless you state another. If a look at all files takes longer than that, `capture` ends with `VolumeRefusal::Slow` and has paused nobody. If the last step takes longer, it ends with the same error at the limit, so programs can go on. On a shared filesystem, `Volume::at_server` reads and writes the files on the machine that serves them, where a look is fastest. `Pause::writers` names each machine and mount that writes, as `capture` first flushes what they have not sent yet. This function copies the files of one volume into another and returns where programs find them:

```rust
async fn copy(data: Volume<Data>, files: &Machine, writer: (&Machine, &Mount), program: &str, id: Uuid, restored: &mut Volume<Data>) -> Result<PathBuf, VolumeError> {
    let mut data = data.at_server(files, Path::new("/mnt/media/files"));
    let pausing = async { Ok::<_, VolumeError>(writer.0.exec(["docker", "pause", program]).await.map(drop)?) };
    let captured = data.capture(id, Pause { writers: &[writer], .. }, pausing).await;
    drop(writer.0.run(["docker", "unpause", program]).await);
    restored.stage(id, captured?.archive().await?).await?;
    let path = restored.install(id).await?;
    restored.discard(id).await?;
    data.discard(id).await?;
    Ok(path)
}
```

Captures and restores of different programs do not wait for each other, from `stage` to `install`, and a capture then has the files from before the restore, whole. A second capture waits for the first, and so does a second `stage`, `copy` or `empty`.

Repeated calls of `capture` pause nobody. If a program woke too early, `discard` that capture and take another one. `Data::captures` has those that were never discarded, for example after an interruption.

`stage` fills a folder of its own, while programs go on with the present files. `install` refuses with `VolumeRefusal::InUse` while a program of this machine has the present files mounted, and with `Unstaged` when nothing is ready. `uses` says before that which programs these are, each with its control group and mount point. On a disk, the files change places at the path they have, so programs keep their mount. On a shared filesystem, another machine could still see the former files behind that path, so the new ones stand at another. Mount what `install` answers in both cases.

`install` can stop half way on a disk and leave no files at the path, or those of the archive. The next `install` or `discard` under any UUID, or a new set of files, puts the files from before back first, so repeat the call or `discard` its UUID before programs start. If programs have started on the files of the archive, nothing moves under them, and that UUID is refused with `InUse` until they stop. `discard` of a restore that was never installed leaves the files from before.

`copy` serves a move from another filesystem. Like `capture`, it takes a `Pause` and the future that stops the programs. It copies while they go on, awaits that future and then transfers the difference alone. After an error, the next call under the same UUID goes on from the files that are there already, and only a whole copy can be installed. Files the volume already has are cloned or copied from its present folder, so a move back sends little, and no write reaches the files from before. An NFS source is read past the cache of its attributes, so the last copy has what other machines wrote until they stopped.

Where the filesystem takes no access control lists or extended attributes, as NFS at Amazon EFS, files are copied without them and the answer names what is missing. The copy with running programs finds that out, so the one with stopped programs reads the files once.

`stage` and `copy` answer the words of `rsync` or `tar` about attributes the target cannot keep, such as access lists on EFS, and an empty text if it keeps all. Store them, as a repeated call has none. Labels of SELinux belong to the host and are left out. Contents that do not arrive are an error.

Volumes with versions take an archive back with `unpack`. `Summary::read` computes the `VersionId` of an archive while it passes, also on a Mac. It is the one a machine computes for the unpacked files, so it proves a stored archive without unpacking it. Pipes and devices have no content to compare, and `uncovered` counts them.

## [06]-[OWN_SERVER]

`server::reconcile` exports directories of mounted disks to the machines you name, as in the [example](#01-publish_a_dataset).

Give each project or environment that exports from a machine an owner UUID that stays the same. `reconcile` takes everything an owner exports from that machine, for one owner or more at once. Call it again to change directories, clients or the certificate, and with `None` to end the exports. An owner that exports nothing there has nothing to end, so you can name each one that may have left. Files stay in every case.

- Clients are named by the address the server sees. Open `server::PORT` in your firewall for these addresses alone
- `Exports::export` answers what a client mounts, for the address or name at which it reaches this server
- `Access::root` lets `root` of the client act as `root` on the files, which programs in containers and changes of ownership need
- Export a directory below the mount, by its own path and not through a link
- Records of the server stand in `.nfsd` at the top of the disk, which clients of the whole disk could change

`reconcile` reads the table of the kernel's exports when it is done. `VolumeError::Closed` names a client that does not get in, with what `exportfs` said about it, and `VolumeError::Open` a line of another file that opens a directory of yours to somebody you did not name, or to a client of yours with other rights. `exportfs` takes the first line for a directory and client, so one in `/etc/exports` would replace yours.

### [06.1]-[HOST_NEEDS]

`obstacles` takes the owners that `reconcile` takes, changes no setting and installs nothing. It returns what stands in the way as `Obstacle` values, which you can store and print. `reconcile` returns the same ones in `VolumeError::Obstacles` before it changes anything. For the needs of the host alone, pass an empty list.

| [INDEX] | [NEEDED]                                        | [FOR]                                                                      |
| :-----: | :---------------------------------------------- | :------------------------------------------------------------------------- |
|  [01]   | `root` with rights over the kernel, and systemd | Kernel server, which containers without privileges may not start           |
|  [02]   | Module `nfsd` of the kernel                     | Every export                                                               |
|  [03]   | `nfs-utils` 2.6.3 or later                      | Server scope that stays the same on another machine                        |
|  [04]   | `/` on a filesystem, not on an overlay          | NFS 4, which exports each folder above yours, up to `/`                    |
|  [05]   | No exports of somebody else                     | Versions and records of the one server a host has, set by the first export |
|  [06]   | TLS handshake in the kernel, and `ktls-utils`   | `Exports::identity`, on the server and on each client                      |

Debian 13, Ubuntu 24.04 and EL 10 have such an `nfs-utils`. Debian 12, Ubuntu 22.04 and EL 9 do not. The package is installed from the distribution. On Debian and Ubuntu, `rpcbind` comes along and answers at port 111, which NFS 4.2 does not use, so close it in the firewall.

### [06.2]-[ENCRYPTION]

Without an `identity`, files cross the network as they are, so use a mesh or another network you trust. `Exports::export` then calls the path open. Write another `Network` into its `transport` if you know better. An `Identity` is the certificate of this machine and the authorities whose certificates it accepts. With one, the server refuses every client without TLS or without such a certificate. Each certificate of these authorities passes, so the addresses still say which machine mounts what.

- Each client has one connection to a server for all it mounts there, with the transport of its first mount
- Owners can choose different transports for different clients. `Obstacle::Transport` names clients that another owner serves over another one
- To change the transport of your own exports, unmount their clients first. `Obstacle::Connected` names those that are still there
- Clients pass their own identity to `Mount::share`, which gives it to `tlshd`
- Other programs that mount call `handshake::reconcile` with `Role::Client` and the identity of each owner
- State owners that renew together in one call
- `tlshd` has one certificate for each `Role` of a machine. When it has more than one owner, it takes the one that all accept and that ends last
- `VolumeError::Authorities` names owners that accept no common certificate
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
- While the disk with the client records is away, the server does not start. `VolumeError::Detached` names it with its owners

### [06.4]-[CLIENTS]

`observe` returns the exports of an owner with their transport and the sessions of its clients. `State::Current` says that the server and `tlshd` run as `reconcile` left them and that the kernel lets in whom you named and nobody else. `directories` has the form it has in `Exports`, so you can compare them. A session has the name a client gives itself, the time since it last renewed its lease, and its `Presence`. `Confirmed` holds files or can take them, `Courtesy` has been silent for longer than its lease.

NFS 4 reports sessions per server and not per directory. Unmount the clients that `observe` lists before you end their export or stop the machine, as a program with an open file cannot end while its server is away.

`exclude` proves that a client can no longer write to what an owner exports, also one that is only cut from the network and returns later. It takes the addresses of the client and a text of your choice that names it, such as its host key.

1. Addresses leave the exports of the owner, and the server asks for the rights of every request again
2. Answers from before the change cannot arrive late, as the process that gives them restarts
3. Sessions of these addresses end in the kernel, which waits for the requests they had under way

Open files and locks of the client end with its sessions, on every filesystem of that server. The exclusion stands on the disk. It holds through restarts, through another call of `reconcile` and on every machine that takes over the disk. Repeat the call with the same name after a lost reply.

`Observation::exclusions` has the addresses of each client that is shut out, under the name you gave it. `lift` asks your closure about each of them, lets in those that are over and returns the others. Call it on the machine that serves the disk. A client stands in `exclusions` from the beginning of `exclude` until the end of `lift`, so another `lift` finishes either call after an interruption.

`exclude` fails with `VolumeError::Open` while a line of another file still lets the client in. It also fails with `VolumeError::Sessionless` when somebody turned NFS 3 on again, as nobody can wait for requests without a session.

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
use zirbana_volumes::filesystems::{Files, MountTarget, MountTargetRequest, Redundancy, Request, SharedFilesystem};
use zirbana_volumes::{Locality, Throughput};

async fn order(account: &Account, [owner, target]: [Uuid; 2], subnet: &str, machine: &Machine, place: &Locality) -> Result<Mount, Box<dyn Error>> {
    let (filesystems, targets): (&dyn Supplier<SharedFilesystem>, &dyn Supplier<MountTarget>) = (account, account);
    let request = Request { redundancy: Redundancy::Regional, throughput: Some(Throughput::Elastic), .. };
    let (_, filesystem) = filesystems.order(&request, owner, None, WITHIN).await?;
    targets.order(&MountTargetRequest { filesystem: &filesystem, subnet, security_groups: None }, target, None, WITHIN).await?;
    let export = account.export(&filesystem, place).await?;
    Ok(Mount::share(machine, Path::new("/mnt/assets"), export, None, WITHIN).await?)
}
```

Store both UUIDs before the first call. A repeated order finds what the first one bought, also after a lost reply. EFS refuses connections without TLS only by a policy that a finished filesystem takes, so `order` sets it once the filesystem is there. Mount targets are refused until then.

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

`Files::export` returns what a machine mounts. State its network and zone as a `Locality`: a mount target of another network is left out, and one in the same zone comes first. `SharedFilesystem::exports` gives what the targets you pass serve, without a request, and the address of the filesystem itself where it has one. `Files::mount_targets` and `Files::snapshots` list what belongs to a filesystem.

Once `Observation::is_ready` holds for a `Snapshot`, its supplier has taken it and programs can write again. `Snapshot::path` is its folder below the mount. Azure shows that folder about 30 seconds later, and only for a share that was mounted before the snapshot, so wait until it is there before you read it.

`automatic_backups` turns the daily backups that AWS makes of an EFS filesystem on or off. With `None`, AWS decides: it makes them for a new filesystem that is `Zonal`, and none for a `Regional` one. `compare` then names no difference, whatever the filesystem has. AWS keeps each backup for 35 days and charges for it, also after you turn them off or delete the filesystem. Reading a filesystem takes the right `elasticfilesystem:DescribeBackupPolicy`, and a change `elasticfilesystem:PutBackupPolicy`.

Amazon EFS puts a `Zonal` filesystem into the zone of its account, which `Account::in_zone` takes as a name or an ID. EFS takes names alone, so an ID also needs the right `ec2:DescribeAvailabilityZones`.

### [07.1]-[PRICES_AND_LIMITS]

`Offers::quote` says what an order costs and which limits of the account it takes from. It orders nothing. This function refuses an order that the account has no room for, and otherwise returns what to show before it is placed:

```rust
use jiff::Timestamp;
use zirbana_accounts::aws::Account;
use zirbana_volumes::filesystems::Request;
use zirbana_volumes::offers::{Offers, Order};

async fn review(account: &Account, request: Request<'_>) -> Result<String, Box<dyn Error>> {
    let (estimate, limits) = account.quote(Order::Filesystem { request, current: None }, Timestamp::now()).await?.read().await;
    match limits.items.iter().find(|quota| quota.is_exceeded()) {
        Some(quota) => Err(quota.to_string().into()),
        None => Ok(format!("{estimate}, {limits}")),
    }
}
```

`Order` is a filesystem, a mount target or a snapshot. It may lack what does not exist yet, such as the network of a `Request`. With its `current`, the order of a filesystem is a change: settings you leave out stay as they are, the price is the one after the change, and limits count what is added.

| [INDEX] | [SUPPLIER]  | [FIXED]                                                | [BY_USE]                                                         |
| :-----: | :---------- | :----------------------------------------------------- | :--------------------------------------------------------------- |
|  [01]   | Amazon EFS  | Provisioned throughput                                 | Stored files, elastic throughput, backups, traffic between zones |
|  [02]   | Filestore   | Capacity, with `iops` also instance and each of them   | Traffic between zones                                            |
|  [03]   | Azure Files | Size, performance above the free one, private endpoint | Endpoint traffic, snapshots beyond the size of the share         |

- `Quote::estimate` gives the [prices](../../cloud/costs/README.md#04-prices) of the parts. `fixed` adds up what is due however much you use
- Prices with a `Charge::Metered` follow from use. `cost` has no answer while there is such a part
- `gaps` name a price list that could not be read as `Gap::Unread`, and what the list does not state as `Gap::Omitted`
- `Quote::limits` gives a `Quota` or a gap for each [limit](../../cloud/costs/README.md#05-quotes)
- Prices and limits are read apart, so one can fail without the other
- Limits of a single filesystem name it, such as `Mount targets per Availability Zone euc1-az2 of fs-1`
- EFS and Azure count new filesystems against the account. They report individual ceilings only when exceeded or unreadable
- Await `estimate` or `limits` alone to read nothing for the other. An error of `quote` refuses the order, such as a snapshot at EFS

What a supplier does by itself counts too:
- AWS makes daily backups of a new filesystem in one zone and charges for them. Their price names `automaticBackups`, which turns them off
- AWS takes off provisioned throughput what the stored files include, so the amount is the one of an empty filesystem
- Azure recommends `iops` and `throughput` when you leave either out. The estimate keeps the rates you supplied even when the recommendation fails
- Snapshots of Filestore take their space from the instance and cost nothing beside it
- Filestore rates that fall with the amount are `Metered`, as the amounts of all your instances count together

| [INDEX] | [SUPPLIER]   | [RIGHTS]                                                                                        |
| :-----: | :----------- | :---------------------------------------------------------------------------------------------- |
|  [01]   | AWS          | `pricing:GetProducts`, `ec2:DescribeSubnets`                                                    |
|  [02]   | AWS          | `servicequotas:ListServiceQuotas`, `servicequotas:ListAWSDefaultServiceQuotas`                  |
|  [03]   | Google Cloud | `roles/file.viewer` and `roles/cloudquotas.viewer`, with Cloud Billing and Cloud Quotas enabled |
|  [04]   | Azure        | Actions of `Microsoft.FileShares/locations`                                                     |

## [08]-[ERRORS]

Everything on a machine fails with a `VolumeError`, whose `kind()` is a `std::io::ErrorKind`. Suppliers fail with `ProviderError`.
