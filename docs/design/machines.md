# [MACHINES]

Machines an environment places things on: rented machines as vendor kinds, owned machines reached by SSH, their access and host keys, the one SSH connection, and the fixed baseline each holds.

## [01]-[MACHINES]

`machine(name, capacity)` holds `id` and `capacity`, the vendor value or `ssh` value its builder takes second:
- Rented machines are vendor kinds of the graph over their vendor's client, and an owned one is reached by `ssh({ host, user, country })`
- Machines hold capacity alone and name no service, and everything on one beyond its baseline is a container or a declared daemon
- Machines sit in one environment, so one reverse proxy instance holds their published ports, and a daemon's name holds one environment
- Check refuses a machine in more than one environment as `Duplicate` of `machine:<name>` by the backend alone
- Ten machines of unrelated purposes are ten machine values and an environment per purpose, since an environment groups machines with choices of form
- Swapping a machine edits one value, and each language's compiler checks that a machine named by `on` exists
- Each machine is its own unit, `machine/<name>`, holding its vendor objects, baseline, host key, and tailnet join
- Environments whose machines hold no public address take 2 ingress machines the engine derives, `machine:<environment>-ingress-1` and `-2`
- Their units are `machine/<environment>-ingress-<n>`, and a stated machine of either name in the backend is refused at check as `Duplicate`
- Each is its vendor's smallest size, in separate zones of the region holding most of the environment's machines, recorded, with a movable address

`<vendor>.server({ size, region })` is each machine vendor's one builder:
- `size` is required and `region` optional, each a known name or any text
- Compute Engine creates a machine in a stated zone and Azure in a stated location alone, so the engine resolves every region at planning
- Unstated `region` is the one holding most of the environment's machines of that vendor, else its first known region inside the `residency`, else its first
- Each machine's zone is the first of its region by name selling its size, where its vendor holds zones, recorded at create
- `plan` prints each resolved region and zone, and the recorded ones hold, since a volume attaches within its zone alone
- `<vendor>.server` takes no other field, since a product's words differ from a vendor's and a machine's baseline is the product's
- Machine vendor modules are `digitalocean`, `aws`, `azure`, `google`, and `incus`, each `zirbana/<vendor>`
- Values are held as written and refused by their vendor alone, at planning
- Each vendor's known names are data of its module, written by `cargo xtask bump` through its generated client, since resolving reads no network
- DigitalOcean's regions are those `regions_list` answers as available, and its sizes those `sizes_list` answers, each size with its regions
- Fields taking a known name or any text are their words or text: `'a' | (string & {})`, `Literal['a'] | str`, and C# `string`
- `| string` alone widens a union to `string` and loses every completion, which the intersection keeps

Owned machines:
- `ssh({ host, user, country })` sits in module `zirbana` with tag `ssh`: `host` is an IP address or a host name by the domain label rule
- `user` of `ssh` is optional, `root` where absent
- `country` of `ssh` is optional, an ISO 3166-1 alpha-2 code, since only its owner knows where a machine sits, and `ssh` takes no other field
- Machines of a vendor with no module are owned machines, bought, renewed, and ended at their vendor by a person
- Hostinger is one: its API deletes no machine and makes each create a prepaid purchase of a month or more, so no plan can end one it made
- Hostinger answers a purchase whose payment is still processing with 202 and no setup, so a retried create buys a second machine
- Hostinger takes no cloud-init, its first-boot form a stored post-install script, so an owned Hostinger machine learns its host key at its first `apply`

## [02]-[VENDORS]

Rented machines need a vendor whose API creates and destroys one with no person, billing by the hour or finer and stopping at destroy:

| [INDEX] | [MODULE]       | [MACHINE]               | [BILLING]                   | [FIRST_BOOT]                      | [LOGIN]                |
| :-----: | :------------- | :---------------------- | :-------------------------- | :-------------------------------- | :--------------------- |
|  [01]   | `digitalocean` | Droplet                 | Per second, 60 s or $0.01   | Cloud-init `user_data`, 64 KiB    | `root`                 |
|  [02]   | `aws`          | EC2 instance            | Per second, 60 s minimum    | Cloud-init `UserData`, 16 KB      | `root` by cloud-config |
|  [03]   | `azure`        | Virtual machine         | Per second                  | Cloud-init `customData`, 64 KB    | Named user             |
|  [04]   | `google`       | Compute Engine instance | Per second, 60 s minimum    | Google's guest agent, OS Login    | OS Login user          |
|  [05]   | `incus`        | Virtual machine         | None: an Incus server's own | Cloud-init `cloud-init.user-data` | `root`                 |

