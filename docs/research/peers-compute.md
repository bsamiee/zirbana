# [PEERS_COMPUTE]

Peer inventory of compute, machines, containers, and builds, read on 2026-11-29 for the owner's ruling that Zirbana mines each peer's design from its source and rebuilds a better form in Rust. It covers six categories: a machine baseline from bare Linux, containers across a company's own servers with no cluster, clusters, the runtime of a Mac developer computer, builds and images, and remote access for people and agents. Releases come from `gh release list`, GitHub's GraphQL API, crates.io, or a vendor's release page on 2026-11-29, each with its publish date; licenses are GitHub's SPDX reading, `NOASSERTION` where GitHub reads none. Source paths are files at each repository's default branch on 2026-11-29, read from its Git tree. Each category opens with a facts table and a design table under one index. Column `[RUN_AS_IS]` marks a runtime Zirbana runs as the program itself rather than an approach it rebuilds: `Yes` where rebuilding would be absurd, `Library` where Zirbana links it. This file decides nothing.

## [01]-[MACHINE_BASELINE]

Peers that bring a bare Linux host to a declared state, from first boot through every later change:

| [INDEX] | [PEER]                   | [COVERS]                                        | [FORM]             | [LICENSE]    | [RELEASE]                        | [ACTIVITY]                            |
| :-----: | :----------------------- | :---------------------------------------------- | :----------------- | :----------- | :------------------------------- | :------------------------------------ |
|  [01]   | NixOS                    | Whole system from one evaluated configuration   | Distribution       | MIT          | 26.05, 2026-05-30                | Maintained                            |
|  [02]   | nixos-anywhere           | NixOS onto any reachable Linux host over SSH    | Shell program      | MIT          | 1.13.0, 2025-11-13               | Maintained, pushed 2026-11-25         |
|  [03]   | disko                    | Disk layout declared in Nix, applied at install | Nix and shell      | MIT          | v1.13.0, 2026-01-20              | Maintained                            |
|  [04]   | comin                    | Machine pulls its NixOS configuration from Git  | Go daemon          | MIT          | v0.14.0, 2026-07-19              | Maintained                            |
|  [05]   | deploy-rs                | Push of Nix profiles with rollback on lost SSH  | Rust program       | NOASSERTION  | v1.0.0, 2026-10-19               | Maintained                            |
|  [06]   | colmena                  | Parallel push of NixOS to a fleet               | Rust program       | MIT          | v0.5.0, 2026-09-22               | Maintained, moved to `nix-community`  |
|  [07]   | system-manager           | NixOS modules on Ubuntu and other Linux         | Nix with Rust core | NOASSERTION  | v1.1.0, 2026-03-12               | Maintained                            |
|  [08]   | Clan                     | Nix fleet framework: machines, secrets, VPN     | Nix and Python     | MIT          | Unresolved, GitHub is a mirror   | Maintained, pushed 2026-11-23         |
|  [09]   | cloud-init               | First-boot user, keys, files, commands          | Python program     | NOASSERTION  | 26.2, 2026-07-29                 | Maintained                            |
|  [10]   | Ansible                  | Push of idempotent modules over SSH             | Python program     | GPL-3.0      | ansible-core v2.22.0, 2026-11-02 | Maintained                            |
|  [11]   | pyinfra                  | Push of operations as Python over SSH           | Python program     | MIT          | v3.11.2, 2026-11-20              | Maintained                            |
|  [12]   | Salt                     | Agent states under a master                     | Python daemon      | Apache-2.0   | v3008.5, 2026-10-26              | Maintained                            |
|  [13]   | mgmt                     | Event-driven convergence of a resource graph    | Go daemon          | GPL-3.0      | 1.1.0, 2026-06-23                | Maintained                            |
|  [14]   | Talos Linux              | Immutable OS for Kubernetes, API alone, no SSH  | Go OS              | MPL-2.0      | v1.14.7, 2026-11-24              | Maintained, v1.15.0-beta.1 2026-11-26 |
|  [15]   | Omni                     | Talos fleet management                          | Go service         | NOASSERTION  | v1.14.1, 2026-11-27              | Maintained                            |
|  [16]   | Flatcar                  | Image OS, A/B updates, Ignition at first boot   | Distribution       | BSD-3-Clause | stable-4757.2.4, 2026-11-24      | Maintained                            |
|  [17]   | Ignition                 | First-boot disks, files, units from JSON        | Go program         | Apache-2.0   | v2.28.0, 2026-10-15              | Maintained                            |
|  [18]   | Butane                   | YAML to Ignition JSON                           | Go program         | Apache-2.0   | v0.29.0, 2026-07-07              | Archived                              |
|  [19]   | bootc                    | OS shipped and updated as an OCI image          | Rust program       | NOASSERTION  | v1.17.5, 2026-11-20              | Maintained                            |
|  [20]   | Kairos                   | Image OS built from container images            | Go OS              | Apache-2.0   | v4.7.0, 2026-11-23               | Maintained                            |
|  [21]   | Bottlerocket             | Container host OS with an API for settings      | Rust OS            | NOASSERTION  | v1.70.0, 2026-11-18              | Maintained                            |
|  [22]   | mkosi                    | OS images from distribution packages            | Python program     | None read    | v27.1, 2026-09-28                | Maintained                            |
|  [23]   | comtrya                  | Manifests of packages, files, commands          | Rust program       | MIT          | v0.12.0, 2026-11-27              | Maintained                            |
|  [24]   | Rustible                 | Ansible-style playbooks as Rust code            | Rust program       | Apache-2.0   | v0.9.5, 2026-11-27               | New, 20 stars                         |
|  [25]   | OpenVox                  | Puppet's community fork                         | Ruby agent         | Apache-2.0   | 9.5.0, 2026-11-19                | Maintained                            |
|  [26]   | Kamal `server bootstrap` | Docker installed on each host                   | Ruby program       | MIT          | v2.12.0, 2026-06-18              | Maintained                            |
|  [27]   | `docker-install`         | Docker's convenience script                     | Shell script       | Apache-2.0   | No releases, pushed 2026-11-06   | Maintained                            |

Mechanism, source worth mining, and whether Zirbana runs it as is:

