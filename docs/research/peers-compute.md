# [PEERS_COMPUTE]

Peer inventory of compute, machines, containers, and builds, read on 2026-11-29 for the owner's ruling that Zirbana mines each peer's design from its source and rebuilds a better form in Rust. It covers six categories: a machine baseline from bare Linux, containers across a company's own servers with no cluster, clusters, the runtime of a Mac developer computer, builds and images, and remote access for people and agents. Releases come from `gh release list`, GitHub's GraphQL API, crates.io, or a vendor's release page on 2026-11-29, each with its publish date; licenses are GitHub's SPDX reading, `NOASSERTION` where GitHub reads none. Source paths are files at each repository's default branch on 2026-11-29, read from its Git tree. Each category opens with a facts table and a design table under one index. Column `[RUN_AS_IS]` marks a runtime Zirbana runs as the program itself rather than an approach it rebuilds: `Yes` where rebuilding would be absurd, `Library` where Zirbana links it. This file decides nothing.

## [01]-[MACHINE_BASELINE]

Peers that bring a bare Linux host to a declared state, from first boot through every later change:

| [INDEX] | [PEER]                   | [FORM]             | [LICENSE]    | [RELEASE]                          |
| :-----: | :----------------------- | :----------------- | :----------- | :--------------------------------- |
|  [01]   | NixOS                    | Distribution       | MIT          | 26.05, 2026-05-30                  |
|  [02]   | `nixos-anywhere`         | Shell program      | MIT          | 1.13.0, 2025-11-13                 |
|  [03]   | `disko`                  | Nix and shell      | MIT          | `v1.13.0`, 2026-01-20              |
|  [04]   | `comin`                  | Go daemon          | MIT          | `v0.14.0`, 2026-07-19              |
|  [05]   | `deploy-rs`              | Rust program       | NOASSERTION  | `v1.0.0`, 2026-10-19               |
|  [06]   | `colmena`                | Rust program       | MIT          | `v0.5.0`, 2026-09-22               |
|  [07]   | `system-manager`         | Nix with Rust core | NOASSERTION  | `v1.1.0`, 2026-03-12               |
|  [08]   | Clan                     | Nix and Python     | MIT          | Unresolved, GitHub is a mirror     |
|  [09]   | `cloud-init`             | Python program     | NOASSERTION  | 26.2, 2026-07-29                   |
|  [10]   | Ansible                  | Python program     | GPL-3.0      | `ansible-core` v2.22.0, 2026-11-02 |
|  [11]   | `pyinfra`                | Python program     | MIT          | `v3.11.2`, 2026-11-20              |
|  [12]   | Salt                     | Python daemon      | Apache-2.0   | `v3008.5`, 2026-10-26              |
|  [13]   | `mgmt`                   | Go daemon          | GPL-3.0      | 1.1.0, 2026-06-23                  |
|  [14]   | Talos Linux              | Go OS              | MPL-2.0      | `v1.14.7`, 2026-11-24              |
|  [15]   | Omni                     | Go service         | NOASSERTION  | `v1.14.1`, 2026-11-27              |
|  [16]   | Flatcar                  | Distribution       | BSD-3-Clause | `stable-4757.2.4`, 2026-11-24      |
|  [17]   | Ignition                 | Go program         | Apache-2.0   | `v2.28.0`, 2026-10-15              |
|  [18]   | Butane                   | Go program         | Apache-2.0   | `v0.29.0`, 2026-07-07              |
|  [19]   | `bootc`                  | Rust program       | NOASSERTION  | `v1.17.5`, 2026-11-20              |
|  [20]   | Kairos                   | Go OS              | Apache-2.0   | `v4.7.0`, 2026-11-23               |
|  [21]   | Bottlerocket             | Rust OS            | NOASSERTION  | `v1.70.0`, 2026-11-18              |
|  [22]   | `mkosi`                  | Python program     | None read    | `v27.1`, 2026-09-28                |
|  [23]   | `comtrya`                | Rust program       | MIT          | `v0.12.0`, 2026-11-27              |
|  [24]   | Rustible                 | Rust program       | Apache-2.0   | `v0.9.5`, 2026-11-27               |
|  [25]   | OpenVox                  | Ruby agent         | Apache-2.0   | 9.5.0, 2026-11-19                  |
|  [26]   | Kamal `server bootstrap` | Ruby program       | MIT          | `v2.12.0`, 2026-06-18              |
|  [27]   | `docker-install`         | Shell script       | Apache-2.0   | No releases, pushed 2026-11-06     |

[COVERS]:
- NixOS: Whole system from one evaluated configuration
- `nixos-anywhere`: NixOS onto any reachable Linux host over SSH
- `disko`: Disk layout declared in Nix, applied at install
- `comin`: Machine pulls its NixOS configuration from Git
- `deploy-rs`: Push of Nix profiles with rollback on lost SSH
- `colmena`: Parallel push of NixOS to a fleet
- `system-manager`: NixOS modules on Ubuntu and other Linux
- Clan: Nix fleet framework: machines, secrets, VPN
- `cloud-init`: First-boot user, keys, files, commands
- Ansible: Push of idempotent modules over SSH
- `pyinfra`: Push of operations as Python over SSH
- Salt: Agent states under a master
- `mgmt`: Event-driven convergence of a resource graph
- Talos Linux: Immutable OS for Kubernetes, API alone, no SSH
- Omni: Talos fleet management
- Flatcar: Image OS, A/B updates, Ignition at first boot
- Ignition: First-boot disks, files, units from JSON
- Butane: YAML to Ignition JSON
- `bootc`: OS shipped and updated as an OCI image
- Kairos: Image OS built from container images
- Bottlerocket: Container host OS with an API for settings
- `mkosi`: OS images from distribution packages
- `comtrya`: Manifests of packages, files, commands
- Rustible: Ansible-style playbooks as Rust code
- OpenVox: Puppet's community fork
- Kamal `server bootstrap`: Docker installed on each host
- `docker-install`: Docker's convenience script

[ACTIVITY]:
- NixOS: Maintained
- `nixos-anywhere`: Maintained, pushed 2026-11-25
- `disko`: Maintained
- `comin`: Maintained
- `deploy-rs`: Maintained
- `colmena`: Maintained, moved to `nix-community`
- `system-manager`: Maintained
- Clan: Maintained, pushed 2026-11-23
- `cloud-init`: Maintained
- Ansible: Maintained
- `pyinfra`: Maintained
- Salt: Maintained
- `mgmt`: Maintained
- Talos Linux: Maintained, v1.15.0-beta.1 2026-11-26
- Omni: Maintained
- Flatcar: Maintained
- Ignition: Maintained
- Butane: Archived
- `bootc`: Maintained
- Kairos: Maintained
- Bottlerocket: Maintained
- `mkosi`: Maintained
- `comtrya`: Maintained
- Rustible: New, 20 stars
- OpenVox: Maintained
- Kamal `server bootstrap`: Maintained
- `docker-install`: Maintained

Mechanism, source worth mining, and whether Zirbana runs it as is:
- [01]:
  - Mechanism: Configuration evaluated to one store path, switched as a numbered generation
  - Worth mining: Unit diff of old and new generation: `nixpkgs` `pkgs/by-name/sw/switch-to-configuration-ng/src/main.rs`, in Rust
  - Run as is: No
- [02]:
  - Mechanism: `kexec` into an installer image, disko partitions, install, reboot
  - Worth mining: Facts read before acting, phases split: `src/nixos-anywhere.sh`, `src/get-facts.sh`
  - Run as is: No
- [03]:
  - Mechanism: Declared disk tree turned into partition and format commands
  - Worth mining: Disk layout as a typed tree: `lib/` of `nix-community/disko`
  - Run as is: No
- [04]:
  - Mechanism: Daemon polls Git, builds, switches, keeps generations, testing branches first
  - Worth mining: Pull loop and generation store: `internal/manager/manager.go`, `internal/fetcher/git.go`, `internal/store/generation.go`
  - Run as is: No
- [05]:
  - Mechanism: Activation waits for a new SSH login to confirm, else rolls back
  - Worth mining: Confirmed activation: `src/bin/activate.rs`, `src/deploy.rs`
  - Run as is: No
- [06]:
  - Mechanism: Nix evaluates every node, builds, copies closures, activates in parallel
  - Worth mining: Job graph and progress per node: `src/job.rs`, `src/nix/`, `src/command/apply.rs`
  - Run as is: No
- [07]:
  - Mechanism: Rust engine writes `/etc` files and systemd units and records what it owns
  - Worth mining: Owned-file register and unit activation: `crates/system-manager-engine/src/activate/etc_files.rs`, `activate/services.rs`, `register.rs`
  - Run as is: No
- [08]:
  - Mechanism: Nix flake per fleet with generated machine facts and secret vars
  - Worth mining: Unresolved: source mirror at `git.clan.lol` not read
  - Run as is: No
- [09]:
  - Mechanism: Datasource read at boot, modules run once per instance id
  - Worth mining: Per-instance once semantics: `cloudinit/stages.py`, `cloudinit/config/cc_ssh.py`, `cc_write_files.py`
  - Run as is: Yes
- [10]:
  - Mechanism: Module copied and run per task, each returning `changed`, check and diff modes
  - Worth mining: Task result contract: `lib/ansible/executor/task_executor.py`, `lib/ansible/modules/systemd_service.py`
  - Run as is: No
- [11]:
  - Mechanism: Facts gathered first, operations yield commands, diff shown before execution
  - Worth mining: Two-phase plan over facts: `src/pyinfra/api/operation.py`, `api/state.py`, `facts/systemd.py`
  - Run as is: No
- [12]:
  - Mechanism: Minion applies states with requisites ordered into a graph
  - Worth mining: Requisite ordering: `salt/state.py`
  - Run as is: No
- [13]:
  - Mechanism: Each resource watches its own events and converges at once, graph in parallel
  - Worth mining: Watch-driven convergence: `engine/graph/engine.go`, `engine/graph/state.go`, `engine/resources/svc.go`, `file.go`
  - Run as is: No
- [14]:
  - Mechanism: Machine config as one typed document, COSI controllers reconcile resources
  - Worth mining: Typed config with strategic patches: `pkg/machinery/config/configpatcher/strategic.go`, `internal/app/machined/pkg/controllers/config/`
  - Run as is: No