DigitalOcean's facts hold for every Droplet:
- Creates answer 202 with an action, and the operation's `Receipt` holds that action, polled by `dropletActions_get`
- Accounts hold the Droplets their trust tier allows, the first tier 3 of at most $48 a month, raised by prepayment or payment history
- Plans past an account's limit meet the vendor's refusal by name
- Ports 25, 465, and 587 are blocked on every Droplet with no way to open them, so mail leaves through its vendor's HTTPS API
- No size is arm64, so an image an arm64 Mac builds for a Droplet builds on the machine's own daemon
- Stopped Droplets bill in full, so an expiring machine's end destroys its Droplet rather than stopping it

AWS's facts:
- Debian's image logs in as `admin` with cloud-init's `disable_root: true`, so the engine's cloud-config sets `disable_root: false` for `root`
- New accounts hold a low vCPU quota per region, and a plan past it meets the vendor's refusal by name
- Each public IPv4 address bills by the hour apart from its instance

Azure's and Google Cloud's facts:
- Azure's Debian 13 image runs cloud-init beside `waagent`, takes the cloud-config as `customData` of at most 64 KB, and refuses `root` as its admin
- Google Cloud's Debian 13 image runs Google's guest agent and no cloud-init
- OS Login turns off metadata `ssh-keys`, and an organization's `compute.requireOsLogin` forces it on, so Google Cloud machines take OS Login always
- Each sets metadata `enable-oslogin` `TRUE`, and the engine adds its access key to its credential's login profile by `users.importSshPublicKey`
- Engine logs in as that profile's POSIX user, whose `roles/compute.osAdminLogin` grants `sudo`
- Azure takes a machine's access key inside its machine resource as `osProfile`, so it holds no access key kind
- Incus machines are virtual machines, since an unprivileged container mounts no XFS filesystem and shares its server's kernel

## [03]-[KINDS]

Each rented machine is a chain of vendor kinds, one graph with the containers placed on it:

| [INDEX] | [KIND]          | [DIGITALOCEAN] | [AWS]                             | [AZURE]                | [GOOGLE_CLOUD]          |
| :-----: | :-------------- | :------------- | :-------------------------------- | :--------------------- | :---------------------- |
|  [01]   | Rented machine  | Droplet        | EC2 instance                      | Virtual machine        | Compute Engine instance |
|  [02]   | Access key      | SSH key        | Key pair                          | Inside its machine     | OS Login profile key    |
|  [03]   | Firewall        | Firewall       | Security group                    | Network security group | Firewall rule           |
|  [04]   | Volume          | Volume         | EBS volume                        | Managed disk           | Hyperdisk               |
|  [05]   | Movable address | Reserved IP    | Elastic IP                        | Public IP address      | Static external address |
|  [06]   | Network         | Region's VPC   | VPC, subnet, gateway, route table | Group, network, subnet | Network, subnet         |

- Order edges run network, then access key, then firewall, then machine, then volume and movable address, then the baseline, then its containers
- Azure's resource group, virtual network, and subnet are kinds of their own, one each per machine, since each outlives a virtual machine's delete
- Azure's network interface and OS disk take `deleteOption` `Delete` inside the virtual machine, so its delete removes them
- DigitalOcean places each Droplet in its region's default VPC, which DigitalOcean makes with a region's first resource
- AWS and Google Cloud machines sit in a network the engine makes per environment and region, a kind of the environment unit
- Organizations can leave a project with no default network, and Google's default network opens port 22 to every address, so neither is used
- AWS's holds an internet gateway and a route table sending `0.0.0.0/0` to it, and one subnet per zone a machine takes
- Google Cloud's is a custom-mode network with one subnet per region, which opens no port until a rule of the engine's does
- Firewall opens port 22 until the machine's tailnet join passes its `Gate`, then holds 443 and each `{ tcp }` route's port where it serves a self-hosted host
- Firewalls are a kind of the machine's chain, so a route that opens a port is a change of its machine's firewall the plan shows
- Volumes hold the machine's store filesystem where its vendor sells block storage, one at first, and grow by a vendor resize
- Volumes and movable addresses are kinds of the environment unit attached to a machine, so a machine's delete removes neither
- Azure's managed disks and public IPs so sit in a resource group of the environment, which no machine's group delete reaches
- Azure's public IP attaches to its machine's network interface with `deleteOption` `Detach`
- Movable addresses exist for each location's egress and where a self-hosted edge names one, and every vendor's form is the address its records name