| [INDEX] | [MECHANISM]                                                                    | [WORTH_MINING]                                                                                                                           | [RUN_AS_IS] |
| :-----: | :----------------------------------------------------------------------------- | :--------------------------------------------------------------------------------------------------------------------------------------- | :---------: |
|  [01]   | Configuration evaluated to one store path, switched as a numbered generation   | Unit diff of old and new generation: `nixpkgs` `pkgs/by-name/sw/switch-to-configuration-ng/src/main.rs`, in Rust                         |     No      |
|  [02]   | `kexec` into an installer image, disko partitions, install, reboot             | Facts read before acting, phases split: `src/nixos-anywhere.sh`, `src/get-facts.sh`                                                      |     No      |
|  [03]   | Declared disk tree turned into partition and format commands                   | Disk layout as a typed tree: `lib/` of `nix-community/disko`                                                                             |     No      |
|  [04]   | Daemon polls Git, builds, switches, keeps generations, testing branches first  | Pull loop and generation store: `internal/manager/manager.go`, `internal/fetcher/git.go`, `internal/store/generation.go`                 |     No      |
|  [05]   | Activation waits for a new SSH login to confirm, else rolls back               | Confirmed activation: `src/bin/activate.rs`, `src/deploy.rs`                                                                             |     No      |
|  [06]   | Nix evaluates every node, builds, copies closures, activates in parallel       | Job graph and progress per node: `src/job.rs`, `src/nix/`, `src/command/apply.rs`                                                        |     No      |
|  [07]   | Rust engine writes `/etc` files and systemd units and records what it owns     | Owned-file register and unit activation: `crates/system-manager-engine/src/activate/etc_files.rs`, `activate/services.rs`, `register.rs` |     No      |
|  [08]   | Nix flake per fleet with generated machine facts and secret vars               | Unresolved: source mirror at `git.clan.lol` not read                                                                                     |     No      |
|  [09]   | Datasource read at boot, modules run once per instance id                      | Per-instance once semantics: `cloudinit/stages.py`, `cloudinit/config/cc_ssh.py`, `cc_write_files.py`                                    |     Yes     |
|  [10]   | Module copied and run per task, each returning `changed`, check and diff modes | Task result contract: `lib/ansible/executor/task_executor.py`, `lib/ansible/modules/systemd_service.py`                                  |     No      |
|  [11]   | Facts gathered first, operations yield commands, diff shown before execution   | Two-phase plan over facts: `src/pyinfra/api/operation.py`, `api/state.py`, `facts/systemd.py`                                            |     No      |
|  [12]   | Minion applies states with requisites ordered into a graph                     | Requisite ordering: `salt/state.py`                                                                                                      |     No      |
|  [13]   | Each resource watches its own events and converges at once, graph in parallel  | Watch-driven convergence: `engine/graph/engine.go`, `engine/graph/state.go`, `engine/resources/svc.go`, `file.go`                        |     No      |
|  [14]   | Machine config as one typed document, COSI controllers reconcile resources     | Typed config with strategic patches: `pkg/machinery/config/configpatcher/strategic.go`, `internal/app/machined/pkg/controllers/config/`  |     No      |
|  [15]   | Talos machines joined to a service that holds their configuration              | Not read: source license unread                                                                                                          |     No      |
|  [16]   | Read-only `/usr`, A/B partitions, update engine swaps on reboot                | Not read: `flatcar/scripts` builds images                                                                                                |     No      |
|  [17]   | Runs once in initramfs: fetch config, disks, files, units                      | Stage order: `internal/exec/engine.go`, `internal/exec/stages/files/files.go`                                                            |     No      |
|  [18]   | Typed YAML lowered to Ignition JSON                                            | None: archived                                                                                                                           |     No      |
|  [19]   | OCI image pulled into an ostree or composefs deployment, booted next           | Image to deployment: `crates/lib/src/deploy.rs`, `install.rs`, `spec.rs`                                                                 |     No      |
|  [20]   | Image built from a container image, applied A/B                                | Not read                                                                                                                                 |     No      |
|  [21]   | Settings held by an API server, rendered into config files by templates        | Settings API: `sources/api/`                                                                                                             |     No      |
|  [22]   | Packages and files assembled into a disk or directory image                    | Not read                                                                                                                                 |     No      |
|  [23]   | YAML manifests of actions with dependency ordering                             | Not read: YAML manifests                                                                                                                 |     No      |
|  [24]   | Typed Rust playbooks compiled and run over SSH                                 | Not read: too young                                                                                                                      |     No      |
|  [25]   | Agent applies a catalog compiled by a server                                   | None                                                                                                                                     |     No      |
|  [26]   | `get.docker.com` over SSH, then Docker group                                   | `lib/kamal/cli/server.rb`                                                                                                                |     No      |
|  [27]   | Distribution detection, Docker's package repository, pinned `--version`        | Already run by the engine at a pinned commit                                                                                             |     Yes     |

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

| [INDEX] | [PEER]              | [COVERS]                                           | [FORM]             | [LICENSE]   | [RELEASE]                      | [ACTIVITY]                                   |
| :-----: | :------------------ | :------------------------------------------------- | :----------------- | :---------- | :----------------------------- | :------------------------------------------- |
|  [01]   | Kamal               | Apps and accessories on hosts by SSH               | Ruby program       | MIT         | v2.12.0, 2026-06-18            | Maintained                                   |
|  [02]   | kamal-proxy         | Zero-downtime switch between app containers        | Go program         | MIT         | v0.10.3, tagged 2026-11-16     | Maintained                                   |
|  [03]   | Uncloud             | Compose across machines on a WireGuard mesh        | Go daemon and CLI  | Apache-2.0  | v0.22.0, 2026-11-06            | Maintained                                   |
|  [04]   | Coolify             | Self-hosted PaaS with a dashboard                  | PHP service        | Apache-2.0  | v4.7.10, 2026-11-28            | Maintained, v5 unreleased                    |
|  [05]   | Dokploy             | PaaS on Swarm across servers                       | TypeScript service | NOASSERTION | v0.31.4, 2026-11-17            | Maintained                                   |
|  [06]   | CapRover            | PaaS on Swarm with nginx                           | TypeScript service | NOASSERTION | v1.16.1, 2026-11-18            | Maintained                                   |
|  [07]   | Dokku               | Heroku-style apps on one host, or on K3s           | Go and shell       | MIT         | v0.38.34, 2026-10-30           | Maintained                                   |
|  [08]   | Docker Compose      | Project of containers on one daemon, local or SSH  | Go program         | Apache-2.0  | v5.8.1, 2026-11-27             | Maintained                                   |
|  [09]   | Swarm mode          | Services across a Raft cluster of Docker daemons   | Go, inside Docker  | Apache-2.0  | SwarmKit v2.1.2, 2026-04-23    | Maintained in Moby, Mirantis support to 2030 |
|  [10]   | Nomad               | Scheduler of jobs over agents                      | Go program         | NOASSERTION | v2.1.1, 2026-10-29             | Maintained, BUSL                             |
|  [11]   | Podman Quadlet      | `.container` files turned into systemd units       | Go generator       | Apache-2.0  | Podman v6.2.1, 2026-11-24      | Maintained, org `podman-container-tools`     |
|  [12]   | Aspire              | App model published as a Compose file              | C# library         | MIT         | v17.0.0, 2026-11-18            | Maintained                                   |
|  [13]   | `aspire-ssh-deploy` | Aspire's Compose output deployed over SSH          | C# library         | None read   | No releases, pushed 2026-05-06 | Personal project of an Aspire lead           |
|  [14]   | Alchemy `docker`    | Containers, images, networks, Swarm as resources   | TypeScript library | Apache-2.0  | v2.0.0-beta.87, 2026-11-12     | Maintained                                   |
|  [15]   | Komodo              | Servers, stacks, builds, and Git sync of resources | Rust service       | GPL-3.0     | v2.3.4, 2026-10-22             | Maintained                                   |
|  [16]   | Portainer           | Dashboard over Docker and agents                   | TypeScript service | Zlib        | 2.45.4, 2026-11-18             | Maintained                                   |
|  [17]   | Dockge              | Compose stacks in a web UI                         | TypeScript service | MIT         | 1.5.0, 2025-03-30              | Pushed 2026-10-23, no release since          |
|  [18]   | Haloy               | Deploys to own servers with an agent               | Go program         | MIT         | v0.1.0-beta.75, 2026-11-26     | Maintained, beta                             |
|  [19]   | Disco               | PaaS daemon on one or more servers                 | Python service     | MIT         | v0.35.0, tagged 2026-11-06     | Maintained                                   |
|  [20]   | Orca                | Container and WebAssembly orchestrator, one binary | Rust program       | AGPL-3.0    | v0.3.2, 2026-11-19             | New, 15 stars                                |
|  [21]   | Sidekick            | VPS deploys with Traefik                           | Go program         | GPL-3.0     | v0.6.6, 2024-10-24             | Dormant                                      |
|  [22]   | Piku                | Git push deploys with no Docker                    | Python program     | MIT         | v1.0.0, 2024-04-06             | Pushed 2026-09-04                            |
|  [23]   | Incus               | System containers and VMs, OCI images among them   | Go daemon          | Apache-2.0  | v7.7.0, 2026-11-27             | Maintained                                   |

Mechanism, source worth mining, and whether Zirbana runs it as is:

| [INDEX] | [MECHANISM]                                                                                                             | [WORTH_MINING]                                                                                                                                                | [RUN_AS_IS] |
| :-----: | :---------------------------------------------------------------------------------------------------------------------- | :------------------------------------------------------------------------------------------------------------------------------------------------------------ | :---------: |
|  [01]   | Commands per host over SSH, a lock file per deploy, registry on the deploying computer by remote forward                | `lib/kamal/cli/build/port_forwarding.rb`, `lib/kamal/commands/builder/remote.rb`, `lib/kamal/cli/healthcheck/barrier.rb`, `lib/kamal/cli/lock.rb`             |     No      |
|  [02]   | Proxy holds a target per service, health-gates a new one, drains the old                                                | `internal/server/rollout_controller.go`, `load_balancer.go`, `pause_controller.go`, `health_check.go`                                                         |     No      |
|  [03]   | Daemon per machine, cluster state in Corrosion's gossiped CRDT SQLite, client plans a deploy against running containers | `pkg/client/deploy/scheduler/`, `pkg/client/deploy/strategy.go`, `internal/corrosion/`, `internal/machine/network/mtu.go`, `internal/machine/cluster/ipam.go` |     No      |
|  [04]   | Laravel control plane runs SSH commands per server, polls container status                                              | `app/Actions/Server/ValidateServer.php`, `app/Actions/Server/InstallDocker.php`, `app/Jobs/ApplicationDeploymentJob.php`                                      |     No      |
|  [05]   | Swarm initialised on every server, services start first, Traefik in front                                               | `packages/server/src/setup/server-setup.ts`, `packages/server/src/utils/builders/`                                                                            |     No      |
|  [06]   | Swarm services with an nginx front, one leader holds state                                                              | `src/docker/DockerApi.ts`                                                                                                                                     |     No      |
|  [07]   | Plugin triggers chain builder, scheduler, and proxy, one scheduler for K3s                                              | `plugins/scheduler-k3s/`, `plugins/scheduler-docker-local/`                                                                                                   |     No      |
|  [08]   | Observed state read by labels, pure reconcile to a plan, executor runs it, hash label per object                        | `pkg/compose/reconcile.go`, `pkg/compose/observed_state.go`, `pkg/compose/executor.go`, `internal/planning/plan.go`, `internal/confighash/hash.go`            |     No      |
|  [09]   | Managers hold Raft log, orchestrators reconcile tasks, scheduler places, dispatcher sends                               | `manager/orchestrator/replicated/`, `manager/scheduler/scheduler.go`, `manager/allocator/`                                                                    |     No      |
|  [10]   | Evaluations turned into plans, plan applier checks against the latest state                                             | `scheduler/generic_sched.go`, `scheduler/reconciler/`, `nomad/plan_apply.go`, `client/allocrunner/alloc_runner_hooks.go`                                      |     No      |
|  [11]   | systemd generator reads unit-like files and writes `podman run` units                                                   | `pkg/systemd/quadlet/quadlet.go`, `cmd/quadlet/main.go`                                                                                                       |     No      |
|  [12]   | Resource graph of the app host lowered to `docker-compose.yaml` and `.env`                                              | `src/Aspire.Hosting.Docker/DockerComposeEnvironmentResource.cs`                                                                                               |     No      |
|  [13]   | Compose files copied over SSH, `docker compose up` run there                                                            | `src/Aspire.Hosting.Docker.SshDeploy/`                                                                                                                        |     No      |
|  [14]   | Effect resources with a build plan and a build hash per image                                                           | `packages/docker/src/BuildPlan.ts`, `BuildHash.ts`, `Container.ts`, `Swarm.ts`                                                                                |     No      |
|  [15]   | Core service and a Periphery agent per server, TOML resources synced from Git with a diff                               | `bin/core/src/sync/`, `bin/periphery/src/api/compose.rs`, `bin/periphery/src/api/container/run.rs`                                                            |     No      |
|  [16]   | Agent per host reports to a central UI                                                                                  | None                                                                                                                                                          |     No      |
|  [17]   | Compose files edited in a UI                                                                                            | None                                                                                                                                                          |     No      |
|  [18]   | Agent per server receives deploys, proxy in front                                                                       | Not read                                                                                                                                                      |     No      |
|  [19]   | Daemon builds and runs projects, Caddy in front                                                                         | Not read                                                                                                                                                      |     No      |
|  [20]   | Raft by `openraft` over `redb`, containers by `bollard`                                                                 | `crates/` of `mighty840/orca`: too young for design weight                                                                                                    |     No      |
|  [21]   | One VPS bootstrapped with Traefik                                                                                       | None: dormant                                                                                                                                                 |     No      |
|  [22]   | Git hook runs a Procfile under uWSGI and nginx                                                                          | None                                                                                                                                                          |     No      |
|  [23]   | OCI image unpacked into a system container                                                                              | `internal/server/instance/oci.go`, `client/oci.go`                                                                                                            |     No      |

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

| [INDEX] | [PEER]                    | [COVERS]                                               | [FORM]           | [LICENSE]       | [RELEASE]                      | [ACTIVITY]                         |
| :-----: | :------------------------ | :----------------------------------------------------- | :--------------- | :-------------- | :----------------------------- | :--------------------------------- |
|  [01]   | K3s                       | Kubernetes in one binary, embedded etcd                | Go program       | Apache-2.0      | v1.37.2+k3s1, 2026-11-03       | Maintained, v1.37.3-rc1 2026-11-25 |
|  [02]   | k0s                       | Kubernetes in one binary, Autopilot upgrades           | Go program       | NOASSERTION     | v1.37.2+k0s.1, 2026-11-06      | Maintained                         |
|  [03]   | k0sctl                    | k0s clusters over SSH from one file                    | Go program       | NOASSERTION     | v0.34.0, 2026-11-27            | Maintained                         |
|  [04]   | Talos Linux               | Kubernetes nodes as an API-only OS                     | Go OS            | MPL-2.0         | v1.14.7, 2026-11-24            | Maintained                         |
|  [05]   | RKE2                      | Hardened distribution, static pods                     | Go program       | Apache-2.0      | v1.36.6+rke2r2, 2026-11-20     | Maintained, v1.37.3-rc1 2026-11-27 |
|  [06]   | MicroK8s                  | Snap-packaged Kubernetes                               | Snap             | Apache-2.0      | v1.36, 2026-05-25              | Maintained                         |
|  [07]   | Canonical Kubernetes      | Snap successor of MicroK8s                             | Snap             | GPL-3.0         | No GitHub releases             | Pushed 2026-11-30                  |
|  [08]   | kube-rs                   | Kubernetes client and controller runtime               | Rust crate       | Apache-2.0      | `kube` 5.2.0, 2026-11-24       | Maintained                         |
|  [09]   | k8s-openapi               | Generated Kubernetes API types                         | Rust crate       | Apache-2.0      | v0.29.0, 2026-10-28            | Maintained                         |
|  [10]   | k3sup                     | K3s installed and joined over SSH                      | Go program       | NOASSERTION     | 0.13.14, 2026-10-23            | Maintained                         |
|  [11]   | hetzner-k3s               | K3s clusters on Hetzner with node pools                | Crystal program  | MIT             | v2.18.1, 2026-11-27            | Maintained                         |
|  [12]   | kube-hetzner              | K3s on Hetzner through Terraform                       | Terraform module | MIT             | v3.2.1, 2026-09-09             | Maintained                         |
|  [13]   | Kubespray                 | Kubernetes through Ansible                             | Ansible          | Apache-2.0      | v2.32.0, 2026-09-22            | Maintained                         |
|  [14]   | Cluster API               | Clusters and machines as Kubernetes objects            | Go controllers   | Apache-2.0      | v1.15.0-rc.0, 2026-11-24       | Maintained                         |
|  [15]   | system-upgrade-controller | Node upgrades from a `Plan` object                     | Go controller    | Apache-2.0      | v0.21.1, 2026-11-14            | Maintained                         |
|  [16]   | k3d, vcluster, Kamaji     | K3s in Docker, virtual clusters, hosted control planes | Go programs      | MIT, Apache-2.0 | v5.9.0, v0.38.0, 26.11.5-edge  | Maintained                         |
|  [17]   | Gateway API               | Standard of routes in Kubernetes                       | CRDs             | Apache-2.0      | v1.7.0, 2026-10-29             | Maintained                         |
|  [18]   | Traefik                   | Proxy with a Gateway API provider                      | Go program       | MIT             | v3.8.0, 2026-11-23             | Maintained                         |
|  [19]   | Envoy Gateway             | Gateway API over Envoy                                 | Go controller    | Apache-2.0      | v1.10.0, 2026-11-06            | Maintained                         |
|  [20]   | Cilium                    | CNI with a Gateway API implementation                  | Go agent         | Apache-2.0      | v1.20.5, 2026-11-17            | Maintained                         |
|  [21]   | Istio                     | Mesh with a Gateway API implementation                 | Go controller    | Apache-2.0      | 1.32.0, 2026-11-09             | Maintained                         |
|  [22]   | NGINX Gateway Fabric      | Gateway API over NGINX                                 | Go controller    | Apache-2.0      | v2.9.1, 2026-11-23             | Maintained                         |
|  [23]   | kgateway                  | Gateway API over Envoy                                 | Go controller    | Apache-2.0      | v2.5.2, 2026-11-13             | Maintained                         |
|  [24]   | Contour                   | Gateway API over Envoy                                 | Go controller    | Apache-2.0      | v1.33.8, 2026-10-31            | Maintained                         |
|  [25]   | HAProxy, Kong controllers | Gateway API over HAProxy and Kong                      | Go controllers   | Apache-2.0      | v3.4.1, v3.5.15                | Maintained                         |
|  [26]   | agentgateway              | Gateway API and agent traffic proxy                    | Rust program     | Apache-2.0      | v1.7.0, 2026-10-27             | Maintained                         |
|  [27]   | ingress-nginx             | Ingress controller                                     | Go controller    | Apache-2.0      | controller-v1.15.1, 2026-03-19 | Archived, retired March 2026       |
|  [28]   | local-path-provisioner    | Node-local volumes, bundled by K3s                     | Go controller    | Apache-2.0      | v0.0.37, 2026-08-05            | Maintained                         |