- [15]:
  - Mechanism: Talos machines joined to a service that holds their configuration
  - Worth mining: Not read: source license unread
  - Run as is: No
- [16]:
  - Mechanism: Read-only `/usr`, A/B partitions, update engine swaps on reboot
  - Worth mining: Not read: `flatcar/scripts` builds images
  - Run as is: No
- [17]:
  - Mechanism: Runs once in initramfs: fetch config, disks, files, units
  - Worth mining: Stage order: `internal/exec/engine.go`, `internal/exec/stages/files/files.go`
  - Run as is: No
- [18]:
  - Mechanism: Typed YAML lowered to Ignition JSON
  - Worth mining: None: archived
  - Run as is: No
- [19]:
  - Mechanism: OCI image pulled into an ostree or composefs deployment, booted next
  - Worth mining: Image to deployment: `crates/lib/src/deploy.rs`, `install.rs`, `spec.rs`
  - Run as is: No
- [20]:
  - Mechanism: Image built from a container image, applied A/B
  - Worth mining: Not read
  - Run as is: No
- [21]:
  - Mechanism: Settings held by an API server, rendered into config files by templates
  - Worth mining: Settings API: `sources/api/`
  - Run as is: No
- [22]:
  - Mechanism: Packages and files assembled into a disk or directory image
  - Worth mining: Not read
  - Run as is: No
- [23]:
  - Mechanism: YAML manifests of actions with dependency ordering
  - Worth mining: Not read: YAML manifests
  - Run as is: No
- [24]:
  - Mechanism: Typed Rust playbooks compiled and run over SSH
  - Worth mining: Not read: too young
  - Run as is: No
- [25]:
  - Mechanism: Agent applies a catalog compiled by a server
  - Worth mining: None
  - Run as is: No
- [26]:
  - Mechanism: `get.docker.com` over SSH, then Docker group
  - Worth mining: `lib/kamal/cli/server.rb`
  - Run as is: No
- [27]:
  - Mechanism: Distribution detection, Docker's package repository, pinned `--version`
  - Worth mining: Already run by the engine at a pinned commit
  - Run as is: Yes

Best ideas to take:
- Confirmed activation, rollback when the deploying side never confirms (deploy-rs)
- Unit diff of old and new unit files into stop, start, restart, and reload sets, in Rust (NixOS `switch-to-configuration-ng`)
- Register of every file and unit the engine wrote, so removal deletes exactly those (system-manager)
- Facts gathered before a plan and shown as a diff before any command (pyinfra)
- Pull of a configuration by the machine itself, with a testing branch run before the main one (comin)
- One typed machine document patched by structured patches, never a template (Talos)
- Watch-driven convergence of a resource the moment it drifts (mgmt)
- Phases split into facts, validation, install, and upgrade, each its own step (nixos-anywhere, and k0sctl in [03])

What every peer gets wrong or lacks:
- None places containers, parts, and daemons from one definition: each manages a host and nothing on it
- Nix peers require Nix on the host and in the person's head, and a Mac guest takes NixOS or nix-darwin apart
- Ansible, pyinfra, Salt, and comtrya keep no record of what they own, so a removed task leaves its file
- Image OSes (Talos, Flatcar, bootc, Bottlerocket) refuse a rented vendor's stock Debian image, and Zirbana's baseline starts from one
- No peer reads drift on a schedule and reports it as a plan, mgmt aside, which converges with no plan to show

Deep-mining pass reads:
- `NixOS/nixpkgs` `pkgs/by-name/sw/switch-to-configuration-ng/src/main.rs`
- `serokell/deploy-rs` `src/bin/activate.rs`, `src/deploy.rs`
- `numtide/system-manager` `crates/system-manager-engine/src/activate/`, `register.rs`, `systemd/manager.rs`
- `pyinfra-dev/pyinfra` `src/pyinfra/api/operation.py`, `src/pyinfra/api/state.py`
- `nlewo/comin` `internal/manager/`, `internal/store/`
- `siderolabs/talos` `pkg/machinery/config/configpatcher/`, `internal/app/machined/pkg/controllers/config/`
- `purpleidea/mgmt` `engine/graph/`

Strongest peer: NixOS with deploy-rs and system-manager for the activation design, none of them a dependency. Zirbana's own work: one SSH converge path from a stock Debian image to Docker, Git, the store filesystem, the tailnet join, the `tend` timer, and units, with a register of owned files and a confirmed switch. Reshapes `crates/drivers/src/machine.rs` and `crates/planner/src/machine.rs` (four steps today, no owned-file register, no confirmation), and phase [07] row S4 and the baseline of DESIGN section 16.3.

## [02]-[CONTAINERS_WITHOUT_A_CLUSTER]

Peers that place containers on a company's own servers with no Kubernetes:

| [INDEX] | [PEER]              | [FORM]             | [LICENSE]   | [RELEASE]                      | [ACTIVITY]                                   |
| :-----: | :------------------ | :----------------- | :---------- | :----------------------------- | :------------------------------------------- |
|  [01]   | Kamal               | Ruby program       | MIT         | `v2.12.0`, 2026-06-18          | Maintained                                   |
|  [02]   | `kamal-proxy`       | Go program         | MIT         | `v0.10.3`, tagged 2026-11-16   | Maintained                                   |
|  [03]   | Uncloud             | Go daemon and CLI  | Apache-2.0  | `v0.22.0`, 2026-11-06          | Maintained                                   |
|  [04]   | Coolify             | PHP service        | Apache-2.0  | `v4.7.10`, 2026-11-28          | Maintained, v5 unreleased                    |
|  [05]   | Dokploy             | TypeScript service | NOASSERTION | `v0.31.4`, 2026-11-17          | Maintained                                   |
|  [06]   | CapRover            | TypeScript service | NOASSERTION | `v1.16.1`, 2026-11-18          | Maintained                                   |
|  [07]   | Dokku               | Go and shell       | MIT         | `v0.38.34`, 2026-10-30         | Maintained                                   |
|  [08]   | Docker Compose      | Go program         | Apache-2.0  | `v5.8.1`, 2026-11-27           | Maintained                                   |
|  [09]   | Swarm mode          | Go, inside Docker  | Apache-2.0  | SwarmKit v2.1.2, 2026-04-23    | Maintained in Moby, Mirantis support to 2030 |
|  [10]   | Nomad               | Go program         | NOASSERTION | `v2.1.1`, 2026-10-29           | Maintained, BUSL                             |
|  [11]   | Podman Quadlet      | Go generator       | Apache-2.0  | Podman v6.2.1, 2026-11-24      | Maintained, org `podman-container-tools`     |
|  [12]   | Aspire              | C# library         | MIT         | `v17.0.0`, 2026-11-18          | Maintained                                   |
|  [13]   | `aspire-ssh-deploy` | C# library         | None read   | No releases, pushed 2026-05-06 | Personal project of an Aspire lead           |
|  [14]   | Alchemy `docker`    | TypeScript library | Apache-2.0  | `v2.0.0-beta.87`, 2026-11-12   | Maintained                                   |
|  [15]   | Komodo              | Rust service       | GPL-3.0     | `v2.3.4`, 2026-10-22           | Maintained                                   |
|  [16]   | Portainer           | TypeScript service | Zlib        | 2.45.4, 2026-11-18             | Maintained                                   |
|  [17]   | Dockge              | TypeScript service | MIT         | 1.5.0, 2025-03-30              | Pushed 2026-10-23, no release since          |
|  [18]   | Haloy               | Go program         | MIT         | `v0.1.0-beta.75`, 2026-11-26   | Maintained, beta                             |
|  [19]   | Disco               | Python service     | MIT         | `v0.35.0`, tagged 2026-11-06   | Maintained                                   |
|  [20]   | Orca                | Rust program       | AGPL-3.0    | `v0.3.2`, 2026-11-19           | New, 15 stars                                |
|  [21]   | Sidekick            | Go program         | GPL-3.0     | `v0.6.6`, 2024-10-24           | Dormant                                      |
|  [22]   | Piku                | Python program     | MIT         | `v1.0.0`, 2024-04-06           | Pushed 2026-09-04                            |
|  [23]   | Incus               | Go daemon          | Apache-2.0  | `v7.7.0`, 2026-11-27           | Maintained                                   |

[COVERS]:
- Kamal: Apps and accessories on hosts by SSH
- `kamal-proxy`: Zero-downtime switch between app containers
- Uncloud: Compose across machines on a WireGuard mesh
- Coolify: Self-hosted PaaS with a dashboard
- Dokploy: PaaS on Swarm across servers
- CapRover: PaaS on Swarm with nginx
- Dokku: Heroku-style apps on one host, or on K3s
- Docker Compose: Project of containers on one daemon, local or SSH
- Swarm mode: Services across a Raft cluster of Docker daemons
- Nomad: Scheduler of jobs over agents
- Podman Quadlet: `.container` files turned into systemd units
- Aspire: App model published as a Compose file
- `aspire-ssh-deploy`: Aspire's Compose output deployed over SSH
- Alchemy `docker`: Containers, images, networks, Swarm as resources
- Komodo: Servers, stacks, builds, and Git sync of resources
- Portainer: Dashboard over Docker and agents
- Dockge: Compose stacks in a web UI
- Haloy: Deploys to own servers with an agent
- Disco: PaaS daemon on one or more servers
- Orca: Container and WebAssembly orchestrator, one binary
- Sidekick: VPS deploys with Traefik
- Piku: Git push deploys with no Docker
- Incus: System containers and VMs, OCI images among them

Mechanism, source worth mining, and whether Zirbana runs it as is:
- [01]:
  - Mechanism: Commands per host over SSH, a lock file per deploy, registry on the deploying computer by remote forward
  - Worth mining: `lib/kamal/cli/build/port_forwarding.rb`, `lib/kamal/commands/builder/remote.rb`, `lib/kamal/cli/healthcheck/barrier.rb`, `lib/kamal/cli/lock.rb`
  - Run as is: No
- [02]:
  - Mechanism: Proxy holds a target per service, health-gates a new one, drains the old
  - Worth mining: `internal/server/rollout_controller.go`, `load_balancer.go`, `pause_controller.go`, `health_check.go`
  - Run as is: No
