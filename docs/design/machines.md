# [MACHINES]

Machines an environment places things on: rented machines as vendor kinds, owned machines reached by SSH, their access and host keys, the one SSH connection, and the fixed baseline each holds.

## [01]-[MACHINES]

`machine(name, capacity)` holds `id` and `capacity`, the vendor value or `ssh` value its builder takes second:
- Rented machines are vendor kinds of the graph over their vendor's client, and an owned one is reached by `ssh({ host, user })`
- Machines hold capacity alone and name no service, and everything on one beyond its baseline is a container or a declared daemon
- Machines sit in one environment, so one reverse proxy instance holds their published ports, and a daemon's name holds one environment
- Check refuses a machine in more than one environment as `Duplicate` of `machine:<name>` by the backend alone
- Ten machines of unrelated purposes are ten machine values and an environment per purpose, since an environment groups machines with choices of form
- Swapping a machine edits one value, and each language's compiler checks that a machine named by `on` exists
- Each machine is its own unit, `machine/<name>`, holding its vendor objects, baseline, host key, and tailnet join

`<vendor>.server({ size, region })` is each machine vendor's one builder:
- `size` is required and `region` optional, each a known name or any text, since a vendor requires a size and can choose a location
- `<vendor>.server` takes no other field, since a product's words differ from a vendor's and a machine's baseline is the product's
- Machine vendor modules are `digitalocean`, `aws`, `azure`, `google`, and `incus`, each `zirbana/<vendor>`
- Values are held as written and refused by their vendor alone, at planning
- Each vendor's known names are data of its module, written by `cargo xtask bump` through its generated client, since resolving reads no network
- DigitalOcean's regions are those `regions_list` answers as available, and its sizes those `sizes_list` answers, each size with its regions
- Fields taking a known name or any text are their words or text: `'a' | (string & {})`, `Literal['a'] | str`, and C# `string`
- `| string` alone widens a union to `string` and loses every completion, which the intersection keeps

Owned machines:
- `ssh({ host, user })` sits in module `zirbana` with tag `ssh`: `host` is an IP address or a host name by the domain label rule
- `user` of `ssh` is optional, `root` where absent, and `ssh` takes no other field
- Machines of a vendor with no module are owned machines, bought, renewed, and ended at their vendor by a person
- Hostinger is one: its API deletes no machine and makes each create a prepaid purchase of a month or more, so no plan can end one it made
- Hostinger answers a purchase whose payment is still processing with 202 and no setup, so a retried create buys a second machine
- Hostinger takes no cloud-init, its first-boot form a stored post-install script, so an owned Hostinger machine learns its host key at its first `apply`

## [02]-[VENDORS]

Rented machines need a vendor whose API creates and destroys one with no person, billing by the hour or finer and stopping at destroy:

| [INDEX] | [MODULE]       | [MACHINE]               | [BILLING]                   | [FIRST_BOOT]                      | [LOGIN]                |
| :-----: | :------------- | :---------------------- | :-------------------------- | :-------------------------------- | :--------------------- |
|  [01]   | `digitalocean` | Droplet                 | Per second, 60 s minimum    | Cloud-init `user_data`, 64 KiB    | `root`                 |
|  [02]   | `aws`          | EC2 instance            | Per second, 60 s minimum    | Cloud-init `UserData`, 16 KB      | `root` by cloud-config |
|  [03]   | `azure`        | Virtual machine         | Per second                  | Cloud-init `customData`, 64 KB    | Named user             |
|  [04]   | `google`       | Compute Engine instance | Per second, 60 s minimum    | Google's guest agent, `ssh-keys`  | Named user             |
|  [05]   | `incus`        | Instance                | None: an Incus server's own | Cloud-init `cloud-init.user-data` | `root`                 |

DigitalOcean's facts hold for every Droplet:
- Creates answer 202 with an action, and the operation's `Receipt` holds that action, polled by `dropletActions_get`
- Accounts hold 3 Droplets of at most $48 a month until $50 is prepaid, which a plan of a fourth meets as the vendor's refusal by name
- Ports 25, 465, and 587 are blocked on every Droplet with no way to open them, so mail leaves through its vendor's HTTPS API
- No size is arm64, so an image an arm64 Mac builds for a Droplet builds on the machine's own daemon
- Stopped Droplets bill in full, so an expiring machine's end destroys its Droplet rather than stopping it