Mechanism, source worth mining, and whether Zirbana runs it as is:

| [INDEX] | [MECHANISM]                                                                                     | [WORTH_MINING]                                                                                                                         | [RUN_AS_IS] |
| :-----: | :---------------------------------------------------------------------------------------------- | :------------------------------------------------------------------------------------------------------------------------------------- | :---------: |
|  [01]   | One process runs control plane and agent, Spegel as embedded registry, manifests folder applied | `pkg/spegel/`, `pkg/deploy/controller.go`, `pkg/etcd/snapshot/`, `pkg/etcd/s3/`, `pkg/agent/loadbalancer/`, `pkg/cluster/bootstrap.go` |     Yes     |
|  [02]   | Autopilot plans upgrades as objects, applier keeps a manifest stack                             | `pkg/autopilot/`, `pkg/applier/stack.go`                                                                                               |     No      |
|  [03]   | Phases over SSH: connect, gather facts, validate, download, install, upgrade                    | `phase/gather_facts.go`, `phase/validate_hosts.go`, `phase/upgrade_controllers.go`, `configurer/linux/debian.go`                       |     No      |
|  [04]   | `talosctl apply-config` sends a typed document the node reconciles                              | `cmd/talosctl/cmd/talos/apply-config.go`, `cmd/talosctl/cmd/talos/upgrade.go`                                                          |     No      |
|  [05]   | Control plane as static pods from templates                                                     | `pkg/podtemplate/`                                                                                                                     |     No      |
|  [06]   | Snap with add-ons                                                                               | None                                                                                                                                   |     No      |
|  [07]   | Snap with built-in features                                                                     | None                                                                                                                                   |     No      |
|  [08]   | Typed client, watchers, reflector store, server-side apply by `Patch::Apply`                    | `kube-client/src/client/mod.rs`, `kube-core/src/params.rs`, `kube-runtime/src/reflector/store.rs`                                      |   Library   |
|  [09]   | Types generated from the API's OpenAPI, one feature per Kubernetes minor                        | Generator of `Arnavion/k8s-openapi`                                                                                                    |   Library   |
|  [10]   | Install script run over SSH, token read back, agents joined                                     | `cmd/install.go`, `cmd/join.go`, `cmd/plan.go`                                                                                         |     No      |
|  [11]   | Vendor resources created, K3s installed, node pools reconciled                                  | `src/cluster/create.cr`, `src/cluster/node_pool_reconciler.cr`, `src/cluster/upgrade.cr`                                               |     No      |
|  [12]   | Terraform resources with MicroOS nodes                                                          | None: Terraform                                                                                                                        |     No      |
|  [13]   | Ansible roles per component                                                                     | None                                                                                                                                   |     No      |
|  [14]   | Machine and cluster as objects reconciled by providers                                          | Machine lifecycle objects, not read                                                                                                    |     No      |
|  [15]   | `Plan` selects nodes, a Job per node cordons, upgrades, uncordons, concurrency bound            | `pkg/upgrade/plan/plan.go`, `pkg/upgrade/handle_upgrade.go`, `pkg/upgrade/job/job.go`                                                  |     No      |
|  [16]   | Nodes as Docker containers, clusters inside a namespace, control planes as pods                 | None for production                                                                                                                    |     No      |
|  [17]   | Gateway, HTTPRoute, and policy objects                                                          | Conformance profiles of `kubernetes-sigs/gateway-api`                                                                                  |     Yes     |
|  [18]   | Providers read routes from files, Docker labels, and Gateway API                                | Run already as the reverse proxy part                                                                                                  |     Yes     |
|  [19]   | Controller translates routes into Envoy xDS                                                     | Not read                                                                                                                               |     No      |
|  [20]   | eBPF datapath, Envoy for routes                                                                 | Not read                                                                                                                               |     No      |
|  [21]   | Mesh control plane                                                                              | None                                                                                                                                   |     No      |
|  [22]   | Controller writes NGINX configuration                                                           | Not read                                                                                                                               |     No      |
|  [23]   | Controller on Envoy                                                                             | Not read                                                                                                                               |     No      |
|  [24]   | Controller on Envoy                                                                             | Not read                                                                                                                               |     No      |
|  [25]   | Controllers on HAProxy and Kong                                                                 | None                                                                                                                                   |     No      |
|  [26]   | Rust proxy for routes, MCP, and agent traffic                                                   | Not read                                                                                                                               |     No      |
|  [27]   | Ingress objects into NGINX configuration                                                        | None: retired                                                                                                                          |     No      |
|  [28]   | Host path volumes created per claim                                                             | None: Zirbana binds local PersistentVolumes itself                                                                                     |     No      |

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

