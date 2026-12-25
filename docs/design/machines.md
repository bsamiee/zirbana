# [MACHINES]

Machines are Linux servers that the engine reaches over SSH. You name a server you own, or `apply` orders one from a supplier. Both can run apps, services, containers and daemons.

[Providers](providers.md) covers accounts, credentials and lost replies. [Networks](networks.md) covers subnets and firewalls. Use the [compute package](../../crates/cloud/compute/README.md) to manage servers without a Zirbana project.

## [01]-[DECLARATION]

Name a server you own with `machine('web', ssh({ host: '203.0.113.7', user: 'deploy' }))`. Its login needs `sudo` without a password. Builders below can order a server, once you state the option in the second column. Without it, `plan` prints the price of the size and `apply` creates nothing.

| [INDEX] | [BUILDER]              | [ORDERS_WITH] | [ALSO_NEEDS]                                           | [LOGIN_USER]           | [BOOT_DISK] |
| :-----: | :--------------------- | :------------ | :----------------------------------------------------- | :--------------------- | :---------- |
|  [01]   | `aws.ec2`              | `ami`         | `subnet`, or a `vpc` of the environment                | Any, stated            | Can stay    |
|  [02]   | `azure.virtualMachine` | `image`       | `resourceGroup`, with `networkInterface` or a `vpc`    | Any but `root`, stated | Can stay    |
|  [03]   | `google.compute`       | `image`       | `network`, `subnetwork`, or a `vpc` of the environment | Any but `root`, stated | Can stay    |
|  [04]   | `digitalocean.droplet` | `image`       | `region`                                               | Any but `root`, stated | Deleted     |
|  [05]   | `hostinger.vps`        | `order`       | `dataCenter`                                           | `root`                 | Deleted     |
|  [06]   | `incus.machine`        | `image`       | Nothing                                                | Any, or `root`         | Deleted     |

New Droplets start `root` with an expired password, so state another login. Hostinger puts your key on `root`. Another login there needs a `postInstallScript` in the order that creates it.

`[BOOT_DISK]` says what becomes of the boot disk when the server is retired. New servers get the disk size of their image or plan, as the definition has no option for it.