- [03]:
  - Mechanism: Daemon per machine, cluster state in Corrosion's gossiped CRDT SQLite, client plans a deploy against running containers
  - Worth mining: `pkg/client/deploy/scheduler/`, `pkg/client/deploy/strategy.go`, `internal/corrosion/`, `internal/machine/network/mtu.go`, `internal/machine/cluster/ipam.go`
  - Run as is: No
- [04]:
  - Mechanism: Laravel control plane runs SSH commands per server, polls container status
  - Worth mining: `app/Actions/Server/ValidateServer.php`, `app/Actions/Server/InstallDocker.php`, `app/Jobs/ApplicationDeploymentJob.php`
  - Run as is: No
- [05]:
  - Mechanism: Swarm initialised on every server, services start first, Traefik in front
  - Worth mining: `packages/server/src/setup/server-setup.ts`, `packages/server/src/utils/builders/`
  - Run as is: No
- [06]:
  - Mechanism: Swarm services with an nginx front, one leader holds state
  - Worth mining: `src/docker/DockerApi.ts`
  - Run as is: No
- [07]:
  - Mechanism: Plugin triggers chain builder, scheduler, and proxy, one scheduler for K3s
  - Worth mining: `plugins/scheduler-k3s/`, `plugins/scheduler-docker-local/`
  - Run as is: No
- [08]:
  - Mechanism: Observed state read by labels, pure reconcile to a plan, executor runs it, hash label per object
  - Worth mining: `pkg/compose/reconcile.go`, `pkg/compose/observed_state.go`, `pkg/compose/executor.go`, `internal/planning/plan.go`, `internal/confighash/hash.go`
  - Run as is: No
- [09]:
  - Mechanism: Managers hold Raft log, orchestrators reconcile tasks, scheduler places, dispatcher sends
  - Worth mining: `manager/orchestrator/replicated/`, `manager/scheduler/scheduler.go`, `manager/allocator/`
  - Run as is: No
- [10]:
  - Mechanism: Evaluations turned into plans, plan applier checks against the latest state
  - Worth mining: `scheduler/generic_sched.go`, `scheduler/reconciler/`, `nomad/plan_apply.go`, `client/allocrunner/alloc_runner_hooks.go`
  - Run as is: No
- [11]:
  - Mechanism: `systemd` generator reads unit-like files and writes `podman run` units
  - Worth mining: `pkg/systemd/quadlet/quadlet.go`, `cmd/quadlet/main.go`
  - Run as is: No
- [12]:
  - Mechanism: Resource graph of the app host lowered to `docker-compose.yaml` and `.env`
  - Worth mining: `src/Aspire.Hosting.Docker/DockerComposeEnvironmentResource.cs`
  - Run as is: No
- [13]:
  - Mechanism: Compose files copied over SSH, `docker compose up` run there
  - Worth mining: `src/Aspire.Hosting.Docker.SshDeploy/`
  - Run as is: No
- [14]:
  - Mechanism: Effect resources with a build plan and a build hash per image
  - Worth mining: `packages/docker/src/BuildPlan.ts`, `BuildHash.ts`, `Container.ts`, `Swarm.ts`
  - Run as is: No
- [15]:
  - Mechanism: Core service and a Periphery agent per server, TOML resources synced from Git with a diff
  - Worth mining: `bin/core/src/sync/`, `bin/periphery/src/api/compose.rs`, `bin/periphery/src/api/container/run.rs`
  - Run as is: No
- [16]:
  - Mechanism: Agent per host reports to a central UI
  - Worth mining: None
  - Run as is: No
- [17]:
  - Mechanism: Compose files edited in a UI
  - Worth mining: None
  - Run as is: No
- [18]:
  - Mechanism: Agent per server receives deploys, proxy in front
  - Worth mining: Not read
  - Run as is: No
- [19]:
  - Mechanism: Daemon builds and runs projects, Caddy in front
  - Worth mining: Not read
  - Run as is: No
- [20]:
  - Mechanism: Raft by `openraft` over `redb`, containers by `bollard`
  - Worth mining: `crates/` of `mighty840/orca`: too young for design weight
  - Run as is: No
- [21]:
  - Mechanism: One VPS bootstrapped with Traefik
  - Worth mining: None: dormant
  - Run as is: No
- [22]:
  - Mechanism: Git hook runs a Procfile under uWSGI and nginx
  - Worth mining: None
  - Run as is: No
- [23]:
  - Mechanism: OCI image unpacked into a system container
  - Worth mining: `internal/server/instance/oci.go`, `client/oci.go`
  - Run as is: No

Docker Engine is the one runtime of the category Zirbana runs as is, through `bollard`, and every row above is an approach over it.

Best ideas to take:
- Pure reconcile of observed and desired state into a plan, then an executor, with networks and volumes recreated through their consumers (Compose v5)
- Registry on the deploying computer reached by an SSH remote forward, so no vendor registry exists (Kamal, Zirbana already)
- Rollout per service: stop-first where a host port or a single-holder volume forbids a second copy, start-first elsewhere (Uncloud)
- Health barrier: a role waits until its first host passes before the rest start (Kamal)
- Plan applier that refuses a plan made against stale state (Nomad)
- Desired resources in Git compared with live ones and listed as pending changes (Komodo)
- Machine-to-machine mesh with MTU found per path (Uncloud)

What every peer gets wrong or lacks:
- Every peer takes YAML, TOML, or a dashboard, none a typed definition in the consumer's language
- None holds a part's whole life: version, shares, backup, restore, and major upgrade
- None reads drift on a schedule and reports it as a plan, Komodo's sync aside, which runs on a push or a click
- Swarm-based peers (Dokploy, CapRover) require a registry for a second server and inherit Swarm's maintenance state
- None grows the same rows from one machine to K3s, Dokku aside, whose K3s scheduler takes its own configuration

Deep-mining pass reads:
- `docker/compose` `pkg/compose/reconcile.go`, `observed_state.go`, `executor.go`, `internal/planning/plan.go`, `internal/confighash/hash.go`
- `psviderski/uncloud` `pkg/client/deploy/`, `internal/machine/network/`, `internal/corrosion/`
- `basecamp/kamal` `lib/kamal/cli/build/port_forwarding.rb`, `lib/kamal/cli/healthcheck/`, `lib/kamal/cli/lock.rb`
- `basecamp/kamal-proxy` `internal/server/rollout_controller.go`
- `hashicorp/nomad` `nomad/plan_apply.go`, `scheduler/reconciler/`
- `moghtech/komodo` `bin/core/src/sync/`

Strongest peer: Docker Compose v5 for the planning design and Uncloud for the multi-machine one. Zirbana's own work: one plan over every machine of an environment from typed rows, placement the plan derives and records, and parts with their whole life. Reshapes `crates/planner/src/docker.rs` and `crates/planner/src/plan.rs`, whose label-and-hash model follows Compose v4's, against Compose v5's split of observed state, reconcile, and executor; and phase [07] rows S5 and S13.

## [03]-[CLUSTERS]

Kubernetes distributions, their bootstrap tools, Rust clients, upgrade controllers, and Gateway API implementations:

| [INDEX] | [PEER]                      | [FORM]           | [LICENSE]       | [RELEASE]                        | [ACTIVITY]                         |
| :-----: | :-------------------------- | :--------------- | :-------------- | :------------------------------- | :--------------------------------- |
|  [01]   | K3s                         | Go program       | Apache-2.0      | `v1.37.2+k3s1`, 2026-11-03       | Maintained, v1.37.3-rc1 2026-11-25 |
|  [02]   | `k0s`                       | Go program       | NOASSERTION     | `v1.37.2+k0s.1`, 2026-11-06      | Maintained                         |
|  [03]   | `k0sctl`                    | Go program       | NOASSERTION     | `v0.34.0`, 2026-11-27            | Maintained                         |
|  [04]   | Talos Linux                 | Go OS            | MPL-2.0         | `v1.14.7`, 2026-11-24            | Maintained                         |
|  [05]   | RKE2                        | Go program       | Apache-2.0      | `v1.36.6+rke2r2`, 2026-11-20     | Maintained, v1.37.3-rc1 2026-11-27 |
|  [06]   | MicroK8s                    | Snap             | Apache-2.0      | `v1.36`, 2026-05-25              | Maintained                         |
|  [07]   | Canonical Kubernetes        | Snap             | GPL-3.0         | No GitHub releases               | Pushed 2026-11-30                  |
|  [08]   | `kube-rs`                   | Rust crate       | Apache-2.0      | `kube` 5.2.0, 2026-11-24         | Maintained                         |
|  [09]   | `k8s-openapi`               | Rust crate       | Apache-2.0      | `v0.29.0`, 2026-10-28            | Maintained                         |
|  [10]   | `k3sup`                     | Go program       | NOASSERTION     | 0.13.14, 2026-10-23              | Maintained                         |
|  [11]   | `hetzner-k3s`               | Crystal program  | MIT             | `v2.18.1`, 2026-11-27            | Maintained                         |
|  [12]   | `kube-hetzner`              | Terraform module | MIT             | `v3.2.1`, 2026-09-09             | Maintained                         |
|  [13]   | Kubespray                   | Ansible          | Apache-2.0      | `v2.32.0`, 2026-09-22            | Maintained                         |
|  [14]   | Cluster API                 | Go controllers   | Apache-2.0      | `v1.15.0-rc.0`, 2026-11-24       | Maintained                         |
|  [15]   | `system-upgrade-controller` | Go controller    | Apache-2.0      | `v0.21.1`, 2026-11-14            | Maintained                         |
|  [16]   | `k3d`, vcluster, Kamaji     | Go programs      | MIT, Apache-2.0 | `v5.9.0`, v0.38.0, 26.11.5-edge  | Maintained                         |
|  [17]   | Gateway API                 | CRDs             | Apache-2.0      | `v1.7.0`, 2026-10-29             | Maintained                         |
|  [18]   | Traefik                     | Go program       | MIT             | `v3.8.0`, 2026-11-23             | Maintained                         |
|  [19]   | Envoy Gateway               | Go controller    | Apache-2.0      | `v1.10.0`, 2026-11-06            | Maintained                         |
|  [20]   | Cilium                      | Go agent         | Apache-2.0      | `v1.20.5`, 2026-11-17            | Maintained                         |
|  [21]   | Istio                       | Go controller    | Apache-2.0      | 1.32.0, 2026-11-09               | Maintained                         |
|  [22]   | NGINX Gateway Fabric        | Go controller    | Apache-2.0      | `v2.9.1`, 2026-11-23             | Maintained                         |
|  [23]   | `kgateway`                  | Go controller    | Apache-2.0      | `v2.5.2`, 2026-11-13             | Maintained                         |
|  [24]   | Contour                     | Go controller    | Apache-2.0      | `v1.33.8`, 2026-10-31            | Maintained                         |
|  [25]   | HAProxy, Kong controllers   | Go controllers   | Apache-2.0      | `v3.4.1`, v3.5.15                | Maintained                         |
|  [26]   | `agentgateway`              | Rust program     | Apache-2.0      | `v1.7.0`, 2026-10-27             | Maintained                         |
|  [27]   | `ingress-nginx`             | Go controller    | Apache-2.0      | `controller-v1.15.1`, 2026-03-19 | Archived, retired March 2026       |
|  [28]   | `local-path-provisioner`    | Go controller    | Apache-2.0      | `v0.0.37`, 2026-08-05            | Maintained                         |