| [INDEX] | [PEER]                 | [COVERS]                                         | [FORM]              | [LICENSE]       | [RELEASE]                      | [ACTIVITY]                               |
| :-----: | :--------------------- | :----------------------------------------------- | :------------------ | :-------------- | :----------------------------- | :--------------------------------------- |
|  [01]   | Lima                   | Linux guests on Apple's Virtualization framework | Go program          | Apache-2.0      | v2.3.0, 2026-11-06             | Maintained                               |
|  [02]   | Colima                 | Docker in a Lima guest, a profile per runtime    | Go program          | MIT             | v0.10.3, 2026-06-04            | Pushed 2026-10-13                        |
|  [03]   | OrbStack               | Docker and Linux machines on one shared kernel   | Closed program      | Proprietary     | 2.2.5, 2026-10-23              | Maintained                               |
|  [04]   | Apple `container`      | Lightweight VM per Linux container               | Swift program       | Apache-2.0      | 1.7.1, 2026-11-06              | Maintained, macOS 26 and later           |
|  [05]   | Containerization       | Apple's Swift package under `container`          | Swift library       | Apache-2.0      | 0.33.3, 2026-06-01, prerelease | Maintained                               |
|  [06]   | Podman machine         | Podman in a guest by `applehv` or `libkrun`      | Go program          | Apache-2.0      | v6.2.1, 2026-11-24             | Maintained                               |
|  [07]   | Docker Desktop         | Docker's own Mac product                         | Closed program      | Proprietary     | 4.100.1, 2026-11-23            | Maintained                               |
|  [08]   | Rancher Desktop        | Lima guest with containerd or Docker and K3s     | TypeScript app      | Apache-2.0      | v1.25.0, 2026-11-05            | Maintained                               |
|  [09]   | Finch                  | Lima guest with nerdctl                          | Go program          | Apache-2.0      | v1.19.0, 2026-09-16            | Maintained                               |
|  [10]   | libkrun                | VMM as a library, Hypervisor framework on Mac    | Rust library, C API | Apache-2.0      | v1.19.8, 2026-11-06            | Maintained, org `libkrun`                |
|  [11]   | krunkit                | libkrun VMs from a command line                  | Rust program        | Apache-2.0      | v1.3.2, 2026-07-03             | Maintained                               |
|  [12]   | vfkit, `Code-Hex/vz`   | Virtualization framework from Go                 | Go program, library | Apache-2.0, MIT | v0.6.4, v3.8.0                 | Maintained                               |
|  [13]   | `objc2-virtualization` | Virtualization framework from Rust               | Rust crate          | NOASSERTION     | 0.3.2, 2025-10-04              | Maintained, `madsmtm/objc2`              |
|  [14]   | microsandbox           | libkrun microVM sandboxes behind an API          | Rust program        | Apache-2.0      | v0.8.3, 2026-11-26             | Maintained                               |
|  [15]   | Tart                   | macOS and Linux VMs from OCI images              | Swift program       | NOASSERTION     | 2.42.0, 2026-11-17             | Maintained, repository now `openai/tart` |
|  [16]   | Multipass              | Ubuntu VMs                                       | C++ program         | GPL-3.0         | v1.17.2, 2026-11-18            | Maintained                               |
|  [17]   | Podman Desktop         | UI over Podman machine                           | TypeScript app      | Apache-2.0      | v1.31.0, 2026-11-18            | Maintained                               |

Mechanism, source worth mining, and whether Zirbana runs it as is:

| [INDEX] | [MECHANISM]                                                                       | [WORTH_MINING]                                                                                                                           | [RUN_AS_IS] |
| :-----: | :-------------------------------------------------------------------------------- | :--------------------------------------------------------------------------------------------------------------------------------------- | :---------: |
|  [01]   | Host agent per guest, guest agent reports listening ports, forwards over vsock    | `pkg/hostagent/hostagent.go`, `pkg/guestagent/guestagent_linux.go`, `pkg/portfwd/`, `pkg/driver/vz/vm_darwin.go`, `pkg/cidata/cidata.go` |     Yes     |
|  [02]   | Lima file per profile, Docker context written, inotify events sent into the guest | `environment/vm/lima/`, `environment/container/docker/daemon.go`, `daemon/process/inotify/`                                              |     No      |
|  [03]   | One VM, shared kernel, dynamic memory, a domain name per container                | Closed: behavior alone                                                                                                                   |     No      |
|  [04]   | VM per container, `vminitd` as PID 1, EXT4 written on the host                    | `Sources/Containerization/LinuxContainer.swift`, `VZVirtualMachineManager.swift`, `Vminitd.swift`, `vminitd/Sources/vminitd/`            |     No      |
|  [05]   | Same, and a Cloud Hypervisor manager for Linux hosts                              | `Sources/Containerization/CHVirtualMachineManager.swift`, `Sources/ContainerizationEXT4/`                                                |     No      |
|  [06]   | Guest through vfkit or krunkit, gvproxy for networking                            | `pkg/machine/` of `podman-container-tools/podman`, not read                                                                              |     No      |
|  [07]   | Closed VM with Docker Engine; 4.100 moves installs to the containerd image store  | None                                                                                                                                     |     No      |
|  [08]   | Lima guest driven by an Electron app                                              | None                                                                                                                                     |     No      |
|  [09]   | Lima guest with a fixed configuration                                             | None                                                                                                                                     |     No      |
|  [10]   | VMM linked in process, virtio-fs and vsock devices                                | `src/vmm/src/builder.rs`, `src/devices/src/virtio/fs/`, `src/devices/src/virtio/vsock/`                                                  |   Library   |
|  [11]   | libkrun from a command line, GPU by Venus                                         | None beyond libkrun                                                                                                                      |     No      |
|  [12]   | Virtualization framework bound to Go                                              | None: Go                                                                                                                                 |     No      |
|  [13]   | Generated Objective-C bindings                                                    | `crates/objc2-virtualization` of `madsmtm/objc2`                                                                                         |   Library   |
|  [14]   | libkrun guests per sandbox, image layers mounted                                  | Not read                                                                                                                                 |     No      |
|  [15]   | VM images pushed and pulled as OCI artifacts                                      | None                                                                                                                                     |     No      |
|  [16]   | Ubuntu images through QEMU or the framework                                       | None                                                                                                                                     |     No      |
|  [17]   | UI                                                                                | None                                                                                                                                     |     No      |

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

Strongest peer: Lima, which Zirbana runs as is. Zirbana's own work: the guest file, sizes, release, start at login, and restart as plan steps, already built. Linking libkrun or `objc2-virtualization` would replace `limactl` with a VMM in the engine's process, a trial owed before any ruling. Reshapes nothing built: `crates/drivers/src/docker/guest.rs` and `crates/planner/src/docker/guest.rs` hold Lima's form, which `research/lima-alone.md` tried.

## [05]-[BUILDS_AND_IMAGES]

Image builders, BuildKit clients, image tools, distribution without a registry, and registries:

| [INDEX] | [PEER]                   | [COVERS]                                       | [FORM]          | [LICENSE]  | [RELEASE]                              | [ACTIVITY]                                     |
| :-----: | :----------------------- | :--------------------------------------------- | :-------------- | :--------- | :------------------------------------- | :--------------------------------------------- |
|  [01]   | BuildKit                 | Build solver of Docker and others              | Go daemon       | Apache-2.0 | v0.35.1, 2026-11-19                    | Maintained, Dockerfile 1.29.0                  |
|  [02]   | buildx                   | BuildKit client of Docker's CLI                | Go program      | Apache-2.0 | v0.39.1, 2026-11-19                    | Maintained                                     |
|  [03]   | `bollard-buildkit-proto` | BuildKit's messages for Rust                   | Rust crate      | Apache-2.0 | 0.9.2, with `bollard` v0.21.1          | Maintained                                     |
|  [04]   | `buildkit-client`        | BuildKit gRPC client with a session            | Rust crate      | Apache-2.0 | 0.1.4, 2025-11-10                      | Pushed 2026-03-03, 12 stars                    |
|  [05]   | `buildkit-llb`           | LLB graphs in Rust                             | Rust crate      | None read  | 0.2.0, 2020-03-04                      | Dead                                           |
|  [06]   | Railpack                 | Image from source with no build file           | Go program      | MIT        | v0.44.0, 2026-11-26                    | Maintained                                     |
|  [07]   | Nixpacks                 | Same, over Nix                                 | Rust program    | MIT        | v1.41.0, 2025-10-24                    | Maintenance mode, Railpack replaces            |
|  [08]   | Cloud Native Buildpacks  | Detect, build, export, rebase                  | Go programs     | Apache-2.0 | pack v0.40.11, lifecycle v0.21.30      | Maintained                                     |
|  [09]   | ko                       | Go binary layered onto a base, no daemon       | Go program      | Apache-2.0 | v0.19.1, 2026-06-29                    | Maintained                                     |
|  [10]   | Jib                      | Java build layered onto a base                 | Java plugin     | Apache-2.0 | Gradle v3.5.4, 2026-07-14              | Maintained                                     |
|  [11]   | .NET SDK containers      | `dotnet publish` to an image                   | C# in the SDK   | MIT        | With each .NET SDK                     | Maintained in `dotnet/sdk`                     |
|  [12]   | Depot                    | Hosted BuildKit builders                       | Go CLI, service | MIT        | v2.103.33, 2026-11-20                  | Maintained                                     |
|  [13]   | Dagger                   | Engine over BuildKit, SDK per language         | Go engine       | Apache-2.0 | v0.21.12, 2026-11-17                   | Maintained                                     |
|  [14]   | nix2container            | Image from a Nix closure, layers by popularity | Nix and Go      | Apache-2.0 | v1.1.0, 2026-09-24                     | Maintained                                     |
|  [15]   | `rules_oci`, `rules_img` | Images in Bazel                                | Starlark and Go | Apache-2.0 | v2.3.5, v0.3.27                        | Maintained                                     |
|  [16]   | apko, melange            | Image from APK packages, packages from YAML    | Go programs     | Apache-2.0 | v1.5.4, v0.66.0                        | Maintained                                     |
|  [17]   | buildah                  | OCI builds with no daemon                      | Go program      | Apache-2.0 | v1.46.1, 2026-11-11                    | Maintained                                     |
|  [18]   | kaniko                   | Builds inside a container                      | Go program      | Apache-2.0 | Chainguard fork v1.25.24, 2026-11-18   | Google's archived 2025-06, fork in maintenance |
|  [19]   | werf                     | Builds and deploys from Git under rules        | Go program      | Apache-2.0 | v3.13.1, 2026-11-18, prerelease        | Maintained                                     |
|  [20]   | Earthly                  | Earthfile builds over BuildKit                 | Go program      | MPL-2.0    | v0.8.16, 2025-07-16                    | Maintenance mode since 2025-04-16              |
|  [21]   | cargo-chef               | Cargo dependency layer from a recipe           | Rust program    | Apache-2.0 | v0.1.78, 2026-08-12                    | Maintained                                     |
|  [22]   | Image tools              | Copy, inspect, push, OCI layouts               | Go and Rust     | Apache-2.0 | See below                              | Maintained                                     |
|  [23]   | unregistry               | Image pushed over SSH into a host's store      | Go program      | Apache-2.0 | v0.4.3, 2026-06-12                     | Maintained                                     |
|  [24]   | Spegel                   | Nodes serve each other's images                | Go daemon       | MIT        | v0.8.2, 2026-11-25                     | Maintained, inside K3s                         |
|  [25]   | Dragonfly, Kraken        | Peer-to-peer image distribution                | Go and Rust     | Apache-2.0 | v2.5.4, v0.1.37                        | Maintained                                     |
|  [26]   | distribution             | Reference OCI registry                         | Go program      | Apache-2.0 | v3.1.2, 2026-09-24                     | Maintained                                     |
|  [27]   | zot                      | OCI-native registry with sync and dedupe       | Go program      | Apache-2.0 | v2.1.23, 2026-11-02                    | Maintained                                     |
|  [28]   | Harbor                   | Registry with projects, replication, scanning  | Go service      | Apache-2.0 | v2.16.0, 2026-11-10                    | Maintained                                     |
|  [29]   | Trow                     | Registry in Rust                               | Rust program    | Apache-2.0 | Tag v0.10.0, release v0.7.2 2025-02-21 | Pushed 2026-11-16                              |

Image tools of row [22]: `go-containerregistry` v0.22.1 (2026-09-04), regclient v0.11.7 (2026-10-21), ORAS v1.4.0 (2026-11-17), skopeo v1.25.2 (2026-11-16), and in Rust `oci-client` 0.18.0 (2026-09-28), `oci-spec` v0.10.0 (2026-05-27, linked today), and `ocidir` v0.9.0 (2026-11-17, `bootc-dev/ocidir-rs`).

Mechanism, source worth mining, and whether Zirbana runs it as is:

| [INDEX] | [MECHANISM]                                                                                                             | [WORTH_MINING]                                                                                                                                                 | [RUN_AS_IS] |
| :-----: | :---------------------------------------------------------------------------------------------------------------------- | :------------------------------------------------------------------------------------------------------------------------------------------------------------- | :---------: |
|  [01]   | Frontend lowers input to LLB, solver caches by content, exporters write images                                          | `frontend/dockerfile/dockerfile2llb/convert.go`, `source/git/source.go`, `cache/remotecache/gha/gha.go`, `exporter/containerimage/export.go`, `solver/jobs.go` |     Yes     |
|  [02]   | Client with drivers, bake files, sessions                                                                               | None beyond BuildKit                                                                                                                                           |     No      |
|  [03]   | Generated prost messages                                                                                                | Linked today                                                                                                                                                   |   Library   |
|  [04]   | Solve with a served session: auth, file sync                                                                            | `src/session/auth.rs`, `src/builder.rs`, `src/client.rs` of `arcboxlabs/buildkit-client`                                                                       |     No      |
|  [05]   | LLB built in Rust                                                                                                       | None: dead                                                                                                                                                     |     No      |
|  [06]   | Providers detect, a plan of steps, layers, and caches is the middle form, LLB written from it, also a BuildKit frontend | `core/plan/plan.go`, `core/plan/step.go`, `core/plan/layer.go`, `core/generate/`, `buildkit/build_llb/build_graph.go`, `buildkit/frontend.go`                  |     No      |
|  [07]   | Providers write a Nix and Dockerfile plan                                                                               | `src/providers/` of `railwayapp/nixpacks`, superseded                                                                                                          |     No      |
|  [08]   | Detector, analyzer, restorer, builder, exporter phases; rebase swaps base layers                                        | `phase/detector.go`, `phase/exporter.go`, `phase/rebaser.go`                                                                                                   |     No      |
|  [09]   | `go build` per platform, layer appended with go-containerregistry                                                       | `pkg/build/gobuild.go`, `pkg/build/layer.go`, `pkg/publish/default.go`                                                                                         |     No      |
|  [10]   | Dependencies, resources, and classes as separate cached layers                                                          | `jib-core/.../builder/steps/BuildAndCacheApplicationLayerStep.java`, `BuildImageStep.java`                                                                     |     No      |
|  [11]   | Publish output layered onto a base, pushed or loaded by HTTP                                                            | `src/Containers/Microsoft.NET.Build.Containers/Layer.cs`, `ImageBuilder.cs`, `Registry/`, `LocalDaemons/`                                                      |     No      |
|  [12]   | Remote BuildKit with a persistent cache per project                                                                     | None: hosted                                                                                                                                                   |     No      |
|  [13]   | GraphQL API over BuildKit, objects are typed results, generated clients                                                 | `core/container.go`, `core/schema/container.go`, `engine/server/`                                                                                              |     No      |
|  [14]   | Nix closure split into layers by reference popularity, streamed with no tarball                                         | `nix/graph.go`, `cmd/layers.go`                                                                                                                                |     No      |
|  [15]   | Hermetic layers from Bazel outputs                                                                                      | None                                                                                                                                                           |     No      |
|  [16]   | Packages resolved and laid down as layers, bit-for-bit reproducible                                                     | `pkg/build/build.go`, `pkg/build/layers.go`, `pkg/apk/apk/implementation.go`                                                                                   |     No      |
|  [17]   | Containerfile steps by a library, no daemon                                                                             | `imagebuildah/stage_executor.go`                                                                                                                               |     No      |
|  [18]   | Dockerfile run in user space                                                                                            | None: maintenance                                                                                                                                              |     No      |
|  [19]   | Stages keyed by Git content, giterminism refuses unstated inputs                                                        | `pkg/build/conveyor.go`, `pkg/giterminism_manager/manager.go`, `pkg/storage/manager/storage_manager.go`                                                        |     No      |
|  [20]   | Earthfile targets over BuildKit                                                                                         | None: maintenance                                                                                                                                              |     No      |
|  [21]   | Manifests and lockfile reduced to a recipe, dependencies built in their own layer                                       | `src/recipe.rs`, `src/skeleton/` of `LukeMathWalker/cargo-chef`, not read                                                                                      |     No      |
|  [22]   | Registry API clients and OCI layout writers                                                                             | `oci-client` for pushes and pulls in Rust; `ocidir-rs` for archives                                                                                            |   Library   |
|  [23]   | Registry served from a remote daemon's containerd store, `docker pussh` sends missing layers                            | `internal/storage/containerd/registry.go`, `blobwriter.go`, `manifest.go`, `docker-pussh`                                                                      |     No      |
|  [24]   | Containerd content announced on a libp2p DHT, pulls mirrored to a peer                                                  | `pkg/routing/libp2p/libp2p.go`, `pkg/state/state.go`, `pkg/oci/client.go`, `pkg/registry/registry.go`                                                          |     Yes     |
|  [25]   | Seed peers and trackers                                                                                                 | None: datacenter scale                                                                                                                                         |     No      |
|  [26]   | Blob and manifest store, proxy cache, garbage collection                                                                | `registry/storage/linkedblobstore.go`, `registry/proxy/proxyblobstore.go`, `registry/storage/garbagecollect.go`                                                |     Yes     |
|  [27]   | OCI layout on disk, sync extension mirrors upstreams                                                                    | `pkg/extensions/sync/`, `pkg/storage/`                                                                                                                         |     No      |
|  [28]   | Projects, replication, scanning                                                                                         | None                                                                                                                                                           |     No      |
|  [29]   | Registry on Rust                                                                                                        | Not read                                                                                                                                                       |     No      |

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

