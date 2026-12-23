# [MACHINES]

Computers an environment owns or rents, from first boot to deletion, and how workloads are placed on them.

## [01]-[DEFINITION]

```ts
const edge = ssh('edge', { host: '203.0.113.7', user: 'deploy', country: 'DE' });
const inner = ssh('inner', { host: '10.0.0.4', connection: { jump: edge, identity: sshAgent() } });
const worker = aws.ec2('worker', { size: 'm8g.large', region: 'eu-central-1', disk: '80GiB' });
const trainer = google.instance('trainer', { size: 'a2-highgpu-1g', region: 'europe-west4' });
const old = digitalocean.droplet('old', adopt('3164444'));

environment('production', {
    machines: [edge, worker, trainer, old],
    services: { postgres: selfHosted.postgres({ on: worker }) },
    overrides: [
        override(api, { processes: { web: { on: [edge, worker], replicas: 3 }, embed: { on: trainer, gpus: 1 } } }),
    ],
});
```

| [INDEX] | [FIELD]          | [HOLDS]                                                                  | [DEFAULT]                       |
| :-----: | :--------------- | :----------------------------------------------------------------------- | :------------------------------ |
|  [01]   | `size`           | Provider's own size name                                                 | Required on a rented machine    |
|  [02]   | `region`, `zone` | Provider location                                                        | Account region, first zone      |
|  [03]   | `disk`, `image`  | Data volume, boot image                                                  | Size's own disk, Debian 13      |
|  [04]   | `address`        | `reserved` keeps a public address through replacement, `none` removes it | Provider's public address       |
|  [05]   | `user`, `port`   | SSH login with passwordless `sudo`                                       | `root`, 22                      |
|  [06]   | `connection`     | How SSH opens                                                            | Each option's own               |
|  [07]   | `country`        | ISO 3166-1 alpha-2 code of an owned machine                              | None, refused under `residency` |

| [INDEX] | [CONNECTION]              | [HOLDS]                                                      | [DEFAULT]                    |
| :-----: | :------------------------ | :----------------------------------------------------------- | :--------------------------- |
|  [01]   | `identity`                | `sshAgent({ key, socket })` or `sshCertificate(text)`        | Key of the secret store      |
|  [02]   | `host`                    | `hostKey`, or `hostAuthority` signing the machine's host key | Learned on the first `apply` |
|  [03]   | `jump`                    | Machine of the environment to connect through                | Direct                       |
|  [04]   | `timeout`                 | Longest wait for one connection to open and log in           | 30 seconds                   |
|  [05]   | `keepalive`, `unanswered` | Silence before a question, unanswered questions to its end   | 15 seconds, 3                |
|  [06]   | `sessions`                | Commands and streams open at once                            | Unlimited                    |
|  [07]   | `algorithms`              | Names by kind, most preferred first                          | Engine's own                 |

- Machines logged in to through an agent need no private key, and an agent holding more than one identity needs its public key stated
- Machines behind one jump machine share its connection, and a jump machine can have its own

## [02]-[SUPPLIERS]

| [INDEX] | [MACHINE]              | [FIRST_BOOT]                      | [LOGIN]                  | [BILLED_WHEN_STOPPED]  |
| :-----: | :--------------------- | :-------------------------------- | :----------------------- | :--------------------- |
|  [01]   | `ssh`                  | None                              | Stated user              | Outside                |
|  [02]   | `incus.instance`       | `user-data` by cloud-init         | `root`                   | Outside                |
|  [03]   | `aws.ec2`              | `UserData` by cloud-init, 16 KB   | `root` by cloud-config   | Disks, addresses       |
|  [04]   | `google.instance`      | Guest agent metadata              | OS Login user            | Disks, addresses       |
|  [05]   | `azure.virtualMachine` | `customData` by cloud-init, 64 KB | Named user, never `root` | Disks once deallocated |
|  [06]   | `digitalocean.droplet` | `user_data` by cloud-init, 64 KiB | `root`                   | Full price             |
|  [07]   | `hostinger.vps`        | Stored post-install script        | `root`                   | Prepaid term           |

OVHcloud, Scaleway, Vultr and Linode machines take the same fields through their own modules.

## [03]-[FIRST_BOOT]