[COVERS]:
- K3s: Kubernetes in one binary, embedded etcd
- `k0s`: Kubernetes in one binary, Autopilot upgrades
- `k0sctl`: `k0s` clusters over SSH from one file
- Talos Linux: Kubernetes nodes as an API-only OS
- RKE2: Hardened distribution, static pods
- MicroK8s: Snap-packaged Kubernetes
- Canonical Kubernetes: Snap successor of MicroK8s
- `kube-rs`: Kubernetes client and controller runtime
- `k8s-openapi`: Generated Kubernetes API types
- `k3sup`: K3s installed and joined over SSH
- `hetzner-k3s`: K3s clusters on Hetzner with node pools
- `kube-hetzner`: K3s on Hetzner through Terraform
- Kubespray: Kubernetes through Ansible
- Cluster API: Clusters and machines as Kubernetes objects
- `system-upgrade-controller`: Node upgrades from a `Plan` object
- `k3d`, vcluster, Kamaji: K3s in Docker, virtual clusters, hosted control planes
- Gateway API: Standard of routes in Kubernetes
- Traefik: Proxy with a Gateway API provider
- Envoy Gateway: Gateway API over Envoy
- Cilium: CNI with a Gateway API implementation
- Istio: Mesh with a Gateway API implementation
- NGINX Gateway Fabric: Gateway API over NGINX
- `kgateway`: Gateway API over Envoy
- Contour: Gateway API over Envoy
- HAProxy, Kong controllers: Gateway API over HAProxy and Kong
- `agentgateway`: Gateway API and agent traffic proxy
- `ingress-nginx`: Ingress controller
- `local-path-provisioner`: Node-local volumes, bundled by K3s

Mechanism, source worth mining, and whether Zirbana runs it as is:
- [01]:
  - Mechanism: One process runs control plane and agent, Spegel as embedded registry, manifests folder applied
  - Worth mining: `pkg/spegel/`, `pkg/deploy/controller.go`, `pkg/etcd/snapshot/`, `pkg/etcd/s3/`, `pkg/agent/loadbalancer/`, `pkg/cluster/bootstrap.go`
  - Run as is: Yes
- [02]:
  - Mechanism: Autopilot plans upgrades as objects, applier keeps a manifest stack
  - Worth mining: `pkg/autopilot/`, `pkg/applier/stack.go`
  - Run as is: No
- [03]:
  - Mechanism: Phases over SSH: connect, gather facts, validate, download, install, upgrade
  - Worth mining: `phase/gather_facts.go`, `phase/validate_hosts.go`, `phase/upgrade_controllers.go`, `configurer/linux/debian.go`
  - Run as is: No
- [04]:
  - Mechanism: `talosctl apply-config` sends a typed document the node reconciles
  - Worth mining: `cmd/talosctl/cmd/talos/apply-config.go`, `cmd/talosctl/cmd/talos/upgrade.go`
  - Run as is: No
- [05]:
  - Mechanism: Control plane as static pods from templates
  - Worth mining: `pkg/podtemplate/`
  - Run as is: No
- [06]:
  - Mechanism: Snap with add-ons
  - Worth mining: None
  - Run as is: No
- [07]:
  - Mechanism: Snap with built-in features
  - Worth mining: None
  - Run as is: No
- [08]:
  - Mechanism: Typed client, watchers, reflector store, server-side apply by `Patch::Apply`
  - Worth mining: `kube-client/src/client/mod.rs`, `kube-core/src/params.rs`, `kube-runtime/src/reflector/store.rs`
  - Run as is: Library
- [09]:
  - Mechanism: Types generated from the API's OpenAPI, one feature per Kubernetes minor
  - Worth mining: Generator of `Arnavion/k8s-openapi`
  - Run as is: Library
- [10]:
  - Mechanism: Install script run over SSH, token read back, agents joined
  - Worth mining: `cmd/install.go`, `cmd/join.go`, `cmd/plan.go`
  - Run as is: No
- [11]:
  - Mechanism: Vendor resources created, K3s installed, node pools reconciled
  - Worth mining: `src/cluster/create.cr`, `src/cluster/node_pool_reconciler.cr`, `src/cluster/upgrade.cr`
  - Run as is: No
- [12]:
  - Mechanism: Terraform resources with MicroOS nodes
  - Worth mining: None: Terraform
  - Run as is: No
- [13]:
  - Mechanism: Ansible roles per component
  - Worth mining: None
  - Run as is: No
- [14]:
  - Mechanism: Machine and cluster as objects reconciled by providers
  - Worth mining: Machine lifecycle objects, not read
  - Run as is: No
- [15]:
  - Mechanism: `Plan` selects nodes, a Job per node cordons, upgrades, uncordons, concurrency bound
  - Worth mining: `pkg/upgrade/plan/plan.go`, `pkg/upgrade/handle_upgrade.go`, `pkg/upgrade/job/job.go`
  - Run as is: No
- [16]:
  - Mechanism: Nodes as Docker containers, clusters inside a namespace, control planes as pods
  - Worth mining: None for production
  - Run as is: No
- [17]:
  - Mechanism: Gateway, HTTPRoute, and policy objects
  - Worth mining: Conformance profiles of `kubernetes-sigs/gateway-api`
  - Run as is: Yes
- [18]:
  - Mechanism: Providers read routes from files, Docker labels, and Gateway API
  - Worth mining: Run already as the reverse proxy part
  - Run as is: Yes
- [19]:
  - Mechanism: Controller translates routes into Envoy xDS
  - Worth mining: Not read
  - Run as is: No
- [20]:
  - Mechanism: eBPF datapath, Envoy for routes
  - Worth mining: Not read
  - Run as is: No
- [21]:
  - Mechanism: Mesh control plane
  - Worth mining: None
  - Run as is: No
- [22]:
  - Mechanism: Controller writes NGINX configuration
  - Worth mining: Not read
  - Run as is: No
- [23]:
  - Mechanism: Controller on Envoy
  - Worth mining: Not read
  - Run as is: No
- [24]:
  - Mechanism: Controller on Envoy
  - Worth mining: Not read
  - Run as is: No
- [25]:
  - Mechanism: Controllers on HAProxy and Kong
  - Worth mining: None
  - Run as is: No
- [26]:
  - Mechanism: Rust proxy for routes, MCP, and agent traffic
  - Worth mining: Not read
  - Run as is: No
- [27]:
  - Mechanism: Ingress objects into NGINX configuration
  - Worth mining: None: retired
  - Run as is: No
- [28]:
  - Mechanism: Host path volumes created per claim
  - Worth mining: None: Zirbana binds local PersistentVolumes itself
  - Run as is: No

Best ideas to take:
- Facts, validation, install, and upgrade as separate phases over SSH, a configurer per distribution (k0sctl)
- Node upgrade as a plan: select nodes, cordon, upgrade, uncordon, at a stated concurrency (system-upgrade-controller)
- Registry with no registry: nodes serve each other's images by content address (K3s with Spegel)
- Client-side load balancer on each agent over every server address, so no virtual address is needed (K3s `pkg/agent/loadbalancer`)
- Server-side apply under one field manager, reflector store as the read of live objects (kube-rs)
- Node pools reconciled to a count, created and removed at the vendor (hetzner-k3s)

What every peer gets wrong or lacks:
- None moves the same rows from containers on machines to a cluster: every peer starts from a cluster
- Bootstrap tools stop after the cluster: workloads, parts, routes, and backups are the consumer's YAML or Helm
- Distribution upgrades run apart from the definition (Autopilot, system-upgrade-controller), so a plan never shows them
- No distribution places a stateful part on a recorded node with its claim, each taking a storage class

Deep-mining pass reads:
- `k0sproject/k0sctl` `phase/`, `configurer/linux/`
- `rancher/system-upgrade-controller` `pkg/upgrade/`
- `k3s-io/k3s` `pkg/spegel/`, `pkg/agent/loadbalancer/`, `pkg/etcd/`, `pkg/deploy/controller.go`
- `kube-rs/kube` `kube-client/src/client/`, `kube-runtime/src/reflector/`
- `vitobotta/hetzner-k3s` `src/cluster/`

Strongest peer: K3s, which Zirbana runs as is, with kube-rs linked. Zirbana's own work: the cluster form of every row and member, placement on recorded nodes, K3s installed and upgraded as steps of the plan, and Gateway API routes generated from route rows. Reshapes phase [11], the `cluster` driver of ARCHITECTURE section 02.2 (no crate yet), and DESIGN sections 16.4 and 16.5, which gain a staged node upgrade and an agent load balancer view.

## [04]-[MAC_RUNTIME]

Linux runtimes on a Mac developer computer, and whether a library form exists:

| [INDEX] | [PEER]                 | [FORM]              | [LICENSE]       | [RELEASE]                      |
| :-----: | :--------------------- | :------------------ | :-------------- | :----------------------------- |
|  [01]   | Lima                   | Go program          | Apache-2.0      | `v2.3.0`, 2026-11-06           |
|  [02]   | Colima                 | Go program          | MIT             | `v0.10.3`, 2026-06-04          |
|  [03]   | OrbStack               | Closed program      | Proprietary     | 2.2.5, 2026-10-23              |
|  [04]   | Apple `container`      | Swift program       | Apache-2.0      | 1.7.1, 2026-11-06              |
|  [05]   | Containerization       | Swift library       | Apache-2.0      | 0.33.3, 2026-06-01, prerelease |
|  [06]   | Podman machine         | Go program          | Apache-2.0      | `v6.2.1`, 2026-11-24           |
|  [07]   | Docker Desktop         | Closed program      | Proprietary     | 4.100.1, 2026-11-23            |
|  [08]   | Rancher Desktop        | TypeScript app      | Apache-2.0      | `v1.25.0`, 2026-11-05          |
|  [09]   | Finch                  | Go program          | Apache-2.0      | `v1.19.0`, 2026-09-16          |
|  [10]   | `libkrun`              | Rust library, C API | Apache-2.0      | `v1.19.8`, 2026-11-06          |
|  [11]   | `krunkit`              | Rust program        | Apache-2.0      | `v1.3.2`, 2026-07-03           |
|  [12]   | `vfkit`, `Code-Hex/vz` | Go program, library | Apache-2.0, MIT | `v0.6.4`, v3.8.0               |
|  [13]   | `objc2-virtualization` | Rust crate          | NOASSERTION     | 0.3.2, 2025-10-04              |
|  [14]   | `microsandbox`         | Rust program        | Apache-2.0      | `v0.8.3`, 2026-11-26           |
|  [15]   | Tart                   | Swift program       | NOASSERTION     | 2.42.0, 2026-11-17             |
|  [16]   | Multipass              | C++ program         | GPL-3.0         | `v1.17.2`, 2026-11-18          |
|  [17]   | Podman Desktop         | TypeScript app      | Apache-2.0      | `v1.31.0`, 2026-11-18          |

[COVERS]:
- Lima: Linux guests on Apple's Virtualization framework
- Colima: Docker in a Lima guest, a profile per runtime
- OrbStack: Docker and Linux machines on one shared kernel
- Apple `container`: Lightweight VM per Linux container
- Containerization: Apple's Swift package under `container`
- Podman machine: Podman in a guest by `applehv` or `libkrun`
- Docker Desktop: Docker's own Mac product
- Rancher Desktop: Lima guest with containerd or Docker and K3s
- Finch: Lima guest with nerdctl
- `libkrun`: VMM as a library, Hypervisor framework on Mac
- `krunkit`: `libkrun` VMs from a command line
- `vfkit`, `Code-Hex/vz`: Virtualization framework from Go
- `objc2-virtualization`: Virtualization framework from Rust
- `microsandbox`: `libkrun` microVM sandboxes behind an API
- Tart: macOS and Linux VMs from OCI images
- Multipass: Ubuntu VMs
- Podman Desktop: UI over Podman machine

[ACTIVITY]:
- Lima: Maintained
- Colima: Pushed 2026-10-13
- OrbStack: Maintained
- Apple `container`: Maintained, macOS 26 and later
- Containerization: Maintained
- Podman machine: Maintained
- Docker Desktop: Maintained
- Rancher Desktop: Maintained
- Finch: Maintained
- `libkrun`: Maintained, org `libkrun`
- `krunkit`: Maintained
- `vfkit`, `Code-Hex/vz`: Maintained
- `objc2-virtualization`: Maintained, `madsmtm/objc2`
- `microsandbox`: Maintained
- Tart: Maintained, repository now `openai/tart`
- Multipass: Maintained
- Podman Desktop: Maintained

Mechanism, source worth mining, and whether Zirbana runs it as is:
- [01]:
  - Mechanism: Host agent per guest, guest agent reports listening ports, forwards over vsock
  - Worth mining: `pkg/hostagent/hostagent.go`, `pkg/guestagent/guestagent_linux.go`, `pkg/portfwd/`, `pkg/driver/vz/vm_darwin.go`, `pkg/cidata/cidata.go`
  - Run as is: Yes
- [02]:
  - Mechanism: Lima file per profile, Docker context written, inotify events sent into the guest
  - Worth mining: `environment/vm/lima/`, `environment/container/docker/daemon.go`, `daemon/process/inotify/`
  - Run as is: No
- [03]:
  - Mechanism: One VM, shared kernel, dynamic memory, a domain name per container
  - Worth mining: Closed: behavior alone
  - Run as is: No
- [04]:
  - Mechanism: VM per container, `vminitd` as PID 1, EXT4 written on the host
  - Worth mining: `Sources/Containerization/LinuxContainer.swift`, `VZVirtualMachineManager.swift`, `Vminitd.swift`, `vminitd/Sources/vminitd/`
  - Run as is: No
- [05]:
  - Mechanism: Same, and a Cloud Hypervisor manager for Linux hosts
  - Worth mining: `Sources/Containerization/CHVirtualMachineManager.swift`, `Sources/ContainerizationEXT4/`
  - Run as is: No
- [06]:
  - Mechanism: Guest through vfkit or krunkit, gvproxy for networking
  - Worth mining: `pkg/machine/` of `podman-container-tools/podman`, not read
  - Run as is: No
- [07]:
  - Mechanism: Closed VM with Docker Engine; 4.100 moves installs to the containerd image store
  - Worth mining: None
  - Run as is: No
- [08]:
  - Mechanism: Lima guest driven by an Electron app
  - Worth mining: None
  - Run as is: No
- [09]:
  - Mechanism: Lima guest with a fixed configuration
  - Worth mining: None
  - Run as is: No
- [10]:
  - Mechanism: VMM linked in process, virtio-fs and vsock devices
  - Worth mining: `src/vmm/src/builder.rs`, `src/devices/src/virtio/fs/`, `src/devices/src/virtio/vsock/`
  - Run as is: Library
- [11]:
  - Mechanism: `libkrun` from a command line, GPU by Venus
  - Worth mining: None beyond libkrun
  - Run as is: No
- [12]:
  - Mechanism: Virtualization framework bound to Go
  - Worth mining: None: Go
  - Run as is: No
- [13]:
  - Mechanism: Generated Objective-C bindings
  - Worth mining: `crates/objc2-virtualization` of `madsmtm/objc2`
  - Run as is: Library
- [14]:
  - Mechanism: `libkrun` guests per sandbox, image layers mounted
  - Worth mining: Not read
  - Run as is: No
- [15]:
  - Mechanism: VM images pushed and pulled as OCI artifacts
  - Worth mining: None
  - Run as is: No
- [16]:
  - Mechanism: Ubuntu images through QEMU or the framework
  - Worth mining: None
  - Run as is: No
- [17]:
  - Mechanism: UI
  - Worth mining: None
  - Run as is: No

Library forms that exist: Lima's Go packages (no stable API for another language), Apple's Containerization (Swift, macOS 26 and later), libkrun (Rust with a C API, its `krun-sys` crate at 1.10.1 of 2025-02-27), and `objc2-virtualization` (Rust bindings of Apple's framework). No Rust library runs Docker in a guest whole.

Best ideas to take:
- Guest agent that reports each listening port, so forwards follow what runs (Lima)
- File events of the Mac sent into the guest, so a watcher inside sees edits (Colima)
- Dynamic memory and a name per container on the Mac (OrbStack, behavior alone)
- PID 1 of the engine's own inside the guest (Apple's `vminitd`)

What every peer gets wrong or lacks:
- Each is configured by the person, and a project holds that setup in its README
- None is driven by a definition: sizes, Docker release, and start at login are a person's settings
- Products with a UI change a user's Docker on update: Docker Desktop 4.100 hides images on its switch to the containerd store

Deep-mining pass reads:
- `lima-vm/lima` `pkg/hostagent/`, `pkg/guestagent/`, `pkg/portfwd/`
- `abiosoft/colima` `daemon/process/inotify/`
- `apple/containerization` `Sources/Containerization/LinuxContainer.swift`, `vminitd/`
- `libkrun/libkrun` `src/vmm/src/builder.rs`

Strongest peer: Lima, which Zirbana runs as is. Zirbana's own work: the guest file, sizes, release, start at login, and restart as plan steps, already built. Linking libkrun or `objc2-virtualization` would replace `limactl` with a VMM in the engine's process, a trial owed before any ruling. Reshapes nothing built: `crates/drivers/src/docker/guest.rs` and `crates/planner/src/docker/guest.rs` hold Lima's form, which a trial ran with no Colima.

## [05]-[BUILDS_AND_IMAGES]

Image builders, BuildKit clients, image tools, distribution without a registry, and registries:

| [INDEX] | [PEER]                   | [FORM]          | [LICENSE]  | [RELEASE]                              |
| :-----: | :----------------------- | :-------------- | :--------- | :------------------------------------- |
|  [01]   | BuildKit                 | Go daemon       | Apache-2.0 | `v0.35.1`, 2026-11-19                  |
|  [02]   | `buildx`                 | Go program      | Apache-2.0 | `v0.39.1`, 2026-11-19                  |
|  [03]   | `bollard-buildkit-proto` | Rust crate      | Apache-2.0 | 0.9.2, with `bollard` v0.21.1          |
|  [04]   | `buildkit-client`        | Rust crate      | Apache-2.0 | 0.1.4, 2025-11-10                      |
|  [05]   | `buildkit-llb`           | Rust crate      | None read  | 0.2.0, 2020-03-04                      |
|  [06]   | Railpack                 | Go program      | MIT        | `v0.44.0`, 2026-11-26                  |
|  [07]   | Nixpacks                 | Rust program    | MIT        | `v1.41.0`, 2025-10-24                  |
|  [08]   | Cloud Native Buildpacks  | Go programs     | Apache-2.0 | `pack` v0.40.11, lifecycle v0.21.30    |
|  [09]   | `ko`                     | Go program      | Apache-2.0 | `v0.19.1`, 2026-06-29                  |
|  [10]   | Jib                      | Java plugin     | Apache-2.0 | Gradle v3.5.4, 2026-07-14              |
|  [11]   | .NET SDK containers      | C# in the SDK   | MIT        | With each .NET SDK                     |
|  [12]   | Depot                    | Go CLI, service | MIT        | `v2.103.33`, 2026-11-20                |
|  [13]   | Dagger                   | Go engine       | Apache-2.0 | `v0.21.12`, 2026-11-17                 |
|  [14]   | `nix2container`          | Nix and Go      | Apache-2.0 | `v1.1.0`, 2026-09-24                   |
|  [15]   | `rules_oci`, `rules_img` | Starlark and Go | Apache-2.0 | `v2.3.5`, v0.3.27                      |
|  [16]   | `apko`, melange          | Go programs     | Apache-2.0 | `v1.5.4`, v0.66.0                      |
|  [17]   | `buildah`                | Go program      | Apache-2.0 | `v1.46.1`, 2026-11-11                  |
|  [18]   | `kaniko`                 | Go program      | Apache-2.0 | Chainguard fork v1.25.24, 2026-11-18   |
|  [19]   | `werf`                   | Go program      | Apache-2.0 | `v3.13.1`, 2026-11-18, prerelease      |
|  [20]   | Earthly                  | Go program      | MPL-2.0    | `v0.8.16`, 2025-07-16                  |
|  [21]   | `cargo-chef`             | Rust program    | Apache-2.0 | `v0.1.78`, 2026-08-12                  |
|  [22]   | Image tools              | Go and Rust     | Apache-2.0 | See below                              |
|  [23]   | `unregistry`             | Go program      | Apache-2.0 | `v0.4.3`, 2026-06-12                   |
|  [24]   | Spegel                   | Go daemon       | MIT        | `v0.8.2`, 2026-11-25                   |
|  [25]   | Dragonfly, Kraken        | Go and Rust     | Apache-2.0 | `v2.5.4`, v0.1.37                      |
|  [26]   | `distribution`           | Go program      | Apache-2.0 | `v3.1.2`, 2026-09-24                   |
|  [27]   | `zot`                    | Go program      | Apache-2.0 | `v2.1.23`, 2026-11-02                  |
|  [28]   | Harbor                   | Go service      | Apache-2.0 | `v2.16.0`, 2026-11-10                  |
|  [29]   | Trow                     | Rust program    | Apache-2.0 | Tag v0.10.0, release v0.7.2 2025-02-21 |