| [INDEX] | [PEER]             | [COVERS]                                         | [FORM]            | [LICENSE]           | [RELEASE]                      | [ACTIVITY]                                        |
| :-----: | :----------------- | :----------------------------------------------- | :---------------- | :------------------ | :----------------------------- | :------------------------------------------------ |
|  [01]   | Tailscale SSH      | SSH by tailnet identity and grants               | Go daemon         | BSD-3-Clause        | v1.106.1, tagged 2026-11-24    | Maintained                                        |
|  [02]   | Tailscale Aperture | Gateway for agents, MCP endpoints over a tailnet | Hosted service    | Proprietary         | GA 2026-08-26                  | Maintained                                        |
|  [03]   | `tailscale-rs`     | Tailscale node as a Rust library, like `tsnet`   | Rust crate        | BSD-3-Clause        | 0.7.1, 2026-11-06              | Preview, marked unstable and insecure             |
|  [04]   | libtailscale       | `tsnet` as a C library                           | Go with C API     | BSD-3-Clause        | No releases, pushed 2026-11-26 | Maintained                                        |
|  [05]   | Headscale          | Tailscale control server                         | Go program        | BSD-3-Clause        | v0.29.8, 2026-11-26            | Maintained                                        |
|  [06]   | Teleport           | Access proxy with SSH certificates and recording | Go service        | AGPL-3.0            | v18.11.10, 2026-11-16          | Maintained, binaries under a size-limited license |
|  [07]   | Boundary           | Session broker for people                        | Go service        | NOASSERTION         | v0.21.3, 2026-04-30            | Community edition archived 2026-10-08             |
|  [08]   | Warpgate           | SSH, HTTPS, and database bastion                 | Rust program      | Apache-2.0          | v0.30.6, 2026-11-19            | Maintained, v0.31.0-beta.3                        |
|  [09]   | sshx               | Shared terminal in a browser                     | Rust program      | MIT                 | v0.4.1, 2025-02-12             | Pushed 2026-09-21                                 |
|  [10]   | upterm, tmate      | Shared terminal through a relay                  | Go and C programs | Apache-2.0 (upterm) | upterm v0.41.1, 2026-11-05     | Maintained, tmate pushed 2026-10-06               |
|  [11]   | ShellHub           | SSH gateway to agents on devices                 | Go service        | Apache-2.0          | v0.32.0, 2026-11-26            | Maintained                                        |
|  [12]   | sshpiper           | SSH reverse proxy by user                        | Go program        | MIT                 | v1.6.2, 2026-11-20             | Maintained                                        |
|  [13]   | JumpServer         | Bastion with a web console                       | Python service    | GPL-3.0             | v5.2.1, 2026-11-20             | Maintained                                        |
|  [14]   | Pomerium           | Identity-aware proxy with native SSH             | Go program        | Apache-2.0          | v0.34.2, 2026-11-25            | Maintained                                        |
|  [15]   | NetBird            | WireGuard network with SSH                       | Go daemon         | NOASSERTION         | v0.84.0, 2026-11-27            | Maintained                                        |
|  [16]   | iroh               | Dial by public key over QUIC with relays         | Rust crate        | Apache-2.0          | v1.5.0, 2026-11-19             | Maintained                                        |
|  [17]   | step-ca            | SSH and X.509 certificate authority              | Go program        | Apache-2.0          | v0.30.2, 2026-03-23            | Maintained                                        |
|  [18]   | cloudflared        | Access for SSH through Cloudflare                | Go program        | Apache-2.0          | 2026.11.2, 2026-11-23          | Maintained                                        |
|  [19]   | wush               | Peer file and shell transfer over DERP           | Go program        | CC0-1.0             | v0.4.1, 2025-01-07             | Dormant                                           |
|  [20]   | `russh`            | SSH client and server in Rust                    | Rust crate        | Apache-2.0          | v0.65.4, 2026-11-21            | Maintained, `warp-tech/russh`                     |

Mechanism, source worth mining, and whether Zirbana runs it as is:

| [INDEX] | [MECHANISM]                                                                                                | [WORTH_MINING]                                                                                                | [RUN_AS_IS] |
| :-----: | :--------------------------------------------------------------------------------------------------------- | :------------------------------------------------------------------------------------------------------------ | :---------: |
|  [01]   | `tailscaled` answers port 22 on the tailnet address, grants decide the user, an incubator runs the session | `ssh/tailssh/tailssh.go`, `ssh/tailssh/incubator.go`, `tailcfg/tailcfg.go`                                    |     Yes     |
|  [02]   | Hosted gateway with logs of each agent's calls                                                             | Closed                                                                                                        |     No      |
|  [03]   | Control client, DERP, disco, and WireGuard in Rust over a `smoltcp` netstack                               | `crates/control_plane/ts_control/`, `crates/net/overlay/ts_netstack_smoltcp/`, `crates/net/underlay/ts_derp/` |   Library   |
|  [04]   | Go `tsnet` behind C functions                                                                              | None beyond `tsnet/tsnet.go` of `tailscale/tailscale`                                                         |     No      |
|  [05]   | Open control server speaking Tailscale's protocol                                                          | Not read                                                                                                      |     No      |
|  [06]   | Short-lived certificates from a CA, `tbot` issues them to machines and agents                              | `lib/sshca/sshca.go`, `lib/tbot/tbot.go`, `lib/srv/regular/sshserver.go`                                      |     No      |
|  [07]   | Broker issues sessions to targets                                                                          | None: archived                                                                                                |     No      |
|  [08]   | `russh` server and client, a target per role, sessions recorded                                            | `warpgate-protocol-ssh/src/client/`, `warpgate-protocol-ssh/src/channel_audit.rs`, `warpgate-ca/src/lib.rs`   |     No      |
|  [09]   | Encrypted terminal streams relayed by a server mesh                                                        | `crates/sshx-server/src/session.rs`, `crates/sshx-server/src/state/mesh.rs`                                   |     No      |
|  [10]   | Relay forwards a shared session                                                                            | None                                                                                                          |     No      |
|  [11]   | Agent on each device dials the gateway                                                                     | Not read                                                                                                      |     No      |
|  [12]   | Upstream chosen per user by plugin                                                                         | None                                                                                                          |     No      |
|  [13]   | Web terminal with assets and approvals                                                                     | None                                                                                                          |     No      |
|  [14]   | SSH sessions authorized by identity policy                                                                 | Not read                                                                                                      |     No      |
|  [15]   | WireGuard mesh with an embedded SSH server                                                                 | Not read                                                                                                      |     No      |
|  [16]   | Connections by node id, hole punching with relays                                                          | Not read                                                                                                      |   Library   |
|  [17]   | Certificates signed after identity checks                                                                  | None                                                                                                          |     No      |
|  [18]   | Tunnel to Cloudflare's edge, Access checks identity                                                        | None                                                                                                          |     No      |
|  [19]   | DERP-relayed peer link                                                                                     | None: dormant                                                                                                 |     No      |
|  [20]   | Async SSH protocol                                                                                         | Linked today                                                                                                  |   Library   |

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