1. Engine generates an Ed25519 access key and an Ed25519 host key, and seals both into the machine's record
2. First-boot data installs both keys and `sudo`. Google Cloud publishes its own host key as guest attribute `hostkeys/ssh-ed25519`
3. Provider reports a running machine, SSH answers with the recorded host key, then `cloud-init status --wait` ends
4. Each milestone is recorded apart, and an interrupted `apply` resumes at the first one missing

- First-boot data is create-only on every provider. Later keys and settings are managed files
- Host keys compare by key data, without a `.pub` file's comment. Changed keys are refused by machine name
- One SSH connection per machine serves commands, files, image transfer and Docker, through `docker system dial-stdio` on a channel per request

## [04]-[PREPARATION]

| [INDEX] | [STEP]          | [DOES]                                                                                      |
| :-----: | :-------------- | :------------------------------------------------------------------------------------------ |
|  [01]   | Docker Engine   | Installs the release's pinned version. Engines found in place keep their settings           |
|  [02]   | Socket access   | Writes a `docker.socket` drop-in with `SocketUser`, since a new group reaches no open login |
|  [03]   | Machine agent   | Copies a static engine under its version, else downloads the release, for systemd           |
|  [04]   | Private network | Joins the environment's network                                                             |
|  [05]   | Updates         | Applies security updates, and reboots inside `maintenance` after moving replicas away       |

Every file and unit written enters a register on its machine, and a dropped step deletes what it wrote. Changes that can cut SSH (firewall, network, exit route) start a systemd timer that restores the previous files. Opening a new connection cancels the timer, which fires at boot too.

## [05]-[DISKS_AND_ADDRESSES]

- Data disks and reserved addresses are resources of the environment. Deleting a machine detaches them
- Disks are XFS with project quotas. Each stateful service has a folder with a limit, and a full service refuses its own writes alone
- Machines with no data disk hold the same filesystem in a preallocated file on their root disk
- Growth calls the provider's online resize, waits for its end, rescans its device and runs `xfs_growfs`
- EBS accepts 4 modifications per volume in 24 hours, and each growth takes one large step
- Volumes attach within one zone, or within one region on DigitalOcean. Replacements keep the recorded location

## [06]-[GPUS]

- `gpus` counts whole devices. Placement reserves device indexes and passes them as CDI names (`nvidia.com/gpu=0`)
- Preparation installs NVIDIA's driver and container toolkit, then runs `nvidia-ctk cdi generate` after every driver change
- `gpus: { count: 1, share: 4 }` divides time on a device, `gpus: { partition: '1g.10gb' }` takes a MIG slice
- Owned machines report count, model and memory through `nvidia-smi --query-gpu`
- Macs run no NVIDIA container. `up` runs a process with `gpus` on the host, or refuses a container by name

## [07]-[PLACEMENT]

1. Filter machines by `on`, architecture, free memory, CPUs, devices, disk and the location of existing data
2. Rank by copies of the same process, spreading over locations before machines
3. Record each choice. Later plans keep it unless its machine leaves or `on` changes

- Capacity is the host's own report less what preparation uses, and memory without a limit is printed as unbounded
- Providers' quota, stock and price are separate reads, and each names its source in the plan
- Refusals name the workload, each amount it needs and what each machine lacks
- Stateful services stay on the machine holding their volume, and copies of one service never share a machine

## [08]-[CHANGES]

| [INDEX] | [EVENT]                   | [ENGINE]                                                                                     |
| :-----: | :------------------------ | :------------------------------------------------------------------------------------------- |
|  [01]   | Machine added             | Checks offer and quota, orders once, prepares, then places new copies                        |
|  [02]   | `size` changed            | Resizes in place where the provider can. Plans show the restart                              |
|  [03]   | `image` or `zone` changed | Prepares a second machine, moves services in `maintenance`, then deletes the first           |
|  [04]   | Name held unique          | Deletes the old machine first on Compute Engine, Azure and Incus, or takes a new native name |
|  [05]   | Machine lost              | Moves stateless copies to machines with room. Stateful ones follow their service's recovery  |
|  [06]   | Machine removed           | Drains routes, moves copies, deletes the machine, keeps disks and addresses                  |
|  [07]   | Prepaid machine removed   | Cancels renewal and prints the term's end                                                    |
|  [08]   | `ssh` machine removed     | Removes what its register lists and leaves the host running                                  |