AWS's facts:
- Debian's image logs in as `admin` with cloud-init's `disable_root: true`, so the engine's cloud-config sets `disable_root: false` for `root`
- New accounts hold a low vCPU quota per region, and a plan past it meets the vendor's refusal by name
- Each public IPv4 address bills by the hour apart from its instance

Azure's and Google Cloud's facts:
- Azure's Debian 13 image runs cloud-init beside `waagent`, takes the cloud-config as `customData` of at most 64 KB, and refuses `root` as its admin
- Google Cloud's Debian 13 image runs Google's guest agent and no cloud-init, and takes the access key as `ssh-keys` metadata for a named user
- Both take a machine's access key inside their machine resource, as `osProfile` and `ssh-keys` metadata, so neither holds an access key kind

## [03]-[KINDS]

Each rented machine is a chain of vendor kinds, one graph with the containers placed on it:

| [INDEX] | [KIND]          | [DIGITALOCEAN] | [AWS]          | [AZURE]                | [GOOGLE_CLOUD]          |
| :-----: | :-------------- | :------------- | :------------- | :--------------------- | :---------------------- |
|  [01]   | Rented machine  | Droplet        | EC2 instance   | Virtual machine        | Compute Engine instance |
|  [02]   | Access key      | SSH key        | Key pair       | Inside its machine     | Inside its machine      |
|  [03]   | Firewall        | Firewall       | Security group | Network security group | Firewall rule           |
|  [04]   | Volume          | Volume         | EBS volume     | Managed disk           | Persistent disk         |
|  [05]   | Movable address | Reserved IP    | Elastic IP     | Public IP address      | Static external address |

- Order edges run access key, then firewall, then machine, then volume and movable address, then the machine's baseline, then its containers
- Firewall opens port 22, and 443 and each `{ tcp }` route's port where the machine serves a self-hosted host
- Firewalls are a kind of the machine's chain, so a route that opens a port is a change of its machine's firewall the plan shows
- Volumes hold each stateful instance's store filesystem file where the vendor sells block storage, and a moved instance's target volume is a new one
- Movable addresses exist where an environment's self-hosted edge names one, and every vendor's form is the address its records name

Create-only inputs of each machine, a change of any being a replacement:

| [INDEX] | [VENDOR]     | [CREATE_ONLY]                                                      | [STATED_BY]                                       |
| :-----: | :----------- | :----------------------------------------------------------------- | :------------------------------------------------ |
|  [01]   | DigitalOcean | `region`, `image`, `user_data`, `ssh_keys`, `vpc_uuid`             | Typed Rust: its API changes none of them          |
|  [02]   | AWS          | `ImageId`, `KeyName`, `SubnetId`, and every other the schema marks | Registry schema `createOnlyProperties`            |
|  [03]   | Azure        | `computerName`, `adminUsername`, `customData`                      | Typed Rust: ARM's spec states them in prose alone |
|  [04]   | Google Cloud | Zone, name, boot disk image, `ssh-keys` at create                  | Typed Rust: its protos hold no field behavior     |
|  [05]   | Incus        | Image, name, and type                                              | Typed Rust: its spec holds no mutability mark     |

- DigitalOcean changes `size` by a resize action and `name` by a rename action, each polled to its end
- Droplet resizes keep their disk, so a later resize down holds, and a resize powers the Droplet off for its length, a restart its plan shows
- Google Cloud writes labels under `labelFingerprint` and metadata under its `fingerprint`, each read before its write, so a stale write fails
- AWS changes `UserData` only on a stopped instance, so a first-boot change is a replacement on every vendor
- Incus's `instance_put` replaces an instance's whole configuration and `instance_patch` merges into it, each a background operation `operation_wait_get` awaits

DigitalOcean's reserved IP holds no tag and no name:
- Its one field besides the address is `project_id`, so an address created alone is found by nothing its create stated
- Engine creates each one assigned, `reservedIPs_create` with its Droplet's `droplet_id`, so recovery after an ambiguous create lists `reservedIPs_list` and matches `droplet.id`
- Once created its address is its physical identity, recorded in its unit, and an edge takeover reassigns it by `reservedIPsActions_post`
- Reserved IPs sit within one region, so a takeover reaches a peer machine of that region alone
- Unassigned reserved IPs bill, so a machine removed by plan deletes its address after unassigning it

