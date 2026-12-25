# [MACHINES]

Machines are Linux servers that the engine reaches over SSH. You name a server you own, or `apply` orders one from a [supplier](providers.md#02-support). The [compute package](../../crates/cloud/compute/README.md) manages servers without a Zirbana project.

## [01]-[DECLARATION]

Name a server you own with `machine('web', ssh({ host: '203.0.113.7', user: 'deploy' }))`. Its login needs `sudo` without a password. When a host name has more than one address, the engine tries the next after 250 ms and keeps the first that connects.

Builders such as `digitalocean.droplet` order a server once you state what it starts with, as in `launch: { image: 'debian-13-x64' }`. AWS takes `launch.ami`, and Hostinger `order`. Without that option, `plan` prints the price of the size and `apply` creates nothing. New servers accept the key you supply for the [machine](../../cli/README.md#02-options). Their boot disk has the size of the image or plan, and the definition has no option for it.

State a server that already exists by its native ID, as [`existing` or `adopt`](definition.md#03-existing_objects). With `existing`, the engine never resizes, starts or deletes the server. It still installs Docker there and runs workloads.

When you state another port than 22 in `connection.port`, a new server listens for SSH on that port alone from its first boot. In a network you made yourself, open the port too: the `default` network of Google Cloud lets in 22 alone. To change the port or the login after the order, change it on the server first. On Hostinger, any port but 22 and any login but `root` needs a `postInstallScript` that sets it.

`connection.host` pins the host key. Without it, the first key a server presents is recorded and trusted from then on. For a server you own, a key or an `@cert-authority` line in `known_hosts` decides that first connection.

Every connection reads `known_hosts` again and refuses the keys of its `@revoked` lines, also one that `connection.host` states. Once the recorded key is revoked, only another key or an `@cert-authority` line for this host replaces it, and `apply` records the key it presents. Without that line, the engine refuses each new key. While the recorded key is not revoked, other keys in `known_hosts` change nothing, as a new key can mean that the server was [reinstalled](#07-loss).

## [02]-[ORDER]

On AWS, Azure and Google Cloud, the boot disk, public address and traffic are billed beside the price that `plan` prints. Changes show `cost: unknown` when the catalog lists more than one price for a size, such as each prepaid term of Hostinger, or none. `apply` orders them all the same. Addresses, snapshots, images and NAT gateways always show it, and so do [disks](#05-disks_and_addresses) whose price is more than one rate.

`apply` waits up to 15 minutes until a new server runs, and up to 15 more until it accepts the key, finishes cloud-init and has Docker. When a step fails or runs out of time, the server stays, and it costs money. Your next `apply` continues with it and orders no second one, as it does after a [lost reply](providers.md#04-lost_replies).

Orders wait while the catalog does not answer or no location offers the size. Hostinger can also hold one until you pay it, or until you finish a failed setup in hPanel. Do that, then run `apply` again. Hostinger orders that are refunded or cancelled bring nothing, and the next `apply` buys again.

### [02.1]-[QUOTAS]

New servers, disks, snapshots and addresses count together against the quotas of their account. When they pass one, `plan` names it and `apply` orders nothing.

- Free slots of a matching reservation at AWS or Google Cloud are used up first. At AWS, it has to be open to every matching server
- AWS servers without a zone count the free slots of their whole region, and AWS can still place them where none is free
- Boot disks and public addresses of new servers, growing disks, IOPS, throughput and images are not compared with a quota
- Quotas and reservations that a supplier does not report appear as a note, and it can still refuse the order

### [02.2]-[OS_LOGIN]

Google Cloud projects with `enable-oslogin` in their metadata, which organizations can enforce, admit no key from the metadata of a server. There, `apply` adds the key to the OS Login profile of the account it signs in with. The engine logs in as the user of that profile, in place of `connection.user`.

- Grant that account `roles/compute.osAdminLogin`, and enable the OS Login API
- External accounts have to impersonate a service account, or the order is refused
- When a project enables it later, add the key with `gcloud compute os-login ssh-keys add`, or its running servers refuse the engine
- Retired servers leave the key, as others can use it. Remove it with `gcloud compute os-login ssh-keys remove`

## [03]-[HOST_CHANGES]

On every server, also one you own, the engine changes this beside the containers, networks, images and volumes in Docker:

| [INDEX] | [CHANGE]                                                  | [WHEN]                                               |
| :-----: | :-------------------------------------------------------- | :--------------------------------------------------- |
|  [01]   | Docker Engine, installed and enabled as a service         | Docker is missing, stopped or too old for the engine |
|  [02]   | Login user in the group `docker`                          | That user cannot reach Docker                        |
|  [03]   | Units in systemd                                          | Daemon, message relay, backup schedule               |
|  [04]   | `/usr/local/sbin/zirbana`, `/var/lib/zirbana` and a timer | Daemon, message relay, backups, expiring container   |
|  [05]   | One file in `/etc/sysctl.d` that enables forwarding       | Machine forwards a static route                      |
|  [06]   | `insecure-registries` in `/etc/docker/daemon.json`        | Registry stated as `http`                            |
|  [07]   | `/etc/docker/certs.d/<host>/ca.crt`                       | Registry stated with an `authority`                  |

Docker has to reach `quay.io` for the helper of HTTP and TCP checks and of draining, beside the registries of your images.

`destroy` undoes the first, third and fourth row on a server you own once it [left the definition](#09-servers_you_keep). On an ordered server they go with it. Its login stays in the group `docker`.

## [04]-[CHANGES]

Another size, or other `cpus` and `memory` on Incus, stops the server, changes it and starts it again. Everything on the machine is down meanwhile. Guests get about 7 minutes to shut down and are then switched off. If the supplier refuses the new size, for lack of capacity for example, the server starts again at the old one. Disks keep their size and data, but local SSDs of AWS and Google Cloud are erased by every stop. One `apply` can stop all machines it resizes at the same time, so change one after another.

Nothing else about an ordered server can change, such as its image, network, account or region, or the plan at Hostinger. Declare a new machine beside it, move the workloads with [`place`](../SHAPE.md#012-environments) and [retire](#08-retirement) the old one. Databases, buckets and key-value stores [cannot move](backup-and-movement.md#06-moves), as their data is in a Docker volume on the boot disk.

If somebody stops or suspends a server at its supplier, the next `apply` starts it, unless it is `existing`.

## [05]-[DISKS_AND_ADDRESSES]

`disk`, `diskSnapshot`, `machineImage` and `reservedAddress` declare objects that outlive a server.

Disks arrive in the server as raw block devices. Zirbana does not format or mount them, and no service stores its data there. After a disk grew, extend its partition and filesystem yourself.

- On AWS, Azure and Google Cloud, `kind: { name: 'io2', iops: 4000 }` states the type of a disk. Some types also take `throughput`
- Without `kind`, disks are `gp3` at AWS, `Standard_LRS` at Azure and `pd-standard` at Google Cloud
- Ordered disks keep their type, and `plan` refuses another
- `plan` prints the monthly or hourly price of the whole disk, without what use adds, such as operations on `Standard_LRS`
- Disks with `iops` or `throughput`, Hyperdisk, `pd-extreme` and `UltraSSD_LRS` show `cost: unknown`, and so do disks on Incus
- Disks leave a server only while it is stopped. Stop it at its supplier first, and `apply` starts it after the disk has left
- When servers exchange disks, move one disk with each `apply`
- `machineImage` copies the boot disk of a stopped server. Stop it first, and `apply` starts it after the copy
- At AWS, an image that `destroy` deletes takes its snapshots along, except one that another image uses
- On Azure, `machineImage` needs a server that you generalized, which never starts again, and was ordered with `security: 'standard'`
- Azure chooses Trusted Launch for new servers where image and size allow it, unless `launch.security` states `'standard'` or `'trusted-launch'`
- Trusted Launch turns on Secure Boot and a virtual TPM, so unsigned drivers such as CUDA need `'standard'`. An ordered server keeps its choice
- Regional disks and global addresses of Google Cloud have their resource path as ID, such as `projects/shop/regions/europe-west1/disks/data`
- Regional disks and global addresses of Google Cloud have their resource path as ID, such as `projects/shop/regions/europe-west1/disks/data`
- Regional disks work like others. Global addresses are adopted and removed alone, as they belong to a load balancer and no server takes one
- Reserved addresses replace the public address a server was launched with. AWS, Azure and Google Cloud give that one up, and connections to it end
- AWS and DigitalOcean move an address in one step. Azure and Google Cloud release it first, and it answers nowhere for that moment
- When public traffic enters at the address, it moves last, after apps, services and routes run on the new machine

## [06]-[PLACEMENT]

`plan` chooses a machine for each workload and prints what ruled the others out. `place` limits the choice. These rules apply in order:
1. Machine runs the platform of the image, reaches what the workload calls, and holds the service's data if there is any
2. Processors, memory, GPUs, disk and ports suffice for everything on it, beside what others hold, and [quotas](#021-quotas) for what is ordered
3. Copies that run stay where they are
4. Copies spread over zones or regions, then over machines
5. Cheapest machines win. Unknown prices or mixed currencies turn this rule off

Processes and daemons reserve the memory and processors they state, and each service a fixed amount of memory. `place(api, { memory: '2GiB', cpus: 1.5 })` gives a process another size in one environment. PostgreSQL servers [share what is left](postgresql.md#041-memory). What states no memory reserves none, and containers never do. Old and new copies of a process run side by side in a release and count once, so leave memory free for the second set.

Other projects, programs and the system of a server hold ports and memory too, which `plan` reads over SSH:
- Ports count as taken while anybody else listens there. Processes without a route need theirs at `127.0.0.1`
- Ingress needs 80 at every address, and 443 with `acme(...)`. Port 8081 of private routes is not compared, so `apply` can still find it taken
- Memory in use counts, without that of this project's containers and units. Containers with a limit count with all of it
- Neither stops what runs. Where a release no longer fits, `plan` names the machine with the port or the missing memory
- Without Docker or an answer, nothing counts as held, and `plan` says that it is unknown
- Orders are planned with the memory in the catalog. Leave some for the system, or `apply` refuses the workloads once the server runs

Servers that no deployment can run, such as the one behind `identity()`, take no machine, memory or port. `plan` prints that beside their name.

## [07]-[LOSS]

When a supplier no longer holds a server, `plan` says that it does not exist. Credentials of another account give the same answer, so check them first. On AWS, Azure and Google Cloud, look for the boot disk too, as it can outlive its server with every volume on it. To replace the server:
1. Declare the new machine under another name. State [`retireMachine`](#08-retirement) for a lost server that `apply` had ordered
2. Run `destroy production --apply` with `--delete app:shop/database:db` for each lost database, bucket and key-value store, which forgets them
3. Run `apply`. The apps start on the new machine, and their databases are empty until you [load an archive](backup-and-movement.md#05-recovery)

Take a server you own out of the definition and add `--delete machine:web` to the second step. `destroy` then forgets the server and its named data without a connection, so a volume stays there if the machine still exists. The volumes that app copies and declared containers kept on that server are forgotten with it.

Data under `protect: true` is kept. Once its machine left the definition, set `protect` to `false` on the declaration of the data or of its `instance`, and `destroy --delete` forgets it without an `apply` in between. While the machine is declared and only its volume is gone, apply `protect: false`. This `apply` lifts the protection, although it cannot start the service.

When the state is lost and the server still stands, take the server back [with its mark](definition.md#032-lost_state). The engine then refuses to start a service on a volume that needs a password from the lost state, and the volume stays as it is. Boot disks take the new mark together with the server, as do network card and address on Azure.

After you reinstall a server you own, it presents a new host key, and its volumes are gone. Give it another name in the definition and follow the same steps.

## [08]-[RETIREMENT]

Taking an ordered server out of the definition neither stops nor deletes it, and it keeps costing money. `destroy` names it from then on, and `plan` does not. State `retireMachine` with its account, location and the native ID that `plan` printed.

```ts
import { environment, machine, retireMachine } from 'zirbana';
import { digitalocean } from 'zirbana/digitalocean';

const size = { region: 'fra1', size: 's-1vcpu-1gb' };
const former = machine('web', digitalocean.droplet(size));
const web = machine('web-2', digitalocean.droplet({ ...size, launch: { image: 'debian-13-x64' } }), { connection: { user: 'deploy' } });

export const production = environment('production', web, retireMachine(former, digitalocean.droplet(size), '481516234', { storage: 'delete' }));
```

Run `apply` first, which moves the apps. `destroy production` then shows the removal, and `destroy production --apply` runs it.

- Boot disks stay unless you state `storage: 'delete'`. DigitalOcean, Hostinger, Incus and ephemeral boot disks need it, as none of them is kept
- Other disks stay, except those local to the host. `destroy` names the disks it erases and the ones it leaves
- EC2 servers on Spot or instance store, and Azure servers with an ephemeral boot disk, are deleted without a stop
- Their supplier refuses that stop for most of them. It asks the guest to shut down before it deletes the server
- End an EC2 fleet or Auto Scaling group before you retire a server of it. Otherwise it orders another one
- Retirement is refused while an app, container, daemon or the proxy runs on the server, and with `delete` also while a service, app copy or declared container has a volume there
- Hostinger servers lose their renewal, and run with their disk until the paid term ends. The environment forgets them at once
- With a token of another Hostinger account, `destroy` says that the server is gone and forgets it, and it renews. Check the token first

After `destroy`, suppliers still bill these objects. Find them in the supplier's console by their [mark](providers.md#03-ownership).

| [INDEX] | [OBJECT]                       | [TO_END_IT]                                                          |
| :-----: | :----------------------------- | :------------------------------------------------------------------- |
|  [01]   | Boot disk of a retired server  | Delete it at the supplier, as state holds no record of it            |
|  [02]   | Disk, snapshot or image        | Name it, as in `--delete disk:data`                                  |
|  [03]   | Address on a server that stays | State `detached: true` and apply, then take it out and run `destroy` |

`detached: true` takes a disk or address off its server and keeps it. Stop the server first for a disk.

## [09]-[SERVERS_YOU_KEEP]

Take a server you own out of the definition to end its use, and run `apply`, which moves the apps. `plan` lists it as `undeclared:` from then on. `destroy production` shows what goes, and `destroy production --apply` empties the server, which runs on:
1. Containers and networks of the environment and the images of its releases, once cached DNS answers that led there have expired
2. Units of the environment, such as daemons, the message relay and the backup schedule
3. Engine, its timer and its folders, unless a unit or expiring container of another environment needs them
4. Docker, if the engine installed it and no container, volume or unit is left on the server

- Volumes stay until `--delete` names their data, and Docker stays with them
- Until then the server stays recorded, so that a later `destroy --delete` reaches the data
- Volumes of app copies and declared containers stay as well, and `docker volume rm` alone deletes them
- `destroy` names those volumes and forgets them together with the server
- What daemons wrote to `/var/lib/zirbana` stays, and so do images in `/var/lib/docker` and `/var/lib/containerd`
- Nothing on the server goes while a declared app, service or route still uses it, or while something protected runs there
- After a failure, repeat the command. It removes what is left
- While a machine of the definition does not answer, the server waits, as both names can lead to the same one
- Servers that are declared under another name are only forgotten under the old one
- `apply` forgets that old name by itself when both state the same address and port and no data is recorded there
- `--delete machine:web` forgets the server and changes nothing on it, for one that is gone or that you empty yourself

`destroy` reaches the server with the address and login of the last complete `apply`, so keep its key set until then. A server that no complete `apply` recorded, and one under `existing`, are not emptied. Declare it again and run `destroy production --workloads --apply`, which removes its containers and units.

## [10]-[NOT_BUILT]

- K3s runs without its own ingress and registry, as routes and images must work the same on Docker and on a cluster
- Daemons stay units of a declared machine and never become pods, as they need its host
- Shrinking a group of machines never deletes a disk
- Failover between regions stops writers in the old one first. If that region cannot be reached, an operator accepts the stated loss