Create-only inputs of each machine, a change of any being a replacement:

| [INDEX] | [VENDOR]     | [CREATE_ONLY]                                                      | [STATED_BY]                                       |
| :-----: | :----------- | :----------------------------------------------------------------- | :------------------------------------------------ |
|  [01]   | DigitalOcean | `region`, `image`, `user_data`, `ssh_keys`, `vpc_uuid`             | Typed Rust: its API changes none of them          |
|  [02]   | AWS          | `ImageId`, `KeyName`, `SubnetId`, and every other the schema marks | Registry schema `createOnlyProperties`            |
|  [03]   | Azure        | `computerName`, `adminUsername`, `customData`                      | Typed Rust: ARM's spec states them in prose alone |
|  [04]   | Google Cloud | Zone, name, boot disk image                                        | Typed Rust: its protos hold no field behavior     |
|  [05]   | Incus        | Image, name, and type                                              | Typed Rust: its spec holds no mutability mark     |

- DigitalOcean changes `size` by a resize action and `name` by a rename action, each polled to its end
- Droplet resizes keep their disk, `disk` false, so a later resize down holds, and a resize powers the Droplet off for its length, a restart its plan shows
- GPU Droplets take no resize, and a Droplet of a v5 configuration keeps no disk fixed, so a size change of either is a replacement
- Google Cloud writes labels under `labelFingerprint` and metadata under its `fingerprint`, each read before its write, so a stale write fails
- AWS changes `UserData` only on a stopped instance, so a first-boot change is a replacement on every vendor
- Incus's `instance_put` replaces an instance's whole configuration and `instance_patch` merges into it, each a background operation `operation_wait_get` awaits

DigitalOcean's reserved IP holds no tag and no name:
- Its one field besides the address is `project_id`, so an address created alone is found by nothing its create stated
- Engine creates each one assigned, `reservedIPs_create` with its Droplet's `droplet_id`, so recovery after an ambiguous create lists `reservedIPs_list` and matches `droplet.id`
- Addresses no Droplet holds yet, a location's second egress address, are created into the environment's DigitalOcean project, matched on `project_id`
- Once created its address is its physical identity, recorded in its unit, and an edge takeover reassigns it by `reservedIPsActions_post`
- Reserved IPs sit within one region, so a takeover reaches a peer machine of that region alone
- Unassigned reserved IPs bill, so an address no egress or edge names any longer is deleted after its unassign

Ownership marks of each kind:
- DigitalOcean Droplets and volumes take tags `zirbana:<backend>` and `zirbana:<backend>:<environment>:<machine>`, names holding no colon
- Droplets are found again by `droplets_list` with the second `tag_name`
- Firewall `tags` select the Droplets a firewall applies to, so a tag on one would open its ports on every Droplet of the backend
- Firewalls so name their one Droplet by `droplet_ids` and hold no tag, found again by `firewalls_list` on their name and owned by their recorded id
- AWS, Azure, and Google Cloud kinds take tags or labels `zirbana-backend`, `zirbana-environment`, and `zirbana-machine`
- Google Cloud's firewall rules take those values in their `description`, since a rule holds no label
- Azure's subnet holds no tags, so its virtual network's mark and its recorded id own it
- Kinds of the environment unit, its networks, volumes, and movable addresses, take no `zirbana-machine`
- Incus instances take `user.zirbana.backend`, `user.zirbana.environment`, and `user.zirbana.machine` config keys, which its API searches
- Names follow `<backend>-<environment>-<machine>`, one label valid at every vendor, since Compute Engine and Azure refuse a dot in a machine's name
- Names are readable alone, and the marks above prove ownership, since hyphens joining hyphenated names can spell one name twice
- Joined names past 63 characters are refused at check, naming the backend, environment, and machine
- Machines of one backend joining to one name are refused at check as `Duplicate` naming both, and one another backend's mark holds at planning