Ownership marks of each kind:
- DigitalOcean Droplets, volumes, and firewalls take a tag `zirbana:<backend>`, and Droplets are found again by `droplets_list` with that `tag_name`
- DigitalOcean firewalls take no tag filter on listing, so recovery matches `firewalls_list` on name
- AWS, Azure, and Google Cloud kinds take tags or labels `zirbana-backend` and `zirbana-environment`, Google Cloud's firewall rules their `description`, since a rule holds no label
- Incus instances take `user.zirbana.backend` and `user.zirbana.environment` config keys, which its API searches
- Names follow `<backend>-<environment>-<machine>`, one label valid at every vendor, since Compute Engine and Azure refuse a dot in a machine's name
- Joined names past 63 characters are refused at check, naming the backend, environment, and machine

## [04]-[ACCESS]

Rented machines run Debian 13 and are reached as `root`, or as a named user on Azure and Google Cloud:
- Cloud-init installs the access key, a host key the engine generated, and `sudo`, at its first boot alone
- First-boot fields (`user_data`, `ssh_keys`) are create-only inputs of their kind's lifecycle, so no plan changes one in place
- Keys changed later are a marked file of the baseline, which changes no first-boot field
- Each machine's access key is an Ed25519 key the engine generates, kept in the secret store by machine name
- Vendor key objects hold its public half alone

Owned machines are reached as their stated `user`, `root` where absent:
- That user holds passwordless sudo, since the baseline writes system units
- Every root step and every system file runs on an exec channel under `sh -c 'test "$(id -u)" -eq 0 && exec "$@"; exec sudo -n "$@"'`
- That wrapper runs the step directly for `root` and through `sudo -n` for a sudo user, so a root machine with no `sudo` takes system files
- Its SSH key sits in the secret store by machine name

Host keys are kept in the machine unit's record:
- Host keys of a rented machine are Ed25519 keys the engine generates and cloud-init writes through `ssh_keys`, their public half kept in that record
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
- `MaxSessions` of sshd, 10 by default, bounds that machine's endpoint

## [05]-[BASELINE]

Every machine holds a fixed baseline, and nothing else is managed on its host:
- Under `'machine'`: Docker Engine, Git, the store filesystem, the join to the backend's tailnet, the housekeeping timer, and the daemon units the engine writes
- Under `'cluster'`: K3s and its cluster baseline in place of Docker Engine, with the same store filesystem, tailnet join, housekeeping timer, and daemon units
- GPU machines add NVIDIA's driver and container toolkit with its CDI specification
- One converge path over SSH brings a rented and an owned machine to that baseline, so it rises with each release of this product
- No configuration tool is written anew, and no general package or file management exists
- Every file and unit the baseline writes is a marked file of its register, so a removed step deletes exactly what it wrote

Each step of the baseline:
- Docker Engine is installed by Docker's own convenience script, fetched at a pinned commit with its hash checked, run at the pinned Engine release
- Deploying computers fetch that script and the machine runs it from standard input, as `sh -s -- --version <release>`, keeping no file of it
- Kamal, Coolify, Dokploy, and Uncloud install Docker by the same script
- Docker's step runs only where Docker is absent, its release unread, or older than the pin, so a newer Docker stays
- Docker at or past the pin with neither `docker.service` nor `docker.socket` active is started by `systemctl enable --now docker.service`
- Users other than `root` join group `docker`, and the engine opens a new SSH connection after it, since a session keeps the groups it began with
- Git comes from the machine's own `apt-get` or `dnf`, which Docker's script serves, since Docker's builder fetches a build's input with Git
- Store filesystem's unit attaches its file to a loop device and mounts it before Docker or K3s starts
- `xfsprogs` comes from the machine's own `apt-get` or `dnf`
- Tailnet join is `tailscaled` in kernel TUN mode with the machine's one-off auth key, since userspace mode routes no container range
- Housekeeping timer runs the engine's own Linux binary, which the deploying computer copies to the machine over SSH