[COVERS]:
- BuildKit: Build solver of Docker and others
- `buildx`: BuildKit client of Docker's CLI
- `bollard-buildkit-proto`: BuildKit's messages for Rust
- `buildkit-client`: BuildKit gRPC client with a session
- `buildkit-llb`: LLB graphs in Rust
- Railpack: Image from source with no build file
- Nixpacks: Same, over Nix
- Cloud Native Buildpacks: Detect, build, export, rebase
- `ko`: Go binary layered onto a base, no daemon
- Jib: Java build layered onto a base
- .NET SDK containers: `dotnet publish` to an image
- Depot: Hosted BuildKit builders
- Dagger: Engine over BuildKit, SDK per language
- `nix2container`: Image from a Nix closure, layers by popularity
- `rules_oci`, `rules_img`: Images in Bazel
- `apko`, melange: Image from APK packages, packages from YAML
- `buildah`: OCI builds with no daemon
- `kaniko`: Builds inside a container
- `werf`: Builds and deploys from Git under rules
- Earthly: Earthfile builds over BuildKit
- `cargo-chef`: Cargo dependency layer from a recipe
- Image tools: Copy, inspect, push, OCI layouts
- `unregistry`: Image pushed over SSH into a host's store
- Spegel: Nodes serve each other's images
- Dragonfly, Kraken: Peer-to-peer image distribution
- `distribution`: Reference OCI registry
- `zot`: OCI-native registry with sync and dedupe
- Harbor: Registry with projects, replication, scanning
- Trow: Registry in Rust

[ACTIVITY]:
- BuildKit: Maintained, Dockerfile 1.29.0
- `buildx`: Maintained
- `bollard-buildkit-proto`: Maintained
- `buildkit-client`: Pushed 2026-03-03, 12 stars
- `buildkit-llb`: Dead
- Railpack: Maintained
- Nixpacks: Maintenance mode, Railpack replaces
- Cloud Native Buildpacks: Maintained
- `ko`: Maintained
- Jib: Maintained
- .NET SDK containers: Maintained in `dotnet/sdk`
- Depot: Maintained
- Dagger: Maintained
- `nix2container`: Maintained
- `rules_oci`, `rules_img`: Maintained
- `apko`, melange: Maintained
- `buildah`: Maintained
- `kaniko`: Google's archived 2025-06, fork in maintenance
- `werf`: Maintained
- Earthly: Maintenance mode since 2025-04-16
- `cargo-chef`: Maintained
- Image tools: Maintained
- `unregistry`: Maintained
- Spegel: Maintained, inside K3s
- Dragonfly, Kraken: Maintained
- `distribution`: Maintained
- `zot`: Maintained
- Harbor: Maintained
- Trow: Pushed 2026-11-16

Image tools of row [22]: `go-containerregistry` v0.22.1 (2026-09-04), regclient v0.11.7 (2026-10-21), ORAS v1.4.0 (2026-11-17), skopeo v1.25.2 (2026-11-16), and in Rust `oci-client` 0.18.0 (2026-09-28), `oci-spec` v0.10.0 (2026-05-27, linked today), and `ocidir` v0.9.0 (2026-11-17, `bootc-dev/ocidir-rs`).

Mechanism, source worth mining, and whether Zirbana runs it as is:
- [01]:
  - Mechanism: Frontend lowers input to LLB, solver caches by content, exporters write images
  - Worth mining: `frontend/dockerfile/dockerfile2llb/convert.go`, `source/git/source.go`, `cache/remotecache/gha/gha.go`, `exporter/containerimage/export.go`, `solver/jobs.go`
  - Run as is: Yes
- [02]:
  - Mechanism: Client with drivers, bake files, sessions
  - Worth mining: None beyond BuildKit
  - Run as is: No
- [03]:
  - Mechanism: Generated prost messages
  - Worth mining: Linked today
  - Run as is: Library
- [04]:
  - Mechanism: Solve with a served session: auth, file sync
  - Worth mining: `src/session/auth.rs`, `src/builder.rs`, `src/client.rs` of `arcboxlabs/buildkit-client`
  - Run as is: No
- [05]:
  - Mechanism: LLB built in Rust
  - Worth mining: None: dead
  - Run as is: No
- [06]:
  - Mechanism: Providers detect, a plan of steps, layers, and caches is the middle form, LLB written from it, also a BuildKit frontend
  - Worth mining: `core/plan/plan.go`, `core/plan/step.go`, `core/plan/layer.go`, `core/generate/`, `buildkit/build_llb/build_graph.go`, `buildkit/frontend.go`
  - Run as is: No
- [07]:
  - Mechanism: Providers write a Nix and Dockerfile plan
  - Worth mining: `src/providers/` of `railwayapp/nixpacks`, superseded
  - Run as is: No
- [08]:
  - Mechanism: Detector, analyzer, restorer, builder, exporter phases; rebase swaps base layers
  - Worth mining: `phase/detector.go`, `phase/exporter.go`, `phase/rebaser.go`
  - Run as is: No
- [09]:
  - Mechanism: `go build` per platform, layer appended with go-containerregistry
  - Worth mining: `pkg/build/gobuild.go`, `pkg/build/layer.go`, `pkg/publish/default.go`
  - Run as is: No
- [10]:
  - Mechanism: Dependencies, resources, and classes as separate cached layers
  - Worth mining: `jib-core/.../builder/steps/BuildAndCacheApplicationLayerStep.java`, `BuildImageStep.java`
  - Run as is: No
- [11]:
  - Mechanism: Publish output layered onto a base, pushed or loaded by HTTP
  - Worth mining: `src/Containers/Microsoft.NET.Build.Containers/Layer.cs`, `ImageBuilder.cs`, `Registry/`, `LocalDaemons/`
  - Run as is: No
- [12]:
  - Mechanism: Remote BuildKit with a persistent cache per project
  - Worth mining: None: hosted
  - Run as is: No
- [13]:
  - Mechanism: GraphQL API over BuildKit, objects are typed results, generated clients
  - Worth mining: `core/container.go`, `core/schema/container.go`, `engine/server/`
  - Run as is: No
- [14]:
  - Mechanism: Nix closure split into layers by reference popularity, streamed with no tarball
  - Worth mining: `nix/graph.go`, `cmd/layers.go`
  - Run as is: No
- [15]:
  - Mechanism: Hermetic layers from Bazel outputs
  - Worth mining: None
  - Run as is: No
- [16]:
  - Mechanism: Packages resolved and laid down as layers, bit-for-bit reproducible
  - Worth mining: `pkg/build/build.go`, `pkg/build/layers.go`, `pkg/apk/apk/implementation.go`
  - Run as is: No
- [17]:
  - Mechanism: Containerfile steps by a library, no daemon
  - Worth mining: `imagebuildah/stage_executor.go`
  - Run as is: No
- [18]:
  - Mechanism: Dockerfile run in user space
  - Worth mining: None: maintenance
  - Run as is: No
- [19]:
  - Mechanism: Stages keyed by Git content, giterminism refuses unstated inputs
  - Worth mining: `pkg/build/conveyor.go`, `pkg/giterminism_manager/manager.go`, `pkg/storage/manager/storage_manager.go`
  - Run as is: No
- [20]:
  - Mechanism: Earthfile targets over BuildKit
  - Worth mining: None: maintenance
  - Run as is: No
- [21]:
  - Mechanism: Manifests and lockfile reduced to a recipe, dependencies built in their own layer
  - Worth mining: `src/recipe.rs`, `src/skeleton/` of `LukeMathWalker/cargo-chef`, not read
  - Run as is: No
- [22]:
  - Mechanism: Registry API clients and OCI layout writers
  - Worth mining: `oci-client` for pushes and pulls in Rust; `ocidir-rs` for archives
  - Run as is: Library
- [23]:
  - Mechanism: Registry served from a remote daemon's containerd store, `docker pussh` sends missing layers
  - Worth mining: `internal/storage/containerd/registry.go`, `blobwriter.go`, `manifest.go`, `docker-pussh`
  - Run as is: No
- [24]:
  - Mechanism: Containerd content announced on a libp2p DHT, pulls mirrored to a peer
  - Worth mining: `pkg/routing/libp2p/libp2p.go`, `pkg/state/state.go`, `pkg/oci/client.go`, `pkg/registry/registry.go`
  - Run as is: Yes
- [25]:
  - Mechanism: Seed peers and trackers
  - Worth mining: None: datacenter scale
  - Run as is: No
- [26]:
  - Mechanism: Blob and manifest store, proxy cache, garbage collection
  - Worth mining: `registry/storage/linkedblobstore.go`, `registry/proxy/proxyblobstore.go`, `registry/storage/garbagecollect.go`
  - Run as is: Yes