| [INDEX] | [ROW]                                 | [FINDING]                                                                                                      |
| :-----: | :------------------------------------ | :------------------------------------------------------------------------------------------------------------- |
|  [01]   | [07] NixOS, comin, nixos-anywhere     | Lacks system-manager (NixOS modules on any Linux, Rust engine) and deploy-rs, whose 1.0.0 holds the rollback   |
|  [02]   | [09] Kamal, Coolify, Dokploy, Uncloud | "No drift" misstates Uncloud, which plans each deploy against running containers; Komodo, absent, diffs Git    |
|  [03]   | [09] and [10]                         | Lack Docker Compose v5, whose reconcile and planner are the nearest design to Zirbana's `planner`              |
|  [04]   | [10] Dokku                            | Holds; its K3s scheduler is a second configuration, not the same rows                                          |
|  [05]   | [12] Lima, Colima                     | Lacks OrbStack, Apple `container` with its Swift Containerization package, and libkrun as a Rust library VMM   |
|  [06]   | [05] Alchemy                          | Its v2 betas add `docker` with Swarm, `kubernetes`, and `hetzner` packages, widening what it covers            |
|  [07]   | [03] Aspire                           | Its Compose publisher with `aspire-ssh-deploy` deploys to a remote Docker host, still with no machine baseline |
|  [08]   | [23] Railpack, Buildpacks             | Lacks Nixpacks's maintenance state and Railpack's BuildKit frontend form                                       |
|  [09]   | [25] .NET SDK, ko, Jib                | Lacks nix2container and apko, which assemble images from a package closure with no Dockerfile                  |
|  [10]   | Absent                                | Clusters: K3s alternatives (k0s, Talos, RKE2), k0sctl, system-upgrade-controller, Spegel, kube-rs              |
|  [11]   | Absent                                | Remote access: Tailscale SSH and `tailscale-rs`, Teleport, Warpgate; Boundary's community edition archived     |
|  [12]   | Absent                                | Image transport with no registry: unregistry, Spegel                                                           |
|  [13]   | Absent                                | Swarm, Nomad, and Podman Quadlet as no-cluster schedulers                                                      |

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

| [INDEX] | [URL]                                                                                                                                 | [DATE]     |
| :-----: | :------------------------------------------------------------------------------------------------------------------------------------ | :--------- |
|  [01]   | <https://nixos.org/blog/announcements/2026/nixos-2605/>                                                                               | 2026-05-30 |
|  [02]   | <https://github.com/nlewo/comin>                                                                                                      | 2026-07-19 |
|  [03]   | <https://github.com/serokell/deploy-rs>                                                                                               | 2026-10-19 |
|  [04]   | <https://github.com/numtide/system-manager>                                                                                           | 2026-03-12 |
|  [05]   | <https://github.com/siderolabs/talos>                                                                                                 | 2026-11-24 |
|  [06]   | <https://github.com/coreos/butane>                                                                                                    | 2026-07-07 |
|  [07]   | <https://github.com/bootc-dev/bootc>                                                                                                  | 2026-11-20 |
|  [08]   | <https://github.com/basecamp/kamal>                                                                                                   | 2026-06-18 |
|  [09]   | <https://dennmart.com/articles/using-kamal-local-registry-for-simpler-deployments/>                                                   | 2025-10-30 |
|  [10]   | <https://github.com/psviderski/uncloud>                                                                                               | 2026-11-06 |
|  [11]   | <https://psviderski.substack.com/p/a-year-of-building-uncloud>                                                                        | 2026-01-24 |
|  [12]   | <https://github.com/docker/compose>                                                                                                   | 2026-11-27 |
|  [13]   | <https://www.virtualizationhowto.com/2026/03/is-docker-swarm-still-safe-in-2026/>                                                     | 2026-03-23 |
|  [14]   | <https://github.com/coollabsio/coolify/discussions/9015>                                                                              | 2026-03-16 |
|  [15]   | <https://github.com/davidfowl/aspire-ssh-deploy>                                                                                      | 2026-05-06 |
|  [16]   | <https://github.com/dotnet/aspire/issues/11209>                                                                                       | 2025-09-02 |
|  [17]   | <https://github.com/moghtech/komodo>                                                                                                  | 2026-10-22 |
|  [18]   | <https://github.com/mighty840/orca>                                                                                                   | 2026-11-19 |
|  [19]   | <https://vitor.ws/blog/oxploy_my_own_dokploy_in_rust>                                                                                 | 2026-11-02 |
|  [20]   | <https://falak.sh/blog/introducing-falak/>                                                                                            | 2026-09-28 |
|  [21]   | <https://github.com/k3s-io/k3s>                                                                                                       | 2026-11-03 |
|  [22]   | <https://github.com/k0sproject/k0sctl>                                                                                                | 2026-11-27 |
|  [23]   | <https://github.com/rancher/system-upgrade-controller>                                                                                | 2026-11-14 |
|  [24]   | <https://crates.io/crates/kube>                                                                                                       | 2026-11-24 |
|  [25]   | <https://kubernetes.io/blog/2025/11/11/ingress-nginx-retirement/>                                                                     | 2025-11-11 |
|  [26]   | <https://github.com/kubernetes-sigs/gateway-api>                                                                                      | 2026-10-29 |
|  [27]   | <https://github.com/lima-vm/lima>                                                                                                     | 2026-11-06 |
|  [28]   | <https://alexandre-vazquez.com/orbstack/>                                                                                             | 2026-11-24 |
|  [29]   | <https://github.com/apple/container/discussions/1667>                                                                                 | 2026-06-09 |
|  [30]   | <https://docs.docker.com/desktop/release-notes/>                                                                                      | 2026-11-23 |
|  [31]   | <https://github.com/libkrun/libkrun>                                                                                                  | 2026-11-06 |
|  [32]   | <https://crates.io/crates/objc2-virtualization>                                                                                       | 2025-10-04 |
|  [33]   | <https://github.com/superradcompany/microsandbox>                                                                                     | 2026-11-26 |
|  [34]   | <https://github.com/moby/buildkit>                                                                                                    | 2026-11-19 |
|  [35]   | <https://crates.io/crates/buildkit-client>                                                                                            | 2025-11-10 |
|  [36]   | <https://github.com/railwayapp/railpack>                                                                                              | 2026-11-26 |
|  [37]   | <https://cloudploy.com/blog/nixpacks-vs-dockerfile>                                                                                   | 2026-11-25 |
|  [38]   | <https://github.com/chainguard-dev/kaniko>                                                                                            | 2025-06-05 |
|  [39]   | <https://earthly.alternative.to/>                                                                                                     | 2026-07-06 |
|  [40]   | <https://github.com/psviderski/unregistry>                                                                                            | 2026-06-12 |
|  [41]   | <https://github.com/spegel-org/spegel>                                                                                                | 2026-11-25 |
|  [42]   | <https://crates.io/crates/oci-client>                                                                                                 | 2026-09-28 |
|  [43]   | <https://tailscale.com/blog/tailscale-rs-rust-tsnet-library-preview>                                                                  | 2026-04-15 |
|  [44]   | <https://github.com/tailscale/tailscale-rs>                                                                                           | 2026-11-06 |
|  [45]   | <https://tailscale.com/blog/aperture-ga>                                                                                              | 2026-08-26 |
|  [46]   | <https://revisit.tech/blog/infrastructure-access-in-2026-revisit-teleport-boundary-and-warpgate-before-you-hand-out-another-ssh-key/> | 2026-10-31 |
|  [47]   | <https://github.com/hashicorp/boundary>                                                                                               | 2026-10-08 |
|  [48]   | <https://github.com/warp-tech/warpgate>                                                                                               | 2026-11-19 |
|  [49]   | <https://github.com/ekzhang/sshx>                                                                                                     | 2025-02-12 |
|  [50]   | <https://github.com/n0-computer/iroh>                                                                                                 | 2026-11-19 |