## [04]-[ACCESS]

Rented machines run Debian 13 and are reached as `root`, or as a named user on Azure and Google Cloud:
- Cloud-init installs the access key, a host key the engine generated, and `sudo`, at its first boot alone
- First-boot fields (`user_data`, `ssh_keys`) are create-only inputs of their kind's lifecycle, so no plan changes one in place
- Keys changed later are a marked file of the baseline, which changes no first-boot field
- Each machine's access key is an Ed25519 key the engine generates, kept in the secret store by machine name
- Vendor key objects hold its public half alone

Each machine takes 2 transports in turn, each checked against the host keys recorded for it:
- Before its tailnet join, the engine reaches a rented machine's public address, and an owned one's `host`, at port 22, where OpenSSH answers
- OpenSSH takes the machine's access key there, and the join is a baseline operation over that connection
- After the join passes its `Gate`, the engine, CI, and `connect` reach the machine's tailnet address at port 22, where Tailscale SSH answers
- Tailscale SSH authorizes by the tailnet policy's `ssh` rules, `accept` for CI's tag and `check` for a person, naming the machine's login user, and takes no client key
- `russh` so authenticates by `none`, and renders each `SSH_MSG_USERAUTH_BANNER` `check` sends, holding its sign-in URL
- `check` holds the connection until the person signs in, up to Tailscale's 30 minutes, so no connect timeout runs past that banner
- Under `zirbana mcp` that URL is the tool call's answer, and a call after the sign-in passes within the rule's `checkPeriod`, 12 hours by default
- Tailscale SSH presents the system's host keys it reads from `/etc/ssh` and generates its own for the rest, so its keys are recorded apart
- They are the `Self.sshHostKeys` of `tailscale status --json`, read over the verified OpenSSH connection once the join passes, before port 22 closes
- Then the firewall closes port 22 to public addresses, so no public address reaches sshd once the tailnet does
- Access keys stay in the secret store and `authorized_keys`, and each machine's unit records the address its first connection reached
- Machines their tailnet no longer reaches take a plan that opens port 22 there, a rented machine's public address or an owned one's `host`, and join again
- That address is the path enrollment proved, so recovery reaches a machine with no public address only from where its first `apply` ran

Owned machines are reached as their stated `user`, `root` where absent:
- That user holds passwordless sudo, since the baseline writes system units
- Every command needing root and every system file runs on an exec channel under `sh -c 'test "$(id -u)" -eq 0 && exec "$@"; exec sudo -n "$@"'`
- That wrapper runs the command directly for `root` and through `sudo -n` for a sudo user, so a root machine with no `sudo` takes system files
- Its SSH key sits in the secret store by machine name

Host keys are kept in the machine unit's record:
- Host keys of a rented machine are Ed25519 keys the engine generates and cloud-init writes through `ssh_keys`, their public half kept in that record
- Google Cloud machines are created with metadata `enable-guest-attributes` `TRUE`, since guest attributes are off by default and hold no host key then
- Google's guest agent writes its own host keys at first boot and publishes each public half as guest attribute `hostkeys/<type>`
- On Google Cloud the engine reads `hostkeys/ssh-ed25519` by API before its first connection
- Host keys of an owned machine are learned at its first `apply` and kept there, and a changed key is refused by name
- Each is compared by key data, never by `PublicKey` equality, which takes a `.pub` file's comment so a key from a file never equals the wire's

One SSH connection per machine holds everything the engine does there:
- It holds the baseline, supervisor files, the registry tunnel, the Git endpoint, and each build
- Docker's API runs through `docker system dial-stdio` on an exec channel per request
- Each file reaches a machine on an exec channel's standard input, staged under a `mktemp` name beside its path, with `Channel::eof` after its bytes
- Staged files whose byte count differs from the count sent, or whose write fails, are removed, and a whole one takes its mode and then its name by `mv -f`
- Mode sent is the permission bits alone, so a mode read from a local file's metadata holds no file type
- `russh-sftp` does not enter
- Tailscale SSH holds no session limit, so the machine's processors bound its endpoint after the join, and sshd's `MaxSessions`, 10 by default, before it

## [05]-[BASELINE]