- [27]:
  - Mechanism: OCI layout on disk, sync extension mirrors upstreams
  - Worth mining: `pkg/extensions/sync/`, `pkg/storage/`
  - Run as is: No
- [28]:
  - Mechanism: Projects, replication, scanning
  - Worth mining: None
  - Run as is: No
- [29]:
  - Mechanism: Registry on Rust
  - Worth mining: Not read
  - Run as is: No

Best ideas to take:
- Plan of steps, layers, and caches as the middle form between detection and LLB, never Dockerfile text (Railpack)
- LLB written directly, so the engine's generated Dockerfile becomes a typed graph (Railpack `buildkit/build_llb`)
- Base layers swapped under an unchanged app layer, with no rebuild (Buildpacks `rebaser`)
- Dependencies in a layer of their own from a recipe of manifests (cargo-chef, Jib)
- Layers grouped by reference popularity, so common packages share layers across apps (nix2container)
- Missing layers alone sent over SSH into the target daemon's store, no registry at all (unregistry)
- Builds refused where an input is unstated (werf giterminism), against Zirbana's rule that the working tree as Git would commit it builds

What every peer gets wrong or lacks:
- Detection peers (Railpack, Buildpacks) build one root per run and detect, where Zirbana reads a declared base and the workspace closure
- Host-build peers (ko, Jib, .NET SDK) hold only where output is portable
- No peer builds from a content-addressed snapshot of the working tree served by Git, so laptop and CI share every cache
- No peer decides a rebuild from the tree ids of an app's closure alone

Deep-mining pass reads:
- `railwayapp/railpack` `core/plan/`, `core/generate/`, `buildkit/build_llb/`, `buildkit/frontend.go`
- `buildpacks/lifecycle` `phase/rebaser.go`, `phase/exporter.go`
- `psviderski/unregistry` `internal/storage/containerd/`
- `nlewo/nix2container` `nix/graph.go`
- `moby/buildkit` `frontend/dockerfile/dockerfile2llb/convert.go`, `source/git/source.go`
- `arcboxlabs/buildkit-client` `src/session/`

Strongest peer: BuildKit, which Zirbana runs as is through `Control.Solve`; Railpack for the plan-then-LLB design; unregistry for transport. Zirbana's own work: bases, the snapshot, closures, the rebuild hash, and the solve with no session, already built. Reshapes `crates/catalog/src/bases.rs` and `crates/catalog/src/bases/recipe.rs` (Dockerfile text per base) where an LLB graph replaces it, `crates/drivers/src/docker/solve.rs`, and the tunnelled registry of DESIGN section 23.7, where unregistry's form removes the `distribution` container.

## [06]-[REMOTE_ACCESS]

Access to machines for people and agents:

| [INDEX] | [PEER]             | [FORM]            | [LICENSE]           | [RELEASE]                      |
| :-----: | :----------------- | :---------------- | :------------------ | :----------------------------- |
|  [01]   | Tailscale SSH      | Go daemon         | BSD-3-Clause        | `v1.106.1`, tagged 2026-11-24  |
|  [02]   | Tailscale Aperture | Hosted service    | Proprietary         | GA 2026-08-26                  |
|  [03]   | `tailscale-rs`     | Rust crate        | BSD-3-Clause        | 0.7.1, 2026-11-06              |
|  [04]   | `libtailscale`     | Go with C API     | BSD-3-Clause        | No releases, pushed 2026-11-26 |
|  [05]   | Headscale          | Go program        | BSD-3-Clause        | `v0.29.8`, 2026-11-26          |
|  [06]   | Teleport           | Go service        | AGPL-3.0            | `v18.11.10`, 2026-11-16        |
|  [07]   | Boundary           | Go service        | NOASSERTION         | `v0.21.3`, 2026-04-30          |
|  [08]   | Warpgate           | Rust program      | Apache-2.0          | `v0.30.6`, 2026-11-19          |
|  [09]   | `sshx`             | Rust program      | MIT                 | `v0.4.1`, 2025-02-12           |
|  [10]   | `upterm`, tmate    | Go and C programs | Apache-2.0 (upterm) | `upterm` v0.41.1, 2026-11-05   |
|  [11]   | ShellHub           | Go service        | Apache-2.0          | `v0.32.0`, 2026-11-26          |
|  [12]   | `sshpiper`         | Go program        | MIT                 | `v1.6.2`, 2026-11-20           |
|  [13]   | JumpServer         | Python service    | GPL-3.0             | `v5.2.1`, 2026-11-20           |
|  [14]   | Pomerium           | Go program        | Apache-2.0          | `v0.34.2`, 2026-11-25          |
|  [15]   | NetBird            | Go daemon         | NOASSERTION         | `v0.84.0`, 2026-11-27          |
|  [16]   | `iroh`             | Rust crate        | Apache-2.0          | `v1.5.0`, 2026-11-19           |
|  [17]   | `step-ca`          | Go program        | Apache-2.0          | `v0.30.2`, 2026-03-23          |
|  [18]   | `cloudflared`      | Go program        | Apache-2.0          | 2026.11.2, 2026-11-23          |
|  [19]   | `wush`             | Go program        | CC0-1.0             | `v0.4.1`, 2025-01-07           |
|  [20]   | `russh`            | Rust crate        | Apache-2.0          | `v0.65.4`, 2026-11-21          |

[COVERS]:
- Tailscale SSH: SSH by tailnet identity and grants
- Tailscale Aperture: Gateway for agents, MCP endpoints over a tailnet
- `tailscale-rs`: Tailscale node as a Rust library, like `tsnet`
- `libtailscale`: `tsnet` as a C library
- Headscale: Tailscale control server
- Teleport: Access proxy with SSH certificates and recording
- Boundary: Session broker for people
- Warpgate: SSH, HTTPS, and database bastion
- `sshx`: Shared terminal in a browser
- `upterm`, tmate: Shared terminal through a relay
- ShellHub: SSH gateway to agents on devices
- `sshpiper`: SSH reverse proxy by user
- JumpServer: Bastion with a web console
- Pomerium: Identity-aware proxy with native SSH
- NetBird: WireGuard network with SSH
- `iroh`: Dial by public key over QUIC with relays
- `step-ca`: SSH and X.509 certificate authority
- `cloudflared`: Access for SSH through Cloudflare
- `wush`: Peer file and shell transfer over DERP
- `russh`: SSH client and server in Rust

[ACTIVITY]:
- Tailscale SSH: Maintained
- Tailscale Aperture: Maintained
- `tailscale-rs`: Preview, marked unstable and insecure
- `libtailscale`: Maintained
- Headscale: Maintained
- Teleport: Maintained, binaries under a size-limited license
- Boundary: Community edition archived 2026-10-08
- Warpgate: Maintained, v0.31.0-beta.3
- `sshx`: Pushed 2026-09-21
- `upterm`, tmate: Maintained, tmate pushed 2026-10-06
- ShellHub: Maintained
- `sshpiper`: Maintained
- JumpServer: Maintained
- Pomerium: Maintained
- NetBird: Maintained
- `iroh`: Maintained
- `step-ca`: Maintained
- `cloudflared`: Maintained
- `wush`: Dormant
- `russh`: Maintained, `warp-tech/russh`

Mechanism, source worth mining, and whether Zirbana runs it as is:
- [01]:
  - Mechanism: `tailscaled` answers port 22 on the tailnet address, grants decide the user, an incubator runs the session
  - Worth mining: `ssh/tailssh/tailssh.go`, `ssh/tailssh/incubator.go`, `tailcfg/tailcfg.go`
  - Run as is: Yes
- [02]:
  - Mechanism: Hosted gateway with logs of each agent's calls
  - Worth mining: Closed
  - Run as is: No
- [03]:
  - Mechanism: Control client, DERP, disco, and WireGuard in Rust over a `smoltcp` netstack
  - Worth mining: `crates/control_plane/ts_control/`, `crates/net/overlay/ts_netstack_smoltcp/`, `crates/net/underlay/ts_derp/`
  - Run as is: Library
- [04]:
  - Mechanism: Go `tsnet` behind C functions
  - Worth mining: None beyond `tsnet/tsnet.go` of `tailscale/tailscale`
  - Run as is: No
- [05]:
  - Mechanism: Open control server speaking Tailscale's protocol
  - Worth mining: Not read
  - Run as is: No
- [06]:
  - Mechanism: Short-lived certificates from a CA, `tbot` issues them to machines and agents
  - Worth mining: `lib/sshca/sshca.go`, `lib/tbot/tbot.go`, `lib/srv/regular/sshserver.go`
  - Run as is: No
- [07]:
  - Mechanism: Broker issues sessions to targets
  - Worth mining: None: archived
  - Run as is: No
- [08]:
  - Mechanism: `russh` server and client, a target per role, sessions recorded
  - Worth mining: `warpgate-protocol-ssh/src/client/`, `warpgate-protocol-ssh/src/channel_audit.rs`, `warpgate-ca/src/lib.rs`
  - Run as is: No
- [09]:
  - Mechanism: Encrypted terminal streams relayed by a server mesh
  - Worth mining: `crates/sshx-server/src/session.rs`, `crates/sshx-server/src/state/mesh.rs`
  - Run as is: No
- [10]:
  - Mechanism: Relay forwards a shared session
  - Worth mining: None
  - Run as is: No
- [11]:
  - Mechanism: Agent on each device dials the gateway
  - Worth mining: Not read
  - Run as is: No
- [12]:
  - Mechanism: Upstream chosen per user by plugin
  - Worth mining: None
  - Run as is: No
- [13]:
  - Mechanism: Web terminal with assets and approvals
  - Worth mining: None
  - Run as is: No
- [14]:
  - Mechanism: SSH sessions authorized by identity policy
  - Worth mining: Not read
  - Run as is: No
- [15]:
  - Mechanism: WireGuard mesh with an embedded SSH server
  - Worth mining: Not read
  - Run as is: No
- [16]:
  - Mechanism: Connections by node id, hole punching with relays
  - Worth mining: Not read
  - Run as is: Library
- [17]:
  - Mechanism: Certificates signed after identity checks
  - Worth mining: None
  - Run as is: No
- [18]:
  - Mechanism: Tunnel to Cloudflare's edge, Access checks identity
  - Worth mining: None
  - Run as is: No
- [19]:
  - Mechanism: DERP-relayed peer link
  - Worth mining: None: dormant
  - Run as is: No
