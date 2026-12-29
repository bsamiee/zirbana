# [MACHINES]

Machines are Linux servers that run Docker workloads and native services. The engine connects over SSH. An environment can use servers you operate, manage existing servers at a [supplier](providers.md#02-support) or order new ones. Rust callers can manage servers directly with [compute](../../crates/cloud/compute/README.md).

## [01]-[DECLARATION]

For a server you operate, write `machine('web', ssh({ host: '203.0.113.7', user: 'deploy' }))`. Put `user` and `port` inside `ssh`. The defaults are `root` and 22. A non-root login needs passwordless `sudo`. When a name has more than one address, the engine tries the next after 250 ms and keeps the first connection.

For a provider machine, put the login in `connection` on `machine`. Choose one way to acquire the server.

- Supply `launch` on the provider offering, or `order` at Hostinger, to let `apply` buy the server
- Give `machine` an [`existing` ID](definition.md#03-existing_objects) to leave power, size and disposal to its operator
- Give `machine` an `adopt` ID to take over management. The first apply can stop the server to resize it
- Omit both launch settings and native ID to price the offering without ordering

Both `ssh` and `existing` allow [changes inside the host](#03-host_changes). To enroll a running server separately from deployment, run `zirbana state adopt production machine:web`. This records its SSH host key. For a provider server it also acquires the native ID according to `existing` or `adopt`.

### [01.1]-[SSH]

Supply `ZIRBANA_MACHINE_WEB_KEY` for `machine:web` or choose an [SSH agent or certificate](security.md#04-changed_values) in `connection.identity`. Use `connection.jump` for another machine in this environment that can reach the server. On a provider machine, `connection.private` selects a private or public address. Without it, the engine follows the launch settings or tries a public address first for an existing server.

`connection.host` selects a host key or certificate authority. Otherwise `apply` records the first accepted host key and requires it on later connections. On a preexisting server, matching keys and `@cert-authority` entries in `known_hosts` apply to the first connection.

Matching `@revoked` entries apply even to a declared key. If the recorded key is revoked, `apply` can record a replacement that `known_hosts` trusts directly or through an authority. To replace an unrevoked host key, set `connection.host`. See [loss](#07-loss) after a reinstall.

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

On `machine`, set `boot: { size: '80 GiB' }` for a new AWS, Azure, Google Cloud or Incus server. Add `boot.kind` for a provider disk type. AWS and Google Cloud accept provisioned rates where supported. Azure derives them from the type. Incus uses the storage pool's type. DigitalOcean and Hostinger set the boot disk from the plan.

Unavailable catalogs or sizes hold up the order. A missing or ambiguous price permits it with `cost: unknown`, as do adopted zones, buckets at an account, addresses, snapshots, images, NAT gateways and [disks with more than one rate](#05-disks_and_addresses). The last line of a plan names them. Networks, routes, peerings and tunnels cost nothing by themselves.

AWS, Azure and Google Cloud bill the boot disk beside the server. State `boot`, and at Azure also `boot.kind`, to see its price. Without it the disk takes the size of its image, and the cost of the server is unknown. Allow for public addresses and traffic beyond the server price.

`apply` allows 15 minutes for a server to run and 15 more for SSH, cloud-init and Docker. A timeout can leave a billable server. Repeat `apply` to continue with it or [resolve an unanswered order](providers.md#04-lost_replies). Hostinger can require payment or setup in hPanel. After a cancellation or refund, `apply` can buy again.

### [02.1]-[QUOTAS]

New servers, disks, snapshots and addresses count together against the quotas of their account. `plan` names any exceeded quota before purchase.

- Free slots of a matching reservation at AWS or Google Cloud are used up first. At AWS, it has to be open to every matching server
- AWS servers without a zone count the free slots of their whole region, and AWS can still place them where none is free
- Boot disks and public addresses of new servers, growing disks, IOPS, throughput and images are not compared with a quota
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
|  [03]   | Systemd units and timers                            | Daemons, message relay, liveness, scheduled backups    |
|  [04]   | Engine binary, data directory and cleanup timer     | Host services or expiring containers                   |
|  [05]   | One file in `/etc/sysctl.d` that enables forwarding | Machine forwards a static route                        |
|  [06]   | `insecure-registries` in `/etc/docker/daemon.json`  | Registry stated as `http`                              |
|  [07]   | `/etc/docker/certs.d/<host>/ca.crt`                 | Registry stated with an `authority`                    |
|  [08]   | Persistent journal and collection service           | Continuous [collection](observability.md#03-collector) |
|  [09]   | Monitoring service                                  | This machine evaluates alerts                          |
|  [10]   | Mount and automount units                           | [Disk](#05-disks_and_addresses) with a filesystem      |

Docker needs access to the image registries and `quay.io` for the HTTP, TCP and draining helper. The controller, route probes and monitoring service need the host’s trusted root certificates to start their HTTP clients. On a minimal Debian installation, include `ca-certificates` in [upkeep](#031-upkeep).

System services run `/usr/local/sbin/zirbana` and store their data in `/var/lib/zirbana`. For deployments from macOS or across CPU architectures, supply the matching Linux builds and `SHA256SUMS` in [`ZIRBANA_ENGINE_ASSETS`](../../cli/README.md#016-installation). Install a [controller](releases.md#041-controllers) separately.

Use `zirbana metrics production` for [machine activity](observability.md) and `zirbana connect machine:web production` for a shell.

### [03.1]-[UPKEEP]

Put `upkeep` on a machine and `maintenance` on its environment. Here `apply` installs a package, writes a file and sets a kernel value. The update window opens on Sundays at 02:00 in Vienna.

```ts
import { environment, machine, ssh } from 'zirbana';

const web = machine('web', ssh({ host: '203.0.113.7', user: 'deploy' }), {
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

Host files take absolute paths and plain text. `mode` is octal text such as `'0600'` and defaults to `'0644'`. Kernel values are single-line strings. Removing a package or path leaves it installed. Removing a kernel setting clears its boot entry and leaves its live value. Set `upkeep.firewall` for the [host firewall](networks.md#021-host_firewall).

`opens` takes five cron fields, in UTC unless a zone follows in brackets. A controller or `zirbana maintain production` installs security and Docker updates one machine at a time. Maintenance needs systemd and supports Debian from version 12, Ubuntu from 22.04, Fedora, and RHEL, CentOS Stream, Rocky Linux, AlmaLinux and Oracle Linux from version 9. A plan that observes an unsupported distribution reports it.

Maintenance skips stopped environments. Each machine, including one under `ssh` or `existing`, needs a recorded host key and the last applied capacity, connection and choice of ownership. An active [scheduled or requested run](processes.md#041-scheduled_and_requested_runs) defers that host.

Before starting updates or requesting a reboot, maintenance refuses [shared hosts](#012-shared_hosts) even under different users. It also defers the host when it cannot read the other environments' state or finds any of these workloads.

- Running containers outside the project, including unlabeled ones. The shared preview proxy is exempt
- Running, paused or restarting project containers the engine cannot match to a deployed workload or ingress
- Active `zirbana.` units outside the project, except the installed cleanup timer
- Active `zirbana.` units with an unexpected file, a unit-specific override or a pending reload
- Project commands still running under a timer, even after the timer stops

Maintenance requires the [managed firewall](#032-host_drift) to match the applied policy. Finish any change that left both old and new policies active. `apply` still installs declared packages and writes host files on a shared machine.

`deferred` lists skipped machines and the reasons. Before an attempt starts, a missing or outdated host record only defers that machine. A refused update or reboot fails `maintain` with a partial report. Maintenance can continue to other hosts until a pending update needs attention.

Before starting updates, the engine records the SSH host key, machine ID, boot ID and update attempt. The host saves each package command's outcome before starting the next command. After a lost reply, repeat `zirbana maintain production`. It resumes the same attempt only on the original host and skips recorded successes even after a reboot or removal of the transient systemd unit.

When a command fails, inspect `journalctl -u <unit>` with the unit name from the error. After correcting the cause, repeat `maintain` or let the controller resume at the failed command in an open window.

When the host records a command start but loses its exit status, maintenance waits for your decision. In the partial report from `zirbana maintain production --json`, `pending` names the machine and `uncertain` identifies the attempt, command and systemd invocation. Use the `journalctl` command in the error to compare that invocation with the APT and dpkg logs or DNF history. Pass the UUID from `uncertain.invocation` to one of these commands.

| [INDEX] | [COMMAND]                                              | [WHEN]                      |
| :-----: | :----------------------------------------------------- | :-------------------------- |
|  [01]   | `zirbana maintain production --completed <INVOCATION>` | Command already succeeded   |
|  [02]   | `zirbana maintain production --retry <INVOCATION>`     | Safe to repeat this command |

If neither choice is safe, leave the attempt pending. Each decision applies to one command on the pending machine. A retry gets a new invocation UUID, and the engine rejects decisions for earlier invocations. If you lose the reply, run `zirbana maintain production --json` without either flag to resume and read the current outcome.

You can record a decision outside the window. Maintenance starts an update worker or requests a reboot only in an open window. A running worker can finish the remaining commands after the window closes. Maintenance restores workloads while a required reboot waits for the next window. A host that does not act on a reboot request within a minute returns to service the same way, and `maintain` fails. The next run in an open window requests the reboot again.

After a reboot, maintenance expects a new boot ID and the selected kernel when known. With another kernel, it restores the workloads, names both kernels and leaves the host pending. Repair the boot loader and run `zirbana maintain production` in an open window, which reboots the host once more. The controller never does so by itself.

Maintenance waits for Docker and disk-backed volumes and resumes recorded containers and services. One that does not return holds up no other, and the error names each. With all of them back, maintenance restores affected routes before advancing. A single copy can be unavailable during the update. Once a host finishes, its next update uses a new attempt in a later window.

### [03.2]-[HOST_DRIFT]

`zirbana drift production` compares [declared, recorded and observed values](releases.md#011-observation) for provider identity, power, size, SSH host key, Docker engine ID and mounted filesystems. For `web`, upkeep differences appear under `machine:web/runtime`.

Drift covers both the current declaration and the last applied settings. Editing the definition alone leaves the recorded values unchanged.

- Packages report whether each name is installed
- Files report mode and content at each path. A symlink or directory counts as an absent file
- Drift normalizes whitespace in live kernel values and compares the project's boot profile even after removal of the last setting

For file and profile contents, the report shows `declared` or `recorded` for a match and `changed` for other contents. It omits both text and digests.

For the [host firewall](networks.md#021-host_firewall), the report compares this environment's declared policy, the policies recorded by `apply` and those on the host. The record can include both old and new policies until withdrawal succeeds. After the last policy for this environment is withdrawn, its reappearance counts as drift.

While this environment has a policy on the host, drift compares the boot rules with the combined policies of all owners. It checks the systemd unit's contents, loaded file, unit-specific overrides, pending reload and enablement.

Live comparison covers only the engine's nftables table. A missing table counts as drift for an applied policy. The engine loads the recorded policies into a private network namespace and compares what nftables lists there with the live table, so an update of nftables is no drift. The table can include the exception for the SSH session that applied the policies. Any other rule counts as drift.

If the rules or boot unit remain without the owners file, drift reports the firewall under `unread`. Restore `/etc/nftables.d/zirbana-machine.json` before applying changes. A missing policy record for an applied firewall or a host without `nft` also appears under `unread`.

## [04]-[CHANGES]

Changing size, or `cpus` and `memory` on Incus, stops the server and its workloads before resizing. The engine requests a guest shutdown and can force it off when needed. If a resize is refused after shutdown, it tries to restart the old size. A resize preserves persistent disks. A stop can erase local SSD data, so `plan` refuses to resize a running server that has it. Stop it at its supplier after preserving that data. A stop also empties the temporary disk of an Azure server, and `plan` says so in a note. `plan` also refuses while another environment or machine uses the same server. Change one machine per `apply` when separate outages matter, since resizes can run concurrently.

Changing the launch image, launch network, provider scope, boot disk or Hostinger plan requires a replacement. Declare the new machine beside the old one, move workloads with [`place`](../SHAPE.md#012-environments) and [retire](#08-retirement) the former machine. Move machine-local data through [archive and recovery](backup-and-movement.md#06-moves) or reattach a declared disk.

If somebody stops or suspends a server at its supplier, the next `apply` starts it, unless it is `existing`.

## [05]-[DISKS_AND_ADDRESSES]

Declare `disk`, `diskSnapshot`, `machineImage` and `reservedAddress` in the environment. Each can outlive its server. Here PostgreSQL stores its data in a directory on an attached disk.

```ts
import { app, backend, disk, environment, instance, machine, node, postgres, volume } from 'zirbana';
import { digitalocean } from 'zirbana/digitalocean';

const shop = app('shop', node('./shop'), { resources: { db: postgres() } });
const offer = digitalocean.droplet({ region: 'fra1', size: 's-2vcpu-4gb', launch: { image: 'debian-13-x64' } });
const web = machine('web', offer, { connection: { user: 'deploy' } });
const storage = disk('storage', { on: web, size: '80 GiB', filesystem: 'ext4' });
const data = volume('data', { disk: storage });
const primary = instance('postgres', 'primary', { serves: [shop], volume: data });

export default backend('shop', shop, environment('production', web, storage, data, primary));
```

`on` selects the machine, account and location. Where the offering omits the AWS or Azure zone or DigitalOcean region, an attached disk order waits for the machine's observed location. A new disk needs a size. Increase it to grow the disk and any declared filesystem. A disk cannot shrink or change type.

At AWS, Azure and Google Cloud, pass a type such as `diskKind('io2', { iops: 4000 })` to `disk`. Some types also take `throughput`. Defaults are `gp3`, `Standard_LRS` and `pd-standard` respectively.

Disk pricing covers capacity per hour or month. Operations can cost extra. Provisioned IOPS or throughput, Hyperdisk, `pd-extreme`, `UltraSSD_LRS` and Incus disks give `cost: unknown`.

Without `filesystem`, the engine leaves a raw device. With `ext4` or `xfs`, it needs a writable whole disk on one machine, with no other mounts. Incus needs a block volume. `apply` identifies the guest device from the provider attachment.

Declare `filesystem` on the original disk order to initialize a blank disk. The engine formats it only when the order, owner and device still match and it finds no signatures. It uses the order UUID for the filesystem. Snapshot copies, disks under `existing` or `adopt` and disks ordered without `filesystem` must already have the matching filesystem.

Systemd mounts by filesystem UUID under `/var/lib/zirbana/disks`. The engine records the disk identity, filesystem type, UUID and mount path. A changed identity or duplicate UUID on the host blocks preparation. Detach a mounted disk before dropping its filesystem declaration.

At boot, systemd starts an automount before Docker. Boot can continue without the disk. Access to its path can wait or fail until it appears. On a running host, adding a mount leaves existing workloads running. During deployment, consumers wait for the engine to prepare their volume.

Machines with disk-backed volumes run the [liveness daemon](processes.md#021-liveness). It retries startup after a late disk attachment when Docker reports a local volume mount failure under the disk path. The container must belong to the current deployment, have stopped or failed to start and use `always` or `unless-stopped`. Other startup errors may require another `apply` after the disk returns.

### [05.1]-[VOLUMES]

Use `volume('uploads')` for Docker storage on the chosen machine. Add `{ disk: storage }` for a directory on its mounted filesystem. Declare each volume by name in every environment that uses it. Local development uses Docker storage. Volumes take neither `existing` nor `adopt`.

Set `mounts: { '/uploads': uploads }` on a process or container. Each path must be absolute, with no empty, `.` or `..` components. All consumers run on the volume's machine. At most one self-hosted instance can use a given `volume`. [Backups](backup-and-movement.md#01-coverage) capture that service's data through the service and other named volumes as files.

Machine-local volumes stay on their machine. Disk-backed volumes can share a disk. Each has its own directory and an ownership record in `.volumes` at the root of the filesystem. Keep this catalog with the disk. After a [move](#052-attachments), `apply` recreates missing Docker mounts on the destination and reopens the same directories. Repeat `apply` after an interruption to finish creating a volume.

Apply a [rename](definition.md#021-aliases) before reusing the former name. The renamed volume keeps its directory and Docker name. Remove the alias before declaring another volume under the former name. That volume gets separate storage. While the renamed volume holds the original archive address, [archive operations](backup-and-movement.md#06-moves) use its current address and exclude the new volume.

Remove the mounts and declaration before deleting a volume. Keep its disk attached to a reachable machine. Review the whole `zirbana destroy production --delete volume:data` plan before adding `--apply`. It can also remove other obsolete resources. Any container left with the volume mounted blocks deletion, even if stopped. Other Docker mounts that overlap its directory also block deletion.

`destroy` removes the Docker volume and its directory. It leaves the disk and its other volumes intact. Before deleting files, the engine moves the directory into the catalog so `apply` cannot reopen it. Repeat `destroy` with the same selection to finish an interrupted deletion.

For retained storage of a container or process, select `container:worker`, `app:shop/process:web` or a copy such as `app:shop/process:web/machine:web/replica:1`.

### [05.2]-[ATTACHMENTS]

Set `detached: true` to reserve a disk or address without attaching it. A detached asset can take its own credential prefix. An attached one shares the machine's account and needs a compatible location. `existing` keeps the current attachment. Use `adopt` to move it.

To move a disk, change `on` and include all consumers in the apply. A protected or omitted consumer can prevent the move. The engine requires the recorded attachment and a compatible destination before detaching. A different source, slot or extra attachment blocks the move. Move one disk per apply when servers exchange disks.

On a running managed source with a recorded mount, `apply` uses SSH to disable the matching mount and automount units for the next boot. It then powers off the server and detaches the disk. Stop the source yourself for a raw disk, an operator-managed server or a stop that would erase local storage. If neither the definition nor the last `apply` declares the source, stop it if it still runs, detach the disk at the supplier, then repeat `apply`.

Host preparation removes old unit files if it reaches the former host later in that apply. Otherwise the files can remain. On a source already stopped at detach, they can still be enabled.

`reservedAddress('front', { on: web })` assigns IPv4 by default. At AWS, Azure and Google Cloud it replaces the public launch address, ending connections to it. AWS and DigitalOcean move the reservation in one step. Azure and Google Cloud unassign it first, leaving a gap. Changing `interface` takes the same steps on the same server. A public ingress address moves after apps, services and routes are running at the destination.

Google Cloud regional disks and global addresses use resource paths such as `projects/shop/regions/europe-west1/disks/data`. Regional disks support attachment. Global addresses can be adopted and removed but cannot attach to a server.

### [05.3]-[COPIES]

`diskSnapshot('before', storage)` captures a disk. Use `snapshot` on a new disk to start from that copy. A machine can stand in for the source disk to locate an existing snapshot in its account and location. Stop writers before taking a consistent copy. A copied volume catalog still identifies the original disk. Use a [volume transfer](backup-and-movement.md#06-moves) to move a named volume to a different disk.

`machineImage('base', web)` captures the boot disk of a stopped server. Stop it first. The engine can restart a managed server after capture. At AWS, deleting an image also deletes its snapshots unless another image uses them.

Azure requires a generalized server, which cannot restart, and `launch.security: 'standard'`. Otherwise Azure can choose Trusted Launch where supported. Explicit `'trusted-launch'` enables Secure Boot and a virtual TPM. Select `'standard'` for unsigned drivers.

## [06]-[PLACEMENT]

`plan` chooses a machine for each workload and reports conflicts. `place` limits the choice. The [placement library](../../crates/infrastructure/placement/README.md#03-results) applies these rules in order.

1. Require the image platform, access to retained storage and a [path](networks.md#04-private_paths) to dependencies
2. Fit CPU, memory, GPU, disk and port requirements alongside existing use and fit orders within [quotas](#021-quotas)
3. Prefer keeping running copies where they are
4. Spread copies across zones or regions, then across machines
5. Prefer cheaper unused machines when their prices are known in one currency

Processes, containers, daemons and self-hosted instances count their declared memory and CPU limits. `place(api, { memory: '2GiB', cpus: 1.5 })` overrides a process in one environment. Service defaults reserve capacity when the instance omits a limit. PostgreSQL servers without a declared memory limit [share what is left](postgresql.md#041-memory). Old and new process copies can overlap during a release and count once in placement, so leave room for both.

`plan` reads TCP listeners and memory use over SSH. Machines reporting the same boot ID are unavailable for placement. The plan excludes this environment's containers and units from outside use and reserves the unused part of other containers' memory limits. Processes without a route need their port on loopback. [Ingress ports](networks.md#01-open_ports) depend on the route. A conflict on private port 8081 can first surface during `apply`.

When usage is unread, the plan reports it as unknown and cannot reserve that capacity. For new servers it uses catalog memory and declared or included boot capacity. Leave room for the system. `apply` can refuse a workload once the machine reports its actual capacity. An unsupported service such as `identity()` takes no machine, memory or port.

## [07]-[LOSS]

SSH failure alone leaves server existence unknown. Look up the recorded ID in the [supplier account](providers.md#03-ownership), especially at Hostinger. On AWS, Azure and Google Cloud, look for a surviving boot disk that may hold Docker volumes. After a reinstall, confirm the new SSH key and set `connection.host` to reconnect. Recover erased storage before starting workloads.

### [07.1]-[REPLACEMENT]

Use `zirbana apply production --recover-machine machine:web` for a missing server the environment owns and can order again. This requires a whole-environment apply. Omit individual apps and saved plans.

Resolve [unfinished orders](providers.md#04-lost_replies) for the machine first. The engine confirms absence at the supplier before ordering under the same name. It keeps records of disk-backed volumes for reattachment. A machine with no lost local data needs no backup destination or restore.

For lost machine-local data, the engine reserves the latest archive of each affected database, bucket and named volume before ordering. A service using a named volume needs archives of its data. Lost data without a declared writable source or retained archive blocks replacement. The engine defers changes to dependent workloads until recovery.

Keep independent writers off the replacement. Review `zirbana backup restore production` and [restore the selected archives](backup-and-movement.md#05-recovery) before reopening writes. Once the selections clear, an unqualified restore again targets all covered databases.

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

Run `zirbana apply production`. Even if Docker lost its mounts, the engine looks up the current volume name and its [aliases](definition.md#021-aliases) in the disk's `.volumes` catalog for this project. The provider, location, account, disk identity and filesystem UUID must match the catalog. A missing or replaced directory blocks reuse. To move data to another disk, use a [volume transfer](backup-and-movement.md#06-moves).

When both deployment state and the catalog lack a record, `apply` looks for a surviving Docker volume from this project under the current name or an alias. Recovery stops if more than one volume matches or ownership conflicts. If an unclaimed volume directory remains on disk, recover its catalog entry or original Docker mount before creating another volume. If deployment state still records the directory, restore its catalog entry.

Keep each service's address, engine and any surviving container in place. For a self-hosted service, `apply` can recover server access from the volume's access file or, when the file is absent, a matching container that mounts the volume. Follow [database recovery](backup-and-movement.md#051-databases) to reconnect clients.

## [08]-[RETIREMENT]

Ordered or adopted servers stay billable after their declarations leave. To retire the current server, replace its declaration with `retireMachine` using its original name, provider, credential prefix, location and native ID. Here `former` identifies the machine to retire. Only `web-2` joins the environment.

```ts
import { environment, machine, retireMachine } from 'zirbana';
import { digitalocean } from 'zirbana/digitalocean';

const size = { region: 'fra1', size: 's-1vcpu-1gb' };
const former = machine('web', digitalocean.droplet(size));
const web = machine('web-2', digitalocean.droplet({ ...size, launch: { image: 'debian-13-x64' } }), { connection: { user: 'deploy' } });

export const production = environment('production', web, retireMachine(former, digitalocean.droplet(size), '481516234', { storage: 'delete' }));
```

Move retained data and apply the new placement first. Review `zirbana destroy production` for the server and the disks it will erase or leave. Add `--apply` to retire it.

- `retireMachine` keeps the boot disk by default. DigitalOcean, Hostinger, Incus and ephemeral boot disks require `storage: 'delete'`
- Other attached disks stay. Local storage disappears with its host
- EC2 Spot and instance-store servers, and Azure servers with an ephemeral boot disk, use the supplier's direct removal operation
- End an EC2 fleet or Auto Scaling group before retiring a member to prevent an automatic replacement
- Active workloads or routes block retirement. `storage: 'delete'` also refuses any retained volume on the server
- Hostinger servers lose their renewal, and run with their disk until the paid term ends. The environment forgets them at once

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
3. Remove the engine and cleanup timer unless another environment's units or expiring containers need them
4. Remove Docker only if the engine installed it and no container, volume or unit remains

Declared or protected workloads, active routes and retained [volumes](#051-volumes) can prevent cleanup. Docker stays with its volumes. Files and packages from upkeep, daemon data in `/var/lib/zirbana` and unrelated images under `/var/lib/docker` or `/var/lib/containerd` stay. Repeat `destroy` after a failure to remove what remains.

If a declared machine fails to answer, cleanup waits because different names may reach the same server. A shared Docker engine ID identifies a server already in use under another name. With the same SSH address and port and no retained data, a complete `apply` can forget the former name directly.

`--delete machine:web` forgets a former SSH machine without connecting to it. This also forgets storage records for its process replicas and containers. Service data and named volumes need separate selections. Any files still on the server remain there.

Machines under `existing` and those never recorded by a complete `apply` get no automatic host cleanup. To stop their workloads, keep them declared and use [`destroy production --workloads --apply`](releases.md#07-removal). This stops workloads throughout the environment.

## [10]-[NOT_BUILT]

- Keep process images, routes and connections portable to team-operated K3s. Keep host daemons native for access to machine facilities
- Disable bundled ingress and registry services where the environment already provides them to avoid competing owners
- Start with a namespace on an existing cluster so teams can see which resources and scheduling guarantees the engine controls
- Prepare capacity before draining machines and retain declared disks on scale-down so replacing compute preserves data
- Stop former writers before regional promotion to prevent conflicting writes. Require explicit loss acceptance for an unreachable region