Every machine holds a fixed baseline, and nothing else is managed on its host:
- Under `'machine'`: Docker Engine, Git, the store filesystem, the join to the backend's tailnet, the housekeeping timer, and the daemon units the engine writes
- Under `'cluster'`: K3s and its cluster baseline, with the same store filesystem, tailnet join, housekeeping timer, and daemon units
- Docker Engine of a node serves sandboxes alone
- GPU machines add NVIDIA's driver and container toolkit with its CDI specification
- One converge path over SSH brings a rented and an owned machine to that baseline, so it rises with each release of this product
- No configuration tool is written anew, and no general package or file management exists
- Every file and unit the baseline writes is a marked file of its register, so a removed baseline operation deletes exactly what it wrote

Each operation of the baseline:
- Docker Engine is installed by Docker's own convenience script, fetched at a pinned commit with its hash checked, run at the pinned Engine release
- Deploying computers fetch that script and the machine runs it from standard input, as `sh -s -- --version <release>`, keeping no file of it
- Kamal, Coolify, Dokploy, and Uncloud install Docker by the same script
- Docker's install runs only where Docker is absent or its release unread, so a newer Docker stays
- Docker older than the pin rises by `apt-get` or `dnf` installing Docker's packages at the pinned release, since Docker's script upgrades no installation
- `daemon.json` holds runtime `runsc` and `experimental`, and gVisor's programs come from their pinned archive, as on a Linux computer
- Docker at or past the pin with neither `docker.service` nor `docker.socket` active is started by `systemctl enable --now docker.service`
- Users other than `root` reach Docker's socket by a drop-in of `docker.socket` holding `SocketUser=<user>`, written before Docker's install
- Groups joined after login reach no running session, so socket ownership serves the open SSH connection with no new one
- Git comes from the machine's own `apt-get` or `dnf`, which Docker's script serves, since Docker's builder fetches a build's input with Git
- Store filesystem's unit mounts the machine's volume, or its root disk's file on a loop device, before Docker or K3s starts
- `xfsprogs` comes from the machine's own `apt-get` or `dnf`
- Tailnet join is `tailscaled` in kernel TUN mode, since userspace mode holds no TUN device to route container ranges
- `tailscale up` then joins with the machine's one-off auth key and `--ssh`, a setting of Tailscale's client and never a flag of `tailscaled`
- Housekeeping timer runs the engine's own Linux binary, which the deploying computer copies to the machine over SSH

Changes that can cut the engine's own connection take confirmed activation, as deploy-rs's magic rollback does:
- They are the network unit's rules, `tailscaled`'s flags, the exit node, and the firewall's closing of port 22
- Each writes its files as a generation of the register, recorded `pending` in a marked file beside the previous generation's files and units
- Timer unit on disk fires 30 seconds later, deploy-rs's confirm timeout, and at boot, so a restart before confirmation rolls back too
- Engine then opens a new connection over the transport the change leaves, and its success marks the generation `confirmed`
- Rollback restores the previous generation and marks this one `rolled-back`, and both acts take one `flock` on that file and act on `pending` alone
- Engine so reads which act won under the lock: a rolled-back generation closes the operation `Failed`, naming the change and the transport that failed
- Vendor firewalls hold no host timer, so port 22 closes only after the engine reached the machine over the tailnet, which confirms it

Replacing a machine keeps its stored data:
- Replacements start first on DigitalOcean and AWS, which hold no machine name unique, so the new machine passes its `Gate` before the old one deletes
- Compute Engine holds a name unique per zone or project, Azure per resource group, and Incus per server, so their replacements stop first
- Replacement's first `Gate` covers its host alone: system, tailnet join, and runtime, with no store filesystem mounted and no stateful instance started
- Volumes then move inside the stateful instances' fence in their `window`: each instance stops, and its volume unmounts and detaches from the old machine
- Each attaches to the new machine, its store filesystem mounts, its instances start, and their `Gate` and `Verify` pass before `Cutover`
- Volumes attach within one zone on AWS, Azure, and Google Cloud and one region on DigitalOcean, so a replacement keeps its machine's recorded zone
- Region or zone changes, and machines holding their store filesystem on a root disk, derive a move of each stateful instance on them
- Old machines delete only after every such move's `Cutover`, so source machine, storage, and runtime stay recorded through verification
- Retired volumes stay, as kinds of the environment unit, until `zirbana delete`, and an Incus machine holding a moved store stays stopped until then