State a server that already exists by its native ID, as [`existing` or `adopt`](definition.md#03-existing_objects), in place of the launch option. With `existing`, the engine never resizes, starts or deletes the server. It still installs Docker there and runs workloads.

- Private keys come from `ZIRBANA_MACHINE_WEB_KEY` for `machine:web`, in upper case and with `_` for `-`. New servers get the public half
- `connection.identity` selects an SSH agent or adds a user certificate, and `connection.jump` names another machine to connect through
- New servers listen for SSH on `connection.port` alone from their first boot. Hostinger needs a `postInstallScript` that sets it
- To change the port of a server that exists, change it there first, and then in the definition
- `connection.host` pins the host key. Otherwise the first key a server presents is recorded, after a look in `known_hosts` for a server you own
- An `@cert-authority` line in `known_hosts` does not protect the first connection. State the authority in `connection.host`
- Servers that later present another key are refused until `connection.host` states the new one

## [02]-[ORDER]

`plan` reads the supplier's catalog. It prints the hardware, locations, prices, remaining quota and free reservations of each size. On AWS, Azure and Google Cloud, the boot disk, public address and traffic are billed beside that price.

Changes show `cost: unknown` when the catalog lists more than one price for a size, such as each prepaid term of Hostinger, or none, as for some sizes of Azure and Google Cloud. `apply` orders them all the same. Disks, addresses, snapshots, images and NAT gateways always show it. One unknown price makes the total unknown.

Orders wait when the catalog, a quota or the reservations could not be read, or when no location offers the size. `plan` gives the reason, and what needs the machine waits with it. Nothing is ordered beyond the remaining quota.

For each new machine, `apply` does this:
1. Save the order under its own ID, send it, and wait up to 15 minutes until the server runs
2. Log in as soon as the server accepts the key, wait for cloud-init, record the host key and install [what the host needs](#03-host_changes)
3. Compare the real processors, memory, GPUs and disk with what was placed there. Servers smaller than their offer are refused
4. Start services, then processes

While a supplier still works on a server, `apply` waits for it within these limits. Steps 2 and 3 have 15 minutes together. When a step fails or runs out of time, the server stays, and it costs money. Your next `apply` continues with it and orders no second one, as it does after a [lost reply](providers.md#04-lost_replies).

- Hostinger can hold an order until you pay it, or until you finish a failed setup in hPanel. `apply` ends with a message that says which
- Do that there, then run `apply` again. It buys no second server
- Hostinger orders that are refunded or cancelled bring nothing, and the next `apply` buys again
- When a supplier reports that a new server failed, delete that server there. Until then, `apply` orders no other
- New EC2 servers have an encrypted boot disk and require version 2 of the instance metadata service
- New EC2 servers get a public address, unless you state `publicIp: false` or a `private` connection
- Google Cloud organizations that enforce OS Login refuse the server, as the engine logs in with a key in its metadata
- Google Cloud stops servers with GPUs, bare metal and H4D for host maintenance, and moves others while they run

## [03]-[HOST_CHANGES]

On a server you own, as on an ordered one, the engine changes this:

| [INDEX] | [CHANGE]                                                  | [WHEN]                                                    |
| :-----: | :-------------------------------------------------------- | :-------------------------------------------------------- |
|  [01]   | Docker Engine, installed and enabled as a service         | Docker is missing, stopped or too old for the engine      |
|  [02]   | Login user in the group `docker`                          | That user cannot reach Docker                             |
|  [03]   | Containers, networks, images and volumes in Docker        | Always                                                    |
|  [04]   | `/usr/local/sbin/zirbana`, `/var/lib/zirbana` and a timer | Message relay, backups, probed daemon, expiring container |
|  [05]   | Units in systemd                                          | Daemons, message relay, backup schedule                   |
|  [06]   | One file in `/etc/sysctl.d` that enables forwarding       | Machine forwards a static route                           |

Docker keeps its release when it answers. It has to reach `quay.io` for the helper of HTTP and TCP checks and of draining, beside the registries of your images. Older installations that keep images in a graph driver are refused, with the setting to change.

No command removes Docker or the engine from a host. Once no daemon, relay or backup runs there, delete both folders of the fourth row. Its timer runs every 15 minutes and then removes itself.

Before you take a server you own out of the definition, move its workloads with [`place`](processes.md) and apply. That removes their containers. Otherwise they keep running.

## [04]-[CHANGES]

| [INDEX] | [CHANGE]                                       | [EFFECT]                                |
| :-----: | :--------------------------------------------- | :-------------------------------------- |
|  [01]   | Size, or `cpus` and `memoryBytes` on Incus     | Server stops, changes size and starts   |
|  [02]   | `plan` on Hostinger                            | Refused. Hostinger sells it as an order |
|  [03]   | Image, network or another launch option        | Refused. Declare another machine        |
|  [04]   | Account, region or zone, also one stated later | Refused until that server is retired    |
|  [05]   | Server stopped or suspended by somebody        | Started, unless it is `existing`        |

While its size changes, everything on the machine is down. Guests get about 7 minutes to shut down and are then switched off. When the supplier refuses the new size, for lack of capacity for example, the server starts again at the old one. After an interruption, the next `apply` finishes the change. Disks keep their size and data, but local SSDs of AWS and Google Cloud are erased by every stop.

To replace a server, declare a new machine beside it, move the workloads and [retire](#08-retirement) the old one. Databases, buckets and key-value stores cannot move. Their data is in a Docker volume on the boot disk, and `plan` refuses to run them on another machine.

## [05]-[DISKS_AND_ADDRESSES]

`disk`, `diskSnapshot`, `machineImage` and `reservedAddress` declare objects that outlive a server. Hostinger offers none of them, and Incus offers no addresses. IPv6 addresses can be reserved on Azure and DigitalOcean.

Disks arrive in the server as raw block devices. Zirbana does not format or mount them, and no service stores its data there.

- Larger sizes grow the disk at its supplier. Grow its partition and filesystem yourself. Smaller sizes are refused
- Disks leave a server only while it is stopped. Stop it at its supplier first, as the engine does not take it down for you
- `machineImage` copies the boot disk of a stopped server. Stop it first, and `apply` starts it after the copy
- On Azure, `machineImage` needs a server that you generalized, which never starts again, and refuses one with Trusted Launch
- Azure chooses Trusted Launch for new servers where image and size allow it, and the definition has no option against it
- Reserved addresses replace the public address a server was launched with. AWS, Azure and Google Cloud give that one up, and connections to it end
- Google Cloud and Azure refuse a server that holds another reserved address. Take that one off first
- AWS and DigitalOcean move an address in one step. Azure and Google Cloud release it first, and it answers nowhere for that moment
- When public traffic enters at the address, it moves last, after apps, services and routes run on the new machine

## [06]-[PLACEMENT]

`plan` chooses a machine for each workload and prints what ruled the others out. `place` limits the choice. These rules apply in order:
1. Machine runs the platform of the image, reaches what the workload calls, and holds the service's data if there is any
2. Processors, memory, GPUs, disk, public ports and quota suffice for everything on it
3. Copies that run stay where they are
4. Copies spread over zones or regions, then over machines
5. Cheapest machines win. Unknown prices or mixed currencies turn this rule off

Machines that do not exist yet count with the hardware of their offer. Of a process, one set of copies counts, although old and new ones run side by side in a release, so leave memory free for the second set. When an amount could not be read, workloads that state a limit for it are refused.

Processes and daemons reserve the memory they state, and each service a fixed amount. Shortages name every workload with what it takes. Services that already run give way to the workloads beside them, except caches and key-value stores. PostgreSQL servers then [share what is left](postgresql.md).

`gpus` asks for whole GPUs. Machines that turn out to be the same host are refused. Use the [placement package](../../crates/infrastructure/placement/README.md) for what a change includes.

## [07]-[LOSS]

When a supplier no longer holds a server, `plan` says that it does not exist. Credentials of another account give the same answer, so check them first. No single command replaces the server:
1. State [`retireMachine`](#08-retirement) in place of the machine and run `destroy production --apply`, which forgets the server
2. Declare the machine again under the same name, without the apps and instances that had data on it, and apply
3. Run `destroy production --delete app:shop/database:db --apply` for each database, bucket and key-value store that is lost
4. Declare the apps and instances again and apply. Their databases are empty

When it was the only machine, leave out routes, daemons, instances and `place` rules in the first step as well, as `destroy` refuses them without a machine.

Services never start empty by accident. While state records a volume that the machine does not have, the service is refused and the error names the volume.

After you reinstall a server you own, it presents a new host key. State it in `connection.host` and start at step 2. [Recovery](backup-and-movement.md#05-recovery) shows how to load an archive. On AWS, Azure and Google Cloud, look for the boot disk first, as it can outlive its server with every volume on it.

## [08]-[RETIREMENT]

Taking an ordered server out of the definition neither stops nor deletes it, and it keeps costing money. State `retireMachine` with its account, location and the native ID that `plan` prints.

```ts
import { environment, machine, retireMachine } from 'zirbana';
import { digitalocean } from 'zirbana/digitalocean';

const size = { region: 'fra1', size: 's-1vcpu-1gb' };
const former = machine('web', digitalocean.droplet(size));
const web = machine('web-2', digitalocean.droplet({ ...size, image: 'debian-13-x64' }), { connection: { user: 'deploy' } });

export const production = environment('production', web, retireMachine(former, digitalocean.droplet(size), '481516234', { storage: 'delete' }));
```

Run `apply` first, which moves the apps. `destroy production` then shows the removal, and `destroy production --apply` runs it.

- `storage` is `retain` unless you state `delete`. Servers that cannot keep their boot disk refuse `retain`: DigitalOcean, Incus, and ephemeral ones of EC2 and Azure
- `destroy` names each disk that goes with the server
- Azure servers with an ephemeral boot disk, and EC2 servers on instance store or Spot, are deleted as they run. Their provider cannot stop them
- With `delete`, detach declared disks first. It is refused while a service has data on the server
- Retirement is refused while an app still runs on the server
- Hostinger servers cannot be retired. Turn off their renewal at Hostinger. They run until their term ends

After `destroy`, suppliers still bill these objects:

| [INDEX] | [OBJECT]                               | [TO_END_IT]                                                          |
| :-----: | :------------------------------------- | :------------------------------------------------------------------- |
|  [01]   | Ordered server without `retireMachine` | Retire it. `destroy` names it until then, and `plan` does not        |
|  [02]   | Boot disk kept by `retain`             | Delete it at the supplier, as state holds no record of it            |
|  [03]   | Disk, snapshot or image                | Name it, as in `--delete disk:data`                                  |
|  [04]   | Snapshots behind a deleted EC2 image   | Delete them at AWS                                                   |
|  [05]   | Address on a server that stays         | State `detached: true` and apply, then take it out and run `destroy` |
|  [06]   | Adopted object                         | Name it with `--delete`                                              |

In the supplier's console, find what the engine ordered by its [mark](providers.md#03-ownership).

## [09]-[NOT_BUILT]

`scheduling: 'cluster'` is refused. Autoscaling and failover between regions do not exist. Whoever builds them follows these decisions:
- K3s runs without its own ingress and registry, as routes and images must work the same on Docker and on a cluster
- Daemons stay units of a declared machine and never become pods, as they need its host
- One owner decides the number of copies, as a release must not reset what an autoscaler chose
- Shrinking a group of machines moves workloads first and never deletes a disk
- Failover stops writers in the old region first. When that region cannot be reached, an operator accepts the stated loss
