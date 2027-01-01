# [MACHINES]

Machines are Linux servers that run Docker workloads and native services. The engine connects over SSH. An environment can use servers you operate, manage existing servers at a [supplier](providers.md#02-support) or order new ones. Rust callers can manage servers directly with [compute](../../crates/cloud/compute/README.md).

## [01]-[DECLARATION]

For a server you operate, write `machine('web', ssh('203.0.113.7', { user: 'deploy' }))`. Put `user` and `port` inside `ssh`. The defaults are `root` and 22. A non-root login needs passwordless `sudo`. When a name has more than one address, the engine tries the next after 250 ms and keeps the first connection.

For a provider machine, put the login in `connection` on `machine`. Choose one way to acquire the server.

- Supply `launch` on the provider offering, or `order` at Hostinger, to let `apply` buy the server
- Give `machine` an [`existing` ID](definition.md#03-existing_objects) to leave power, size and disposal to its operator
- Give `machine` an `adopt` ID to take over management. The first apply can stop the server to resize it
- Omit both launch settings and native ID to price the offering without ordering

State `site` where a building, a room or a rack fails as a whole: `machine('a', ssh('a.internal'), { site: 'vienna' })`. Machines with the same `site` count as one place, whatever their supplier. Without it, the zone of the supplier counts, or its region or data center where it names no zones. Over SSH the place stays unknown. A plan then says which copies one loss could take together, and also when the loss of one place would end the quorum of a K3s cluster.

Both `ssh` and `existing` allow [changes inside the host](#03-host_changes). To enroll a running server separately from deployment, run `zirbana state adopt production machine:web`. This records its SSH host key. For a provider server it also acquires the native ID according to `existing` or `adopt`.

### [01.1]-[SSH]

Supply `ZIRBANA_MACHINE_WEB_KEY` for `machine:web` or choose an [SSH agent or certificate](security.md#04-changed_values) in `connection.identity`. Use `connection.jump` for another machine in this environment that can reach the server. On a provider machine, `connection.private` selects a private or public address. Without it, the engine follows the launch settings or tries a public address first for an existing server. When the provider lists no such address, the engine takes the one of the only connected and approved peer in the [mesh](networks.md) that has the machine's name. `private: false` keeps to public addresses.

`connection.host` selects a host key or certificate authority. Otherwise `apply` records the first accepted host key and requires it on later connections. On a preexisting server, matching keys and `@cert-authority` entries in `known_hosts` apply to the first connection.

Matching `@revoked` entries apply even to a declared key. If the recorded key is revoked, `apply` can record a replacement that `known_hosts` trusts directly or through an authority. To replace an unrevoked host key, set `connection.host`. See [loss](#07-loss) after a reinstall.

Each run keeps one connection per machine and login. It asks the provider for an address only when no connection answers. When a command fails with `Connect failed`, the server allows fewer sessions on a connection than the engine opens. Set `connection.sessions` to its `MaxSessions`. Machines recorded as lost, absent or ordered get no login, except to finish their order, to see whether they answer again, to end what still writes there, to retire them or to compare [drift](#032-host_drift).

### [01.2]-[SHARED_HOSTS]

[Maintenance](#031-upkeep), [SSH key rotation](security.md#043-ssh_keys), a [disk move](#052-attachments) that stops its server and the removal of a failed order look for aliases of a server in this environment, other environments and previews. Matching SSH addresses and ports or provider IDs within the same scope can reveal sharing before both machines enroll. An alias can also match the server's recorded SSH host key through its own record or a key in `connection.host`. A common certificate authority alone cannot identify a server.

`zirbana rotate production machine:web --apply` can replace the login key on an enrolled machine. On a shared host the selected machine needs a distinct SSH user. Rotation uses the username of the active replacement key when available. It reports a login as unsupported if another login has the same or an unknown username, or if it cannot read the other environments' state. Different keys for the same user still count as a shared login.

Rotation looks again before removing the old key. If it then finds a shared login, the replacement stays active and the old key remains authorized. Unreadable state at this stage leaves rotation pending.

## [02]-[ORDER]

Offerings select the account, location and size. A [declared subnet](networks.md#03-provider_networks) can supply the network attachment.

| [INDEX] | [SUPPLIER]   | [ORDER]                                                           | [LOGIN]                    |
| :-----: | :----------- | :---------------------------------------------------------------- | :------------------------- |
|  [01]   | AWS          | `launch.ami` and either `launch.subnet` or a declared subnet      | Set `connection.user`      |
|  [02]   | Azure        | `resourceGroup`, `launch.image` and a network interface or subnet | Non-root `connection.user` |
|  [03]   | Google Cloud | `launch.image` with a network or subnet. Private by default       | Non-root `connection.user` |
|  [04]   | DigitalOcean | `region` and `launch.image`. Defaults to the regional VPC         | Non-root `connection.user` |
|  [05]   | Hostinger    | `dataCenter`, `order.price` for the term and `order.template`     | `root` by default          |
|  [06]   | Incus        | `launch.image` by fingerprint or alias, with optional profiles    | Private address by default |

Set `connection.port` to listen on another port and [admit SSH](networks.md#02-ssh_access) there. Hostinger needs `order.postInstallScript` for another port or user. After the order, change the login or port on the server before updating its declaration.

New servers get `connection.user` as a login with your key, `sudo` and no password, and take no login as `root` unless that is the user. The name has to be one that `useradd` of every distribution accepts: up to 32 ASCII letters, digits, `.`, `_` and `-`, with no `-` first. A login named like a group of the image, such as `admin` on Ubuntu, gets that group. Definitions refuse the accounts that images of Debian, Ubuntu, Arch, SUSE and the Fedora family have for their services, such as `www-data`, `sshd` or `operator`, as nobody can sign in with one. State a name of your own, such as `deploy`. An image can have further accounts, which stay as they are and take no login either.

On `machine`, set `boot: { size: '80 GiB' }` for a new AWS, Azure, Google Cloud or Incus server. Add `boot.kind` for a provider disk type. AWS and Google Cloud accept provisioned rates where supported. Azure derives them from the type. Incus uses the storage pool's type. DigitalOcean and Hostinger set the boot disk from the plan.

Plans check the order of each new server by the rules of its supplier, such as a missing subnet at AWS, a login as `root` at DigitalOcean or another one at Hostinger, and refuse it before anything is bought. Networks and subnets that the same plan orders count as present there. Unavailable catalogs or sizes hold up the order. A missing or ambiguous price permits it with `cost: unknown`, as do adopted zones, buckets at an account, addresses, snapshots, images, NAT gateways and [some disks](#05-disks_and_addresses). The last line of a plan names them. Networks, routes, peerings and tunnels cost nothing by themselves.

AWS, Azure and Google Cloud bill the boot disk and the public address beside the server, and the plan shows them with it. Without `boot` the disk takes the size of its image. Without `boot.kind` it has the kind its supplier picks for the size of the server. State `boot.kind` at Azure for a size without premium storage, whose kind Azure does not name. Allow for traffic beyond these prices.

AWS prices include the license of Red Hat, SUSE and Ubuntu Pro images. Azure and Google Cloud name no fee for the license of an image, and the plan notes that. Marketplace software with a price of its own gives `cost: unknown`.

Plans name each product with what it costs by the hour and by the month, which has 730 hours. They end with one total for each currency. DigitalOcean charges no more than its monthly cap for a server that runs on, so the month of a plan and its total go by the caps of all servers. What follows from use stands beside the total with the price its supplier states for a unit. [`zirbana cost`](observability.md#05-cost) shows and adds up the same prices, and a `spend` per month goes by the cap. Hostinger terms are paid ahead, so the plan states their amount and length, and the total spreads it over the term.

`apply` allows 15 minutes for a server to run and 15 more for SSH, cloud-init and Docker. What cloud-init reports as an error ends `apply` with its words, and warnings go to the log. If the server takes no login within that time, its console at the supplier shows them. A timeout can leave a billable server. Repeat `apply` to continue with it or [resolve an unanswered order](providers.md#04-lost_replies). Hostinger can require payment or setup in hPanel. After a cancellation or refund, `apply` can buy again.

### [02.1]-[QUOTAS]

New servers with their boot disk and public address, disks, snapshots, images and reserved addresses count together against the quotas of their account. A disk that grows counts with the space it gains. `plan` names any exceeded quota before purchase.

- Free slots of a matching reservation at AWS or Google Cloud are used up first. At AWS, it has to be open to every matching server
- Slots at Google Cloud hold vCPUs, GPUs and local disks. The server still counts against the quota for instances
- AWS reservations count for the system of the image and the zone of the server or its subnet
- If neither zone is known while slots are free, no reservation is counted, and a note says so
- IOPS and throughput of a disk count at AWS, and at Google Cloud beyond the 3,000 IOPS and 140 MiB/s that come free
- AWS publishes no quota for the IOPS and throughput of `gp3` or for addresses it assigns by itself
- Quotas and reservations that a supplier does not report appear as a note, and it can still refuse the order

### [02.2]-[OS_LOGIN]

Google Cloud projects with `enable-oslogin` in their metadata ignore SSH keys in server metadata. Give the order a non-root `connection.user` even there. `apply` adds the key to the signed-in account's OS Login profile and uses that profile's username.

- Grant that account `roles/compute.osAdminLogin`, and enable the OS Login API
- External accounts have to impersonate a service account, or the order is refused
- When a project enables it later, add the key with `gcloud compute os-login ssh-keys add`, or its running servers refuse the engine
- Retired servers leave the key, as others can use it. Remove it with `gcloud compute os-login ssh-keys remove`

[Rotation](#012-shared_hosts) can replace an SSH key in the instance's own metadata. It reports OS Login, inherited project keys and expiring entries as unsupported.

## [03]-[HOST_CHANGES]

`apply` prepares each machine it uses.

| [INDEX] | [CHANGE]                                            | [WHEN]                                                 |
| :-----: | :-------------------------------------------------- | :----------------------------------------------------- |
|  [01]   | Docker Engine, installed and enabled as a service   | Docker is missing, stopped or too old for the engine   |
|  [02]   | Login user in the group `docker`                    | That user cannot reach Docker                          |
|  [03]   | Systemd units and timers                            | Daemons, message relay, supervisor, scheduled backups  |
|  [04]   | Engine binary, data directory and cleanup timer     | Host services or expiring containers                   |
|  [05]   | One file in `/etc/sysctl.d` that enables forwarding | Machine forwards a static route                        |
|  [06]   | `/etc/docker/certs.d/<host>/hosts.toml`             | Registry stated as `http`                              |
|  [07]   | `/etc/docker/certs.d/<host>/ca.crt`                 | Registry stated with an `authority`                    |
|  [08]   | Persistent journal and collection service           | Continuous [collection](observability.md#03-collector) |
|  [09]   | Monitoring service                                  | This machine evaluates alerts                          |
|  [10]   | Mount and automount units                           | [Disk](#05-disks_and_addresses) with a filesystem      |

Docker comes from its own signed repository for Debian, Ubuntu, Fedora, RHEL and the distributions built on them. Docker publishes none for Amazon Linux. A plan refuses a machine with it that has no Docker, and `apply` stops at a new server with such an image after the order, so choose another image. Docker's packages replace packages of the distribution that conflict with them. Another file in `/etc/sysctl.d` that sets the same kernel value otherwise is an error that names both files, unless a number begins its name.

Docker needs access to the image registries and `quay.io` for the HTTP, TCP and draining helper. The controller, route probes and monitoring service need the host’s trusted root certificates to start their HTTP clients. On a minimal Debian installation, include `ca-certificates` in [upkeep](#031-upkeep).

System services run `/usr/local/sbin/zirbana` and store their data in `/var/lib/zirbana`. For deployments from macOS or across CPU architectures, supply the matching Linux builds and `SHA256SUMS` in [`ZIRBANA_ENGINE_ASSETS`](../../cli/README.md#016-installation). Install a [controller](releases.md#041-controllers) separately.

Use `zirbana metrics production` for [machine activity](observability.md) and `zirbana connect machine:web production` for a shell.

### [03.1]-[UPKEEP]

Put `upkeep` on a machine and `maintenance` on its environment. Here `apply` installs a package, writes a file and sets a kernel value. The update window opens on Sundays at 02:00 in Vienna.

```ts
import { environment, machine, ssh } from 'zirbana';

const web = machine('web', ssh('203.0.113.7', { user: 'deploy' }), {
    upkeep: {
        packages: ['ca-certificates'],
        files: { '/etc/motd': { content: 'Production\n' } },
        sysctls: { 'vm.swappiness': '10' },
    },
});

export const production = environment('production', web, {
    maintenance: { opens: '0 2 * * SUN [Europe/Vienna]', within: '2h' },
});
```

Host files take absolute paths and plain text. `mode` is octal text such as `'0600'` and defaults to `'0644'`. Kernel values are single-line strings. Removing a package or path leaves it installed. Removing a kernel setting clears its boot entry and leaves its live value. `apply` looks for that entry on the machine itself, so it also clears one that an interrupted run wrote before it could record it. Set `upkeep.firewall` for the [host firewall](networks.md#021-host_firewall).

`opens` takes five cron fields, in UTC unless a zone follows in brackets. A controller or `zirbana maintain production` installs security and Docker updates one machine at a time. Maintenance needs systemd and supports Debian from version 12, Ubuntu from 22.04, Fedora, and RHEL, CentOS Stream, Rocky Linux, AlmaLinux and Oracle Linux from version 9. Ubuntu hosts with a Pro subscription get its updates too. CentOS Stream gets all updates, as it publishes no security advisories. A plan that observes an unsupported distribution reports it.

Maintenance skips stopped environments. Each machine, including one under `ssh` or `existing`, needs a recorded host key and the last applied capacity, connection and choice of ownership. A running [scheduled or requested workload](processes.md#041-scheduled_and_requested_runs) defers its host.

Before each update or restart, maintenance looks for work it would interrupt without a right to. It defers a [shared host](#012-shared_hosts), also under different users, and a host with one of these:
- Running containers outside the project. The shared preview proxy is exempt
- Active `zirbana.` units outside the project
- Servers that other environments may use while their state cannot be read

Deferred hosts are asked again after five minutes while the window is open. `zirbana maintain production` reports the reason under `deferred`, and `zirbana machine status production` keeps the last one.

With more than one machine, work leaves the host first, as in a [drain](#041-drain), and comes back after the update. Data of the machine and a single copy without room elsewhere stay and are down for that time. Only one machine is updated at a time, and none while another is [lost](#07-loss) or being replaced.

Updates run in the systemd unit `security-updates.service`, so they go on without a connection, and the next controller finds the same run. Systemd ends a command that hangs. Each run first completes what an interrupted one left behind, and leaves held packages alone. On a host with another machine ID, nothing starts. Deployments and drift reviews go on beside the update of a host.

Updates and restarts begin only in an open window. Updates that run when it closes finish. A restart follows when the kernel changed since the last one, when Debian or Ubuntu ask for it, when `dnf needs-restarting` lists a package such as `glibc`, or when a service still runs a program or library that was replaced. When the window closes before a restart, the host returns to service and restarts in the next one.

| [INDEX] | [OUTCOME]                         | [CONTROLLER]                                                                      |
| :-----: | :-------------------------------- | :-------------------------------------------------------------------------------- |
|  [01]   | Command failed                    | Host returns to service. Repeats in the next window                               |
|  [02]   | Host restarted during the updates | Same, so an update that takes the host down does not repeat at once               |
|  [03]   | Host ignored the restart          | Same                                                                              |
|  [04]   | Host booted another kernel        | Host returns to service. Updates go on, and no window restarts it for that kernel |
|  [05]   | Host stays away for 15 minutes    | Treated as [lost](#07-loss) once its supplier or most controllers confirm it      |

`machine status` names the failed command. Read `journalctl -u security-updates` on the host, correct the cause and run `zirbana maintain production` in an open window, which repeats the update at once. It begins with the refresh of the package index, and what is already installed stays. Without a controller, nothing repeats by itself: `maintain` fails, also when a host stays away, names the machine with its reason, and waits for your next run or for a [scheduled workflow](releases.md#062-maintenance). After another kernel booted, repair the boot loader and run `maintain` in an open window. It restarts the host once more for the kernel that was passed over.

Reports have the last outcome of each host in this window under `hosts`, the host whose update still goes on as `pending`, and each host left out with its reason under `deferred`. `window` is `null` while none is open. No update begins then, and `maintain` only goes on with an open one.

### [03.2]-[HOST_DRIFT]

`zirbana drift production` compares [declared, recorded and observed values](releases.md#011-observation) for provider identity, power, size, SSH host key, Docker engine ID and mounted filesystems. For `web`, upkeep differences appear under `machine:web/runtime`.

Drift covers both the current declaration and the last applied settings. Editing the definition alone leaves the recorded values unchanged.

- Sizes match without regard to case. A plan that resizes or starts a server reads the same answer
- Disks, hosted filesystems and their mount targets differ in `ready` until their supplier has them in service
- Packages report whether each name is installed
- Files report mode and content at each path. A symlink or directory counts as an absent file
- Drift normalizes whitespace in live kernel values and compares the project's boot profile even after removal of the last setting

For file and profile contents, the report shows `declared` or `recorded` for a match and `changed` for other contents. It omits both text and digests.

For the [host firewall](networks.md#021-host_firewall), the report compares this environment's declared policy, the policies recorded by `apply` and those on the host. The recorded policy admits what the old and the new one admit until withdrawal succeeds. After the last policy for this environment is withdrawn, its reappearance counts as drift.

While this environment has a policy on the host, drift compares the saved rules with the combined policies of all owners. It checks the systemd unit's contents, loaded file, unit-specific overrides, pending reload and enablement, and the drop-in that loads the rules again after `nftables.service`.

Live comparison covers only the engine's nftables table and names each rule that is missing or foreign. The engine loads the recorded policies into a private network namespace and compares what nftables lists there with the live table, so an update of nftables is no drift.

When somebody removed or changed rules on the host, `apply` installs them again, and `plan` names the fields that differ at `machine:web/runtime`. Rules of a process with copies come back at the end of a whole-environment apply. A host whose rules nobody could read keeps what it has.

If the table remains without its file, drift reports the firewall under `unread`. Restore `/etc/nftables.d/host-firewall.nft` before applying changes. A missing policy record for an applied firewall or a host without `nft` also appears under `unread`.

Each host is read once per run, beside its facts and containers. Its entry under `unread` names every setting nobody could read, and the settings that were read still show their differences.

## [04]-[CHANGES]

Changing size, or `cpus` and `memory` on Incus, stops the server. A machine in service is [drained](#041-drain) before that, then resized and brought back. `apply` makes its other changes first and then takes one machine at a time, in the order of the definition. An environment with spare capacity keeps serving while all its machines are resized.

Plan notes name each machine that leaves, the one it waits for, and what nothing else takes over meanwhile:
- Containers, daemons and databases without a standby
- Processes with a volume on the machine, or with a `place` that names it alone
- [Shared filesystems](#054-shared_filesystems) on its disks, for the programs of all machines that mount them
- All hostnames, where it is the only entrance

Copies that find no room elsewhere are down as well until their machine is back.

- If the supplier refuses the new size, the machine returns with the former one. `apply` fails with the reason, and no other machine leaves
- While a machine is not ready, lost, or away for an update or a replacement, the others keep their size until the next `apply`
- When `apply` is cut off, the next one goes on. The controller brings back the machine that is away, and leaves the others to that `apply`
- After an `apply` that was cut off, make a saved plan again
- Apps that need more CPUs than their machine has so far fail in the same `apply`, and start with the next one
- If the new size is no longer sold after the drain, the machine stays out of service. Declare one that is sold, such as the former size, and apply
- Environments with one machine resize it before the other changes and without a drain, as nothing can take over from it
- Machines that no `apply` has prepared yet are resized in the same way

For the stop, the engine requests a guest shutdown and can force it off when needed. A resize preserves persistent disks. A stop can erase local SSD data, so `plan` refuses to resize a running server that has it. Stop it at its supplier after preserving that data. A stop also empties the temporary disk of an Azure server, and `plan` says so in a note. `plan` also refuses while another environment or machine uses the same server.

Changing the launch image, launch network, provider scope, boot disk or Hostinger plan requires a replacement. Declare the new machine beside the old one, move workloads with [`place`](../SHAPE.md#012-environments) and [retire](#08-retirement) the former machine. Move machine-local data through [archive and recovery](backup-and-movement.md#06-moves) or reattach a declared disk.

If somebody stops or suspends a server at its supplier, the next `apply` starts it, unless it is `existing`.

### [04.1]-[DRAIN]

`zirbana machine drain production machine:web` takes a machine out of service. Its routes are withdrawn, copies move to machines with room under the budgets of their processes, and a standby takes over from a database that writes there. Data of the machine stays, with the workloads that need it. New work goes elsewhere until `zirbana machine return production machine:web`.

- `--off` switches the server off once its work has left, and `machine return` starts it again. No `apply` starts it before that
- Machines without a supplier are shut down over SSH. One that still answers after 15 minutes needs you, and `machine status` says so
- Only you can switch machines without a supplier on again, and `machine return` waits for that
- Copies of a process with `replicas: 'each'` end there, and no other machine gets one in their place
- Without a machine that has room, copies stay where they are. A single container moves with the next `apply`, and a daemon stays with its machine
- Programs that are still there stand in the report. With `--off`, they are down until the machine returns
- Programs that did not run there and have no place elsewhere do not hold up the drain
- Its declaration, addresses and recorded volumes stay
- Machines that are still being installed or return from a loss are drained after that
- Beside a [controller](releases.md#041-controllers), the command names the present change and ends. Repeat it once that change is over
- Drains wait for programs that need a volume for one machine on a [shared filesystem](#054-shared_filesystems) until an `apply` has moved it
- `--off` waits where it would erase local disks, where another environment uses the server, or where all hostnames lead to this machine alone

## [05]-[DISKS_AND_ADDRESSES]

Declare `disk`, `diskSnapshot`, `machineImage`, `reservedAddress` and `sharedFilesystem` in the environment. Each can outlive its server. Here PostgreSQL stores its data in a directory on an attached disk.

```ts
import { app, backend, disk, environment, instance, machine, node, postgres, volume } from 'zirbana';
import { digitalocean } from 'zirbana/digitalocean';

const shop = app('shop', node('./shop'), { resources: { db: postgres() } });
const offer = digitalocean.droplet({ region: 'fra1', size: 's-2vcpu-4gb', launch: { image: 'debian-13-x64' } });
const web = machine('web', offer, { connection: { user: 'deploy' } });
const storage = disk('storage', { on: web, size: '80 GiB', filesystem: 'ext4' });
const data = volume('data', { storage });
const primary = instance('postgres', 'primary', { serves: [shop], volume: data });

export default backend('shop', shop, environment('production', web, storage, data, primary));
```

`on` selects the machine, account and location. Where the offering omits the AWS or Azure zone or DigitalOcean region, the order of an attached disk waits for the machine's observed location. So does an attached address at DigitalOcean, and one with IPv6 at Google Cloud waits for the subnet of its machine. Plans refuse an order that breaks a rule of its supplier, such as an image of a running server. A new disk needs a size. Increase it to grow the disk and any declared filesystem. A disk cannot shrink or change type.

At AWS, Azure and Google Cloud, pass a type such as `diskKind('io2', { iops: 4000 })` to `disk`. Some types also take `throughput`. Defaults are `gp3`, `Standard_LRS` and `pd-standard` respectively. `slot` is the device name to attach at, or a LUN at Azure. `placement` names another resource group at Azure or storage pool at Incus than the machine has.

Disk prices cover the capacity and the IOPS and throughput beyond those that come free. Requests to a disk can cost extra. Incus disks give `cost: unknown`, as do `io1`, `io2`, `pd-extreme` and `UltraSSD_LRS` without rates in the declaration. So do `gp3a` and `io2a`, which AWS bills for the data they store.

Without `filesystem`, the engine leaves a raw device. With `ext4` or `xfs`, it needs a writable whole disk on one machine, with no other mounts. Incus needs a block volume. `apply` identifies the guest device from the provider attachment.

Declare `filesystem` on the original disk order to initialize a blank disk. The engine formats it only when the order, owner and device still match and it finds no signatures. It uses the order UUID for the filesystem. Snapshot copies, disks under `existing` or `adopt` and disks ordered without `filesystem` must already have the matching filesystem.

Systemd mounts by filesystem UUID under `/var/lib/zirbana/disks`. The engine records the disk identity, filesystem type, UUID and mount path. A changed identity or duplicate UUID on the host blocks preparation. Detach a mounted disk before dropping its filesystem declaration.

At boot, systemd starts an automount before Docker. Boot can continue without the disk. Access to its path can wait or fail until it appears. On a running host, adding a mount leaves existing workloads running. During deployment, consumers wait for the engine to prepare their volume.

Machines with volumes on a disk run the [supervisor](processes.md#051-supervisor). It starts a container again when Docker could not mount its volume because the disk came late. The container must belong to the current deployment and use `always` or `unless-stopped`. Other startup errors may require another `apply` after the disk returns.

### [05.1]-[VOLUMES]

Use `volume('uploads')` for Docker storage on the chosen machine. Its `storage` can be a disk with a `filesystem` or a [shared filesystem](#054-shared_filesystems), where the volume gets a directory of its own. Declare each volume by name in every environment that uses it. Local development uses Docker storage.

State `size` for a volume in a [cluster](clusters.md): `volume('uploads', { size: '20 GiB' })`. It is the space for everything the volume holds, so count all published versions, and a restore that stands beside the present data. Raise it to grow the volume. Docker sets no limit on a machine, and a disk or shared filesystem has a size of its own. No program in a cluster reaches the disk of a machine, so state a shared filesystem as `storage` there, or leave it out for the storage of the cluster.

Programs without root cannot change who owns a volume. State `owner` and `mode`, such as `'1000:1000'` and `'0770'`, for its root directory. `apply` sets them when it creates the volume and when you change them. Files inside keep their owner, and what programs change stays until your next edit.

Give `owner` in numbers, as the same name has another number in each image. `docker run --rm <image> id` prints them. A user alone gets the group `0`.

Set `mounts: { '/uploads': uploads }` on a process or container. Each path must be absolute, with no empty, `.` or `..` components. All consumers run on the volume's machine, unless `access` opens it to [others](#054-shared_filesystems). At most one self-hosted instance can use a given `volume`. [Backups](backup-and-movement.md#01-coverage) capture that service's data through the service and other named volumes as files.

Machine-local volumes stay on their machine. Disk-backed volumes can share a disk. Each has a directory of its own in `.volumes` at the root of the filesystem, and beside it one record of its owner and current files. [Its layout](../../crates/storage/volumes/README.md#031-files_on_the_mount) is in the volumes library. Keep these records with the disk. After a [move](#052-attachments), `apply` recreates missing Docker mounts on the destination and reopens the same directories. Repeat `apply` after an interruption to finish creating a volume.

[Drift](#032-host_drift) covers the Docker volume of each volume and, on a disk or shared filesystem, the folder with its current files or its published version. If the folder differs from the recorded one, the next `apply` records it and starts the programs on it. When a program changed the root directory, the report shows its `owner` and `mode` beside the declared ones and does not count them as drift. A volume whose record there cannot be read is under `unread`, with the file to repair.

Apply a [rename](definition.md#021-aliases) before reusing the former name. The renamed volume keeps its directory and Docker name. Remove the alias before declaring another volume under the former name. That volume gets separate storage. While the renamed volume holds the original archive address, [archive operations](backup-and-movement.md#06-moves) use its current address and exclude the new volume.

Remove the mounts and declaration before deleting a volume. Keep its disk attached to a reachable machine. Review the whole `zirbana destroy production --delete volume:data` plan before adding `--apply`. It can also remove other obsolete resources. Any container left with the volume mounted blocks deletion, even if stopped. Other Docker mounts that overlap its directory also block deletion.

`destroy` removes the Docker volume and its directory. It leaves the disk and its other volumes intact. Before deleting files, the engine records the removal so `apply` cannot reopen the volume. Repeat `destroy` with the same selection to finish an interrupted deletion.

For retained storage of a container or process, select `container:worker`, `app:shop/process:web` or a copy such as `app:shop/process:web/machine:web/replica:1`.

### [05.2]-[ATTACHMENTS]

Set `detached: true` to reserve a disk or address without attaching it. A detached asset can take its own credential prefix. An attached one shares the machine's account and needs a compatible location. `existing` keeps the current attachment. Use `adopt` to move it.

To move a disk, change `on` and include all consumers in the apply. A protected or omitted consumer can prevent the move. The engine requires the recorded attachment and a compatible destination before detaching. A different source, slot or extra attachment blocks the move. Move one disk per apply when servers exchange disks.

Disks leave a server only while its supplier shows that server off or gone. `apply` powers off a running managed source with a recorded mount, detaches the disk, starts the server again and signs in once it has booted. Stop the source yourself for a raw disk, an operator-managed server or a stop that would erase local storage. If neither the definition nor the last `apply` declares the source, stop it if it still runs, detach the disk at the supplier, then repeat `apply`.

After an interrupted move, the next `apply` reads the disk and its server before it goes on. A source that somebody started meanwhile stops again before the detach. Set `on` back to take the move back. The disk then stays with its first server, or returns to it if it had left.

Disks stay with a [lost machine](#07-loss) until its supplier shows the server off or gone. `zirbana machine fence production machine:web` switches it off. The next `apply` moves the disks without SSH to the former host.

When `apply` next prepares the former host, it removes the mount and automount units of each disk that left, also if the move ended in an earlier run.

`reservedAddress('front', { on: web })` assigns IPv4 by default. At AWS, Azure and Google Cloud it replaces the public launch address, ending connections to it. AWS and DigitalOcean move the reservation in one step. Azure and Google Cloud unassign it first, leaving a gap. Changing `interface` takes the same steps on the same server. A public ingress address moves after apps, services and routes are running at the destination.

Google Cloud regional disks and global addresses use resource paths such as `projects/shop/regions/europe-west1/disks/data`. Regional disks support attachment. Global addresses can be adopted and removed but cannot attach to a server.

### [05.3]-[COPIES]

`diskSnapshot('before', storage)` captures a disk. Use `snapshot` on a new disk to start from that copy. A machine can stand in for the source disk to locate an existing snapshot in its account and location. Stop writers before taking a consistent copy. The records of volumes on a copied disk still identify the original one. Use a [volume transfer](backup-and-movement.md#06-moves) to move a named volume to a different disk.

`machineImage('base', web)` captures the boot disk of a stopped server. Stop it first. The engine can restart a managed server after capture. At AWS, deleting an image also deletes its snapshots unless another image uses them.

Azure requires a generalized server, which cannot restart, and `launch.security: 'standard'`. Otherwise Azure can choose Trusted Launch where supported. Explicit `'trusted-launch'` enables Secure Boot and a virtual TPM. Select `'standard'` for unsigned drivers.

### [05.4]-[SHARED_FILESYSTEMS]

`sharedFilesystem` declares storage for volumes that programs on different machines mount over NFS. Here `files` is a machine of the environment.

```ts
import { disk, nfs, nfsExport, sharedFilesystem, volume } from 'zirbana';
import { aws } from 'zirbana/aws';

const storage = disk('storage', { on: files, size: '200 GiB', filesystem: 'xfs' });
const media = sharedFilesystem('media', nfs(storage));
const assets = sharedFilesystem('assets', aws.efs({ region: 'eu-central-1' }));
const archive = sharedFilesystem('archive', nfsExport('nas.example.com:/archive'));

const dataset = volume('dataset', { storage: media, access: { versions: { keep: '30d' } } });
const uploads = volume('uploads', { storage: assets, access: 'shared', owner: '1000:1000', mode: '0770' });
```

| [INDEX] | [SOURCE]                  | [SERVER]                                       | [CAPACITY]           |
| :-----: | :------------------------ | :--------------------------------------------- | :------------------- |
|  [01]   | `nfs(disk)`               | Machine to which the disk is attached          | `size` of the disk   |
|  [02]   | `nfsExport('host:/path')` | NFS server outside the environment             | Set on that server   |
|  [03]   | `aws.efs`                 | Amazon EFS in a region, or in its `zone` alone | Grows with its files |
|  [04]   | `google.filestore`        | Filestore in the region or zone of `location`  | `size`               |
|  [05]   | `azure.files`             | Azure Files with NFS                           | `size`               |

Machines agree with a server outside the environment on the highest version of NFS 4 that both speak. All other servers are mounted in the version they are known to serve.

State the `size` of a new Filestore instance or Azure share, and increase it to grow one. The supplier decides which sizes, tiers and `iops` go together, and a refused order carries its message. `aws.efs`, `google.filestore` and `azure.files` accept `existing` and `adopt`.

Machines in a declared `vpc` need no network options. For others, name the existing network: `subnets` and `securityGroups` at AWS, `network` at Google Cloud and `subnet` at Azure. Plans refuse a new Filestore instance that is in no network. An EFS filesystem in one `zone` takes one subnet. For machines outside a declared `vpc`, the plan takes each one at the same supplier for reachable, so one in another network fails at its mount.

Plans show the price of a hosted filesystem and refuse an order beyond a limit of the account. EFS gets a mount target in each zone where a machine mounts it, and Azure Files one in each network. If somebody else made one, machines use it, also on a filesystem the engine ordered, and the filesystem is not deleted before that target is gone.

`access` on a volume says which programs can mount it at one time:
- By default, programs on one machine. Service instances need such a volume
- `'shared'`: programs on any machine, which can all write
- `{ versions: { keep: '30d' } }`: programs on any machine, which read a published version. An unused version is kept for the stated time

On machines, `'shared'` and `versions` need a shared filesystem as `storage`. In a Kubernetes cluster, its storage class decides about `'shared'`, and `volume publish` reaches no volume there yet. In `local`, one computer runs everything, so state `access` without `storage`.

Each machine mounts a filesystem in a step of its own, so one can fail, wait or leave while the others keep theirs. If a server is lost while a machine mounts from it, the next `apply` mounts the files from the machine that has the disk then. Containers wait for the server and never start on an empty folder in its place. The data stays until `destroy --delete` names it and no machine has it mounted.

Volumes for programs on one machine move with `apply`. Their programs end on the former machine before they start on the next one. If the former one is lost, the server of the files shuts it out first. Until that machine is off, another one that got its address cannot mount them either, and the refusal names both. A machine that is replaced under its name gets these volumes back.

- `access` changes from `'shared'` to one machine once a single machine has the volume, and is refused before
- `destroy --delete volume:uploads` deletes the files through a machine that has the filesystem mounted. If none has, a whole `apply` mounts it first

Disks of `nfs` serve their folder `shared`, and only the machines that mount the filesystem get in. If a line in `/etc/exports` of the server lets somebody else in, the plan shows the server as changed, and `apply` fails with that line until it is out. When you give such a disk to another machine, programs on the filesystem stop on every machine before it leaves, and start again once its new machine serves it. If the former machine cannot let the disk go, it serves again in the same `apply`. Programs wait for a server that is lost, and start again on the new one that gets its disk.

Machines are not switched off or retired while others mount what they serve. A shared filesystem keeps its disk and its source. To change either, declare another one beside it. Volumes with versions move there with `volume move`. For files that programs write, declare new volumes, copy the files there and mount those.

Files between your machines go through their [mesh](networks.md#04-private_paths), or over TLS with a certificate for each machine. EFS and Azure Files are mounted over TLS. Filestore and servers outside the environment take none, and the plan names the machines whose files nothing encrypts.

Publish a folder of your computer as a version, or a folder of another volume such as `volume:uploads/2026-12-29`. Without `--apply`, the command shows the size of the version, how much of it is new on the filesystem and which programs change to it.

```sh
zirbana volume publish production volume:dataset ./dataset --apply
zirbana volume versions production volume:dataset
zirbana volume select production volume:dataset 3f2a90c1 --apply
```

Versions have the digest of their files as their name, so the same folder is the same version. Each version is a whole folder of its own. Files it shares with the version before are linked there and not sent again.

`apply` succeeds without a version, and the programs that read the volume have no copies until the first one. With each publication they change to it one copy after the other and without a release, so none reads half a version. A program that allows no second copy at the same time, for example with a fixed port, stops first, and the preview names it. If a program does not start on it, its former copies stay in service and the command fails. A container outside an app changes with the next `apply`.

[Rollbacks](releases.md#05-rollback) of an app leave its data as it is. `volume select` returns to a former version, named by its first digits. A version stays while it is selected or a program reads it, and then for the time in `keep`. The next `apply`, `volume publish` or `volume select` after that deletes it. `volume versions` lists the readers of each version and the end of that time.

All files in a [backup](backup-and-movement.md#01-coverage) of a volume on a shared filesystem are from one moment. The programs that write to it stand still on every machine until a snapshot exists, for at most a minute. If a program writes to more than one volume, it stands still for each of them, one after the other. One that somebody paused could go on at any moment. The backup then waits a little longer than a minute, in which it pauses nobody. If the container stays paused, the backup names it and leaves the volume out. Unpause or stop it first. A disk of yours with XFS clones the files for it on the machine that serves it. Any other filesystem gets a copy beside them, which takes the space of the volume once more and stays for the next backup. If a look at all files takes longer than a minute, the backup fails without stopping a program. The leading [controller](releases.md#041-controllers) follows the schedule for these volumes. Without a controller, run `zirbana backup create production --resource volume:uploads`. A restore stops the programs of every machine first. Of a volume with versions, the selected one gets an archive while programs read it, and no other archive as long as it stays selected. `zirbana volume publish production volume:dataset archive:latest --apply` brings it back, also on a new filesystem.

To take a volume with versions to another shared filesystem, state that one as its `storage` and run `apply`. This mounts it on the machines of the volume, and the plan names the move that is due. The versions stay where they are until you move them:

```sh
zirbana volume move production volume:dataset
zirbana volume move production volume:dataset --apply
zirbana volume move production volume:dataset --forget --apply
```

Without a flag, the command shows how much there is to copy, the free space and which programs change. With `--apply`, one machine that mounts both filesystems copies every version, each under its name and with its date. Only then do the programs change to the new place, one copy after the other, so each reads whole versions throughout. The former filesystem keeps its versions until `--forget --apply` deletes them there. Until then the volume does not move again, and nobody can delete it or either filesystem.

While a move is open, `volume publish` and `volume select` are refused. When a program does not start at the new place, the command fails and the others go on where they are. Repeat the command to finish, or add `--withdraw --apply` to lead every program back and delete the copy. If one started meanwhile on a machine that does not mount the former filesystem, the command names that machine, and the next `apply` mounts it there. Containers outside an app change with the next `apply`, so run it before `--forget`.

`automaticBackups` of `aws.efs` is separate from these archives: AWS makes such backups every day and charges for them, and you restore them at AWS. Omit it to leave the choice to AWS, which makes them for a new filesystem in one `zone` and for no other. AWS keeps each for 35 days, also after you turn them off or delete the filesystem.

## [06]-[PLACEMENT]

`plan` chooses a machine for each workload and reports conflicts. `place` limits the choice. The [placement library](../../crates/infrastructure/placement/README.md#03-results) applies these rules in order.

1. Require the image platform, access to retained storage and a [path](networks.md#04-private_paths) to what a program uses
2. Fit CPU, memory, GPU, disk and port requirements alongside existing use, and orders within [quotas](#021-quotas) and the `spend` of their pool
3. For processes with a range, raise the smallest part of the wanted copies first, then the number of all copies
4. Move copies off cordoned machines
5. Order as few members of a pool as the copies need, and take back a member that is leaving before a new one is ordered
6. Spread copies across [sites](#01-declaration), zones or regions, then across machines
7. Keep running copies where they are
8. Prefer the machine of a process that a program calls
9. Prefer cheaper unused machines when their prices are known in one currency

Copies that share a machine since another was drained or lost part again once it is back. A copy moves only when its process gains a place, never for balance.

Where not all copies of a range (`replicas: { autoscale: … }`) fit, it gets fewer, down to its `min`. The plan then says for each machine what is in the way: a resource, a port, a quota, the `spend` or the most members of a pool, or a price nobody knows. Once it runs, the connections of a database limit a range too, also in a cluster: the last `apply` set how many copies its apps can have, a release included, and the controller starts no more. A process whose range starts at zero reserves nothing while it has no copy, but the plan refuses it when no machine and no cluster lets it reach what it uses.

Members of a `machinePools` entry take continuous processes that keep no data on a machine, unless the pool serves `builds` alone. Other workloads go there when `place` names the pool. Members beyond the `min` of their pool serve demand alone. Copies do not spread to them, and leave them once the other machines have room. Where the work needs more than one of them, its copies still stand in different zones and on different members. A pool keeps `min` of the members it has while the work fits without them, first those that something runs on. `spend` counts every member that costs already, also one that is leaving. The leader begins to order or give back a member within a second, also while another server starts. It gives back a server of a build too whose computer died before the server was there. AWS, Azure and Google Cloud charge for the boot disk apart, so a pool with `spend` states its `boot` there.

PostgreSQL servers with `standbys` each take a machine of their own, and their clients need a path to each of them. The machine that relays the messages of a database needs a path to the server of their receiver. For a hosted database those are the machines of its app's processes.

In an environment with a second machine or a cluster, each machine in service where a caller of another process may run also holds 64 MiB for the proxy that leads there. A new member of a pool starts with it, before its first copy. The plan is refused where such a machine has no room for it. State `on` for the caller to leave that machine out. The name of such a proxy, `reverse-proxy-<machine>`, is taken for every machine, so no instance can have it.

For a member of a [K3s cluster](clusters.md#02-k3s), placement counts the CPU and memory of workloads beside the pods. A process with a range counts there with its even part of the most copies, and gets no more of them on that member. PostgreSQL without a declared memory limit gets its least there. An `apply` holds that amount back from the scheduler of the cluster, and restarts K3s on the member when it changes.

Cordoned machines take no copy, and neither do those outside a pool that are being [retired](#08-retirement). A process with `replicas: 'each'` leaves them out unless it has a copy there. It also leaves out a machine that is [lost](#07-loss) or switched off, so its app can be released meanwhile. A machine that only gave no answer refuses the release, as nobody knows what runs there.

`place(shop, { on: main })` holds for every process of `shop`, tasks included. A process whose own rule states `on` follows that one. `replicas`, `memory`, `cpus` and `gpus` in the rule of an app count for its only process, and are refused beside a second one. A volume without a rule goes where the rules of the programs that mount it agree.

Processes, containers, daemons and self-hosted instances count their declared memory and CPU limits. `place(api, { memory: '2GiB', cpus: 1.5 })` overrides a process in one environment. Service defaults reserve capacity when the instance omits a limit. PostgreSQL servers without a declared memory limit [share what is left](postgresql.md#041-memory). Old and new process copies can overlap during a release and count once in placement, so leave room for both.

`plan` reads TCP listeners and memory use over SSH. Machines reporting the same boot ID are unavailable for placement. The plan excludes this environment's containers and units from outside use and reserves the unused part of other containers' memory limits. Processes without a route need their port on loopback. [Ingress ports](networks.md#01-open_ports) depend on the route. A conflict on private port 8081 can first surface during `apply`.

When usage is unread, the plan reports it as unknown and cannot reserve that capacity. For new servers it uses catalog memory and declared or included boot capacity. Leave room for the system. `apply` can refuse a workload once the machine reports its actual capacity. An unsupported service such as `identity()` takes no machine, memory or port.

### [06.1]-[SCALING]

```ts
const burst = machinePool('burst', aws({ region: 'eu-central-1', instanceType: 'c8g.large', launch }), 3, {
    boot: { size: '40GiB' },
    spend: { amount: 0.4, currency: 'USD', per: 'hour' },
});

environment(
    'production',
    web,
    burst,
    place(shop.processes.api, { replicas: autoscale(2, 20, [{ cpu: 0.7 }, { requests: 50 }]) }),
    place(shop.processes.mailer, { replicas: autoscale(0, 8, [{ queueAge: '30s' }]) }),
);
```

Between deployments, the leading [controller](releases.md#041-controllers) follows the load of each range. It reads the queues of `queueAge` each second, and CPU, memory and requests once per collection period. Without a controller, the counts stay as they are, and `plan` says so.

- Whichever target needs the most copies decides, and more copies start at once
- Copies stop once fewer have sufficed for the `stabilization` of the range, 5 minutes by default, with all targets read
- Copies get a place by the rules above. Where none is left, the controller orders a member of a pool, and they start once it is in service
- Each machine in service has the images and networks of the programs that may run on it, a new member before its first copy
- Machines and offers with a CPU architecture that the image of the running release lacks get none of its copies
- Shared volumes of those programs are mounted there as well where it reaches the files, and stay when a peak is over
- Prices and quotas of a pool are read when copies lack room, and hold for 5 minutes
- When a count falls, copies leave the members beyond the `min` of a pool first
- Once per `stabilization` of a pool, the controller also looks whether the other machines have room for its copies by now
- Members go back to their supplier once nothing has needed them for the `stabilization` of the pool, 10 minutes by default
- Programs that do not start keep a member only while a copy of them has its place there
- `machine status` names what does not run on a new member. Due updates of that host go first, and what did not run is tried again after them
- Containers, daemons, servers, volumes and entrances keep a member, as do visitors who are still led there and a build that runs on it
- Orders that nothing needs any more are withdrawn, and a member that drains to be given back is taken back before another is ordered
- `spend` per month or year counts whole months, with the monthly cap of DigitalOcean. Per hour, day or week it counts the full price
- Missing members up to `min` are ordered as far as `spend` pays for them. Demand never orders members of a pool that serves `builds`

Counts and members change under claims of their own, so a peak gets its copies during a long deployment or a watched rollout too. Processes that wait for a restore keep their count, and so does everything in a stopped environment. After either, and under a new leader, a count begins from the recorded one and waits a whole `stabilization` before it falls.

Copies without a place are listed in `controller status` and `release status`, with the time since when and with what is in the way for each machine. The alert [`demand-unmet`](observability.md#045-controller_alerts) opens after a heartbeat. The controller tries again once per heartbeat, and at once when a machine comes into service or the count changes.

## [07]-[LOSS]

SSH that fails says nothing about the server behind it. Before the engine treats a machine as lost, one of these has to confirm it:

| [INDEX] | [WHO]            | [WHEN]                                                                                                  |
| :-----: | :--------------- | :------------------------------------------------------------------------------------------------------ |
|  [01]   | Its supplier     | Server is off, deleted or on a failed host, and no controller reaches it                                |
|  [02]   | Most controllers | At least a pair of them, and more than half of all enrolled, missed it for `recovery.after`             |
|  [03]   | You              | `zirbana machine fence production machine:web`, with `--off` if it is switched off and nobody proves it |

Your word that a server is off counts where it has no supplier, or where its supplier does not answer. It does not count against a supplier that shows the server running.

Controllers cannot miss the machine they run on. For a verdict without a supplier, [install controllers](releases.md#041-controllers) on 3 machines, as 2 never reach one.

No machine is lost while visitors still get answers at its entrance, even if SSH fails from everywhere. Cutting its power would end what works.

Machines that fall silent at the same moment without a word of their suppliers look like a failure of the network. Nothing is done then, and an alert opens. Silence behind a jump host that is silent itself proves nothing either.

Once a machine is lost, a [controller](releases.md#041-controllers) works through these steps and records each before it begins. Deployments, rotations and restores of other machines go on beside it. A deployment leaves out the steps on the lost machine, and a plan after its return lists no change because of that. Entrances that are lost need no way to new copies, and get their routes when they return. A restore with data on the lost machine is given up, so that the programs it stopped elsewhere run again.

1. Routes lead elsewhere, and copies without data of the machine start on others. Those using a database there start too, and connect once it is back
2. Writes end. Its supplier cuts the power, and no successor of a writer starts before that is proven
3. Server starts again. Most come back with everything on their disks. Databases that a standby can take over come first
4. New server takes its place, if the former is gone or stays silent for 15 minutes after its start
5. Machine returns. It gets the active release before it takes requests again

Copies that find no place at the first try, or whose app is being changed, are tried again every ten seconds while the machine is away, also while its supplier starts the server.

Workloads that do not start there keep no machine from returning. They get no requests, and the machine serves with the others. The change stays open until they run or a newer one takes its place, and `machine status` names them. Copies have `keep.startTimeout` to get ready. What failed is tried again after as long as the return has lasted by then, at most five minutes, and at once when you repeat `machine return`. No other host is updated meanwhile.

If the machine was being drained or retired when it was lost, that goes on once it is back, and no visitor is led to it in between.

Programs on other machines go on with a volume they share. A [volume for one machine](#054-shared_filesystems) on a shared filesystem stays with the lost one until its replacement is there or an `apply` moves it.

On a new server, the leader installs the [controller](releases.md#041-controllers) of the former one with its own credentials, so the next loss finds as many observers as before. Without another controller, `machine status` asks you to install it again.

Recovery waits for you before it cuts a server that belongs to somebody else, that [another environment uses](#012-shared_hosts) or whose power cut erases recorded data. It also waits before a new server that would lose data or is paid for a whole term.

`zirbana machine status production` shows the state of each machine, what a step waits for, which data awaits a restore and why its [entrance](routes.md#061-withdrawal) is out of service. Without a controller, `machine fence` and `machine replace` go through the same steps while they run.

Set `recovery: 'manual'` on the environment to decide on each step yourself, or `recovery: { after: '5m', replace: false }` to wait longer and never order a server alone. `after` defaults to `2m`.

After a reinstall by the supplier, the server presents another SSH key. Confirm it and set `connection.host` to reconnect.

### [07.1]-[REPLACEMENT]

`zirbana machine replace production machine:web` shows what a new server in the place of a lost one brings back: each database, bucket, key-value store and volume of its local storage with the archive and its time, or the [newest instant](backup-and-movement.md#054-machine_loss) of a continuous archive. `--apply` reserves these archives, gives the former server back and orders the new one under the same name. It needs a declaration that can order a server.

- Disks, addresses and routes move to the new server
- Workloads wait for lost local data until you [restore its archives](backup-and-movement.md#054-machine_loss). All others run when the command ends
- Servers of that data start with empty databases, which the restore fills. No seed runs in them
- Apps start the release that ran before
- Images that only the lost machine had are [built again from the released files alone](releases.md#02-apply)
- While the checkout has other files than the release, an app that needs such a build waits and everything else starts
- Continuous archives are read from your computer, which needs Docker for it, as their server is gone
- Data without an archive stops the replacement, and so does a data server that no app uses
- Bring the machine back then, or give up single addresses with `--abandon app:shop/volume:cache` or `--abandon instance:main`
- Lost data returns to a server with the same engine and storage. Declare both as they were until the restore ends
- If local data was lost, suppliers that can keep the former boot disk do so. Look there for Docker volumes that no archive has
- [Fence](#07-loss) a server that may still run first. Replace one that its supplier no longer has at once
- Settle [unfinished orders](providers.md#04-lost_replies) of the machine first

Another loss keeps the archives that still wait and adds those of data lost since. Keep independent writers off the new server until the restore ends.

For a machine that is in service and holds no local data, the same command puts the new server beside the present one first:
1. Supplier gets the order for the new server. Present one serves on
2. Work leaves the present one as in a [drain](#041-drain), once the new one takes a login
3. Present server is given back. New one takes over its name, disks, addresses and routes, and work returns

Both are paid for until the last step. The preview says so, and `machine status` names the server that waits.

- If the supplier refuses the order or its server never answers, that one is given back and the present one serves on
- Machines that were drained before stay drained after a refused order. Repeat the command to order again
- `machine return` gives the new server back while the present one is still there
- Loss of the present server gives the new one back and begins [recovery](#07-loss). If the machine returns, its replacement starts again
- Orders that lost their answer stay with the open change until [`state settle`](providers.md#04-lost_replies) takes or closes them
- `destroy` waits for the end of a replacement, as only the open change names the new server
- Azure launches that name a network interface cannot run twice, so the order is refused. [Fence](#07-loss) the machine first, then replace it

If the machine is the only entrance, hostnames are offline from the drain until the new server serves them, and the preview says so. With another address, visitors whose resolver still answers the former one stay out for up to the `ttl` of the records longer. An address that moves along, such as a reserved one, avoids that.

### [07.2]-[MANUAL_RECOVERY]

For a lost server the engine cannot replace from its declaration, first identify any surviving disks and recovery copies.

1. Replace the declaration with a new machine under another name. Include [`retireMachine`](#08-retirement) for an owned provider machine
2. Preview `zirbana destroy production` with `--delete` for each lost resource, such as `--delete app:shop/database:db`
3. For a lost direct SSH machine also add `--delete machine:web`. Name any lost [volume](#051-volumes) separately
4. Add `--apply` to forget those records, then apply the replacement and restore data before reopening writes

Protection keeps data recorded. Once the machine has left the definition, set `protect: false` on the protected data or instance before `destroy --delete`. If only the volume is gone and the machine is still declared, apply the change to protection first, even if the service cannot start.

### [07.3]-[LOST_STATE]

After losing deployment state, keep the backend and environment names. Reconnect to the original server if it survives. Use [`adopt` with `mark`](definition.md#032-lost_state) to reclaim marked provider objects. The boot disk and, at Azure, the network card and address take the machine's new mark too.

For a surviving data disk, declare its provider ID, the same `filesystem` and its [named volumes](#051-volumes). Use `existing` to keep the current attachment or `adopt` to attach a free disk. Without a recorded attachment, stop writers and detach the disk from any other machine first.

For machine-local storage, keep the original Docker volumes and the server's records in `/var/lib/zirbana/volumes`. Each record ties the current owner and any archive address to the Docker volume's name and creation time. Docker's label can still carry a former name after a rename.

Without a machine record, `apply` matches the Docker name against the declaration and its aliases. Restore the record before reusing a former name. Recovery stops if more than one volume matches or if Docker disagrees with the record. If no volume matches, `apply` can create empty storage. Locate the original data or a recovery copy before starting writers.

Run `zirbana apply production`. Even if Docker lost its mounts, the engine looks up the current volume name and its [aliases](definition.md#021-aliases) in the records of this project in `.volumes` on the disk. The provider, location, account, disk identity and filesystem UUID must match them. Records stand beside the directories, so a volume whose directory is missing is refused and never made again empty. To move data to another disk, use a [volume transfer](backup-and-movement.md#06-moves).

Without a record on the disk, `apply` opens and creates nothing there under a name that the deployment state or a surviving Docker volume of this project still has. While any directory on the disk has no readable record, no other volume is created on it either, as those files could be the ones you look for. The [volumes library](../../crates/storage/volumes/README.md#031-files_on_the_mount) says how to choose a record by hand.

Keep each service's address, engine and any surviving container in place. For a self-hosted service, `apply` can recover server access from the volume's access file or, when the file is absent, a matching container that mounts the volume. Follow [database recovery](backup-and-movement.md#051-databases) to reconnect clients.

## [08]-[RETIREMENT]

Ordered or adopted servers stay billable after their declarations leave. To retire the current server, replace its declaration with `retireMachine` and the address of the machine. The environment has a record of the server, its supplier and its native ID. Here only `web-2` joins the environment.

```ts
import { environment, machine, retireMachine } from 'zirbana';
import { digitalocean } from 'zirbana/digitalocean';

const offer = digitalocean.droplet({ region: 'fra1', size: 's-1vcpu-1gb', launch: { image: 'debian-13-x64' } });
const web = machine('web-2', offer, { connection: { user: 'deploy' } });

export const production = environment('production', web, retireMachine('machine:web', { storage: 'delete' }));
```

Move retained data and apply the new placement first. Review `zirbana destroy production` for the server and the disks it will erase or leave. Add `--apply` to retire it.

- `retireMachine` keeps the boot disk by default. DigitalOcean, Hostinger, Incus and ephemeral boot disks require `storage: 'delete'`
- Other attached disks stay. Local storage disappears with its host
- EC2 Spot and instance-store servers, and Azure servers with an ephemeral boot disk, use the supplier's direct removal operation
- End an EC2 fleet or Auto Scaling group before retiring a member to prevent an automatic replacement
- Active workloads or routes block retirement. `storage: 'delete'` also refuses any retained volume on the server
- Hostinger servers run with their disk until the paid term ends. The environment forgets them once their subscription renews no more

When `destroy` lists a separate [failed order](releases.md#07-removal), `--delete machine:web/order:<uuid>` selects that request and leaves the current server in place. Removal deletes the failed server's boot disk, including any data on it. Separate data disks stay.

Suppliers can continue billing for retained objects. Use their recorded IDs or [ownership marks](providers.md#03-ownership) to locate them.

| [INDEX] | [OBJECT]                       | [TO_END_IT]                                                          |
| :-----: | :----------------------------- | :------------------------------------------------------------------- |
|  [01]   | Boot disk of a retired server  | Delete it at the supplier, as state holds no record of it            |
|  [02]   | Disk, snapshot or image        | Remove the declaration and name it, as in `--delete disk:storage`    |
|  [03]   | Address on a server that stays | State `detached: true` and apply, then take it out and run `destroy` |

Attached disks and addresses stay with a server that remains. [Detach](#052-attachments) them before removal. Adopted addresses also need `--delete`. If a reservation lacks both a provider mark and a distinct immutable ID, the engine refuses release.

## [09]-[SERVERS_YOU_KEEP]

For a direct SSH machine, remove its declaration and apply the new placement. Keep the previous login and key usable. `plan` lists the former machine as undeclared. `zirbana destroy production` previews cleanup and `--apply` performs it while the server keeps running.

1. Remove environment containers, networks and release images after cached DNS answers pointing there expire
2. Remove the environment's units, its [firewall rules](networks.md#021-host_firewall) and boot entries for kernel settings
3. Remove the engine, its records of the environment and the cleanup timer unless another environment's units or expiring containers need them
4. Remove Docker only if the engine installed it and no container, volume or unit remains

Declared or protected workloads, active routes and retained [volumes](#051-volumes) can prevent cleanup. Docker stays with its volumes. Files and packages from upkeep, daemon data in `/var/lib/zirbana` and unrelated images under `/var/lib/docker` or `/var/lib/containerd` stay. Repeat `destroy` after a failure to remove what remains. That also finishes a removal of Docker's packages that stopped after its daemon was gone, for example when the server restarted.

If a declared machine fails to answer, cleanup waits because different names may reach the same server. A shared Docker engine ID identifies a server already in use under another name. With the same SSH address and port and no retained data, a complete `apply` can forget the former name directly.

`--delete machine:web` forgets a former SSH machine without connecting to it. This also forgets storage records for its process replicas and containers. Service data and named volumes need separate selections. Lost data that awaits a restore keeps waiting for its archive. Any files still on the server remain there.

Jump hosts stay while a former machine behind them does, as nothing else reaches it. Name both in one command, and the machine behind goes first.

Machines under `existing` and those never recorded by a complete `apply` get no automatic host cleanup. To stop their workloads, keep them declared and use [`destroy production --workloads --apply`](releases.md#07-removal). This stops workloads throughout the environment.

## [10]-[NOT_BUILT]

- Watch what starts on every machine while a volume is captured. Containers are compared before and after it, so one that came and went writes unseen
- Move a volume for one machine on a shared filesystem by itself after a drain or loss. The next machine first needs the mount, which takes an `apply`
- Move a volume whose files programs write to another filesystem, to or from a disk, or into Docker storage. The plan refuses another `storage` for it
- Publish versions in `local`. A volume with versions is one empty Docker volume there, which programs can write to
- Publish versions into a volume of a cluster. `volume publish` refuses it and asks for a shared filesystem as `storage`
- Say in a plan how much space the first copy of a volume for its backup takes, and delete that copy once the volume leaves the backup
- Detach a disk from a running server once an `apply` can end its writers for good. Until then only a stop proves that nothing writes to the disk

Programs that write to a volume have to stand still from its last copy until they start at the new place. Volumes with versions can be read in both places, so `volume move` takes them between shared filesystems.