- [20]:
  - Mechanism: Async SSH protocol
  - Worth mining: Linked today
  - Run as is: Library

Best ideas to take:
- Identity from the network itself, so a machine is reached by name with no key handed out (Tailscale SSH, Zirbana already)
- Short-lived certificates issued to agents by a bot identity, each act logged (Teleport `tbot`)
- Session recording at the protocol layer of one `russh` server (Warpgate)
- Tailnet node inside the engine's process, so CI and the deploying computer need no `tailscaled` (`tailscale-rs`, once it leaves preview)

What every peer gets wrong or lacks:
- Every peer hands a person or agent a host and a login, never a part, an app, or a daemon by name
- Access tools record sessions but never the act an agent meant, which Zirbana's acts by name record
- Boundary's community edition is archived and Teleport's binaries carry a size limit, so neither suits a default

Deep-mining pass reads:
- `tailscale/tailscale` `ssh/tailssh/`
- `tailscale/tailscale-rs` `crates/control_plane/`, `crates/net/`
- `gravitational/teleport` `lib/tbot/`, `lib/sshca/`
- `warp-tech/warpgate` `warpgate-protocol-ssh/src/`

Strongest peer: Tailscale, with `tailscaled` run as is on every machine and its SSH as the person's route. Zirbana's own work: acts by name (`logs`, `connect`, `exec`) that resolve a part, app, or daemon to its machine and container, and an act record per call. Reshapes `crates/drivers/src/ssh.rs` only where `tailscale-rs` later carries the engine's own connection, and phase [07] rows S16 and S18.

## [07]-[BRIEF_TABLE]

Rows of BRIEF section 06 this inventory changes:

| [INDEX] | [ROW]                                 |
| :-----: | :------------------------------------ |
|  [01]   | [07] NixOS, comin, nixos-anywhere     |
|  [02]   | [09] Kamal, Coolify, Dokploy, Uncloud |
|  [03]   | [09] and [10]                         |
|  [04]   | [10] Dokku                            |
|  [05]   | [12] Lima, Colima                     |
|  [06]   | [05] Alchemy                          |
|  [07]   | [03] Aspire                           |
|  [08]   | [23] Railpack, Buildpacks             |
|  [09]   | [25] .NET SDK, ko, Jib                |
|  [10]   | Absent                                |
|  [11]   | Absent                                |
|  [12]   | Absent                                |
|  [13]   | Absent                                |

[FINDING]:
- [01]: Lacks system-manager (NixOS modules on any Linux, Rust engine) and deploy-rs, whose 1.0.0 holds the rollback
- [02]: "No drift" misstates Uncloud, which plans each deploy against running containers; Komodo, absent, diffs Git
- [03]: Lack Docker Compose v5, whose reconcile and planner are the nearest design to Zirbana's `planner`
- [04]: Holds; its K3s scheduler is a second configuration, not the same rows
- [05]: Lacks OrbStack, Apple `container` with its Swift Containerization package, and libkrun as a Rust library VMM
- [06]: Its v2 betas add `docker` with Swarm, `kubernetes`, and `hetzner` packages, widening what it covers
- [07]: Its Compose publisher with `aspire-ssh-deploy` deploys to a remote Docker host, still with no machine baseline
- [08]: Lacks Nixpacks's maintenance state and Railpack's BuildKit frontend form
- [09]: Lacks nix2container and apko, which assemble images from a package closure with no Dockerfile
- [10]: Clusters: K3s alternatives (k0s, Talos, RKE2), k0sctl, system-upgrade-controller, Spegel, kube-rs
- [11]: Remote access: Tailscale SSH and `tailscale-rs`, Teleport, Warpgate; Boundary's community edition archived
- [12]: Image transport with no registry: unregistry, Spegel
- [13]: Swarm, Nomad, and Podman Quadlet as no-cluster schedulers

## [08]-[UNRESOLVED]

- Unresolved: Clan's release, its GitHub repository being a mirror of `git.clan.lol` with demo tags alone
- Unresolved: Omni's source license, which GitHub reads as `NOASSERTION`
- Unresolved: Oxploy and Falak repositories, named by their own posts of 2026-11-02 and 2026-09-28 with no repository read
- Unresolved: whether `tailscale-rs` serves subnet routes, which machines need for container ranges
- Unresolved: whether libkrun on macOS runs Docker Engine in a guest with the engine's API reached over vsock, settled by a trial
- Unresolved: OrbStack's internals, closed source
- Unresolved: release date of the .NET SDK holding the container builder today
- Not read: every row marked "Not read" in a design table, owed by the deep-mining pass

## [09]-[SOURCES]

Each GitHub row was read through `gh` on 2026-11-29; its date is the release date cited above. Other pages:
- [01]:
  - Url: <https://nixos.org/blog/announcements/2026/nixos-2605/>
  - Date: 2026-05-30
- [02]:
  - Url: <https://github.com/nlewo/comin>
  - Date: 2026-07-19
- [03]:
  - Url: <https://github.com/serokell/deploy-rs>
  - Date: 2026-10-19
- [04]:
  - Url: <https://github.com/numtide/system-manager>
  - Date: 2026-03-12
- [05]:
  - Url: <https://github.com/siderolabs/talos>
  - Date: 2026-11-24
- [06]:
  - Url: <https://github.com/coreos/butane>
  - Date: 2026-07-07
- [07]:
  - Url: <https://github.com/bootc-dev/bootc>
  - Date: 2026-11-20
- [08]:
  - Url: <https://github.com/basecamp/kamal>
  - Date: 2026-06-18
- [09]:
  - Url: <https://dennmart.com/articles/using-kamal-local-registry-for-simpler-deployments/>
  - Date: 2025-10-30
- [10]:
  - Url: <https://github.com/psviderski/uncloud>
  - Date: 2026-11-06
- [11]:
  - Url: <https://psviderski.substack.com/p/a-year-of-building-uncloud>
  - Date: 2026-01-24
- [12]:
  - Url: <https://github.com/docker/compose>
  - Date: 2026-11-27
- [13]:
  - Url: <https://www.virtualizationhowto.com/2026/03/is-docker-swarm-still-safe-in-2026/>
  - Date: 2026-03-23
- [14]:
  - Url: <https://github.com/coollabsio/coolify/discussions/9015>
  - Date: 2026-03-16
- [15]:
  - Url: <https://github.com/davidfowl/aspire-ssh-deploy>
  - Date: 2026-05-06
- [16]:
  - Url: <https://github.com/dotnet/aspire/issues/11209>
  - Date: 2025-09-02
- [17]:
  - Url: <https://github.com/moghtech/komodo>
  - Date: 2026-10-22
- [18]:
  - Url: <https://github.com/mighty840/orca>
  - Date: 2026-11-19
- [19]:
  - Url: <https://vitor.ws/blog/oxploy_my_own_dokploy_in_rust>
  - Date: 2026-11-02
- [20]:
  - Url: <https://falak.sh/blog/introducing-falak/>
  - Date: 2026-09-28
- [21]:
  - Url: <https://github.com/k3s-io/k3s>
  - Date: 2026-11-03
- [22]:
  - Url: <https://github.com/k0sproject/k0sctl>
  - Date: 2026-11-27
- [23]:
  - Url: <https://github.com/rancher/system-upgrade-controller>
  - Date: 2026-11-14
- [24]:
  - Url: <https://crates.io/crates/kube>
  - Date: 2026-11-24
- [25]:
  - Url: <https://kubernetes.io/blog/2025/11/11/ingress-nginx-retirement/>
  - Date: 2025-11-11
- [26]:
  - Url: <https://github.com/kubernetes-sigs/gateway-api>
  - Date: 2026-10-29
- [27]:
  - Url: <https://github.com/lima-vm/lima>
  - Date: 2026-11-06
- [28]:
  - Url: <https://alexandre-vazquez.com/orbstack/>
  - Date: 2026-11-24
- [29]:
  - Url: <https://github.com/apple/container/discussions/1667>
  - Date: 2026-06-09
- [30]:
  - Url: <https://docs.docker.com/desktop/release-notes/>
  - Date: 2026-11-23
- [31]:
  - Url: <https://github.com/libkrun/libkrun>
  - Date: 2026-11-06
- [32]:
  - Url: <https://crates.io/crates/objc2-virtualization>
  - Date: 2025-10-04
- [33]:
  - Url: <https://github.com/superradcompany/microsandbox>
  - Date: 2026-11-26
- [34]:
  - Url: <https://github.com/moby/buildkit>
  - Date: 2026-11-19
- [35]:
  - Url: <https://crates.io/crates/buildkit-client>
  - Date: 2025-11-10
- [36]:
  - Url: <https://github.com/railwayapp/railpack>
  - Date: 2026-11-26
- [37]:
  - Url: <https://cloudploy.com/blog/nixpacks-vs-dockerfile>
  - Date: 2026-11-25
- [38]:
  - Url: <https://github.com/chainguard-dev/kaniko>
  - Date: 2025-06-05
- [39]:
  - Url: <https://earthly.alternative.to/>
  - Date: 2026-07-06
- [40]:
  - Url: <https://github.com/psviderski/unregistry>
  - Date: 2026-06-12
- [41]:
  - Url: <https://github.com/spegel-org/spegel>
  - Date: 2026-11-25
- [42]:
  - Url: <https://crates.io/crates/oci-client>
  - Date: 2026-09-28
- [43]:
  - Url: <https://tailscale.com/blog/tailscale-rs-rust-tsnet-library-preview>
  - Date: 2026-04-15
- [44]:
  - Url: <https://github.com/tailscale/tailscale-rs>
  - Date: 2026-11-06
- [45]:
  - Url: <https://tailscale.com/blog/aperture-ga>
  - Date: 2026-08-26
- [46]:
  - Url: <https://revisit.tech/blog/infrastructure-access-in-2026-revisit-teleport-boundary-and-warpgate-before-you-hand-out-another-ssh-key/>
  - Date: 2026-10-31
- [47]:
  - Url: <https://github.com/hashicorp/boundary>
  - Date: 2026-10-08
- [48]:
  - Url: <https://github.com/warp-tech/warpgate>
  - Date: 2026-11-19
- [49]:
  - Url: <https://github.com/ekzhang/sshx>
  - Date: 2025-02-12
- [50]:
  - Url: <https://github.com/n0-computer/iroh>
  - Date: 2026-11-19
