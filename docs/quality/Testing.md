# [TESTING]

In shared work, the coordinator runs builds, lints and tests at checkpoints from the checkout root. Subagents work on sources alone. Group related changes and their callers in one run.

## [01]-[REGRESSIONS]

Start with a failure the caller can observe. A provider may accept a purchase and lose the reply. Resume the operation with the recorded identity and observe which resource the caller receives and how many purchases the provider accepted.

- Extend the smallest existing case that distinguishes the defect. Establish the failure before the fix and exercise the same case afterward
- Derive the expected outcome from the protocol or an independent example. Compare typed records, failure variants and durable effects
- Remove cases that match diagnostic text, repeat constants or confirm implementation details. Remove fixtures that lose their last consumer
- Use a controlled clock or an observed event for ordering. Reserve a real host for behavior that depends on its processes or services
- Reuse the deployment of a finished trial in a sweep, as [`over_deployments`](../../tests/crates/containers/docker/host/replacement.rs) does
- Start a trial from a new deployment when a used one lacks what the fault could destroy, such as a volume that Docker removes with its container
- Let the trial of a sweep without a fault assert that its program succeeds. A program that fails by itself otherwise passes as an interrupted one

Use [Rust benchmarks](../benchmarks/rust.md) for performance measurements.

## [02]-[COMMANDS]

Each package has one test target. Its `host` module holds the cases that need a real Docker Engine with API 1.57 or later, or the services of this machine. In `zirbana-cli`, the target `commands` runs the executable, and the target `host` takes definitions, plans, applies and sessions to a real Docker Engine. [Nextest](../../.config/nextest.toml) leaves the host cases out by default and runs them alone with `--profile host`, from the same build.

For `-p`, select the package whose manifest declares the `[[test]]` target. The [test packages](../../tests/crates/) for the project model, placement, provisioning, state, jobs, SSH and backup own their portable targets. For example, use `zirbana-project-tests` for the project model. The accounts, code host, DNS and Docker test packages supply fixtures. Select the product package for those suites.

| [INDEX] | [SCOPE]                        | [COMMAND]                                                                        |
| :-----: | :----------------------------- | :------------------------------------------------------------------------------- |
|  [01]   | Portable tests of a package    | `cargo nextest run -p <package> --all-features`                                  |
|  [02]   | All portable tests             | `cargo nextest run --workspace --all-features`                                   |
|  [03]   | Host suite of a package        | `cargo nextest run -p <package> --all-features --profile host`                   |
|  [04]   | All host suites                | `cargo nextest run --workspace --all-features --profile host`                    |
|  [05]   | Host cases by name             | `cargo nextest run -p <package> --all-features --profile host -E 'test(<name>)'` |
|  [06]   | Programs that must not compile | `cargo test --doc -p <package>`                                                  |
|  [07]   | Lint                           | `cargo clippy --workspace --all-targets --all-features --keep-going`             |
|  [08]   | Python and .NET SDKs           | `pytest`                                                                         |
|  [09]   | Python lint and types          | `ruff check` and `ty check`                                                      |
|  [10]   | TypeScript SDK                 | `node --test tests/sdks/typescript/zirbana/*.test.ts`                            |
|  [11]   | TypeScript lint and types      | `oxlint` and `tsc -p sdks/typescript/zirbana --noEmit`                           |

- Cargo skips targets with unmet `required-features` in a bulk run. Select the features of the target when narrowing a run
- Host suites of `hosts/ssh`, `infrastructure/state`, `messaging/jobs` and `storage/backup` belong to their test packages, such as `zirbana-ssh-tests`
- [Nextest](../../.config/nextest.toml) sets the process limits and timeouts of the host profile
- Mistakes a type rules out stand as programs in the documentation of the test package. ` ```compile_fail,E0521 ` states the expected error
- Take an image from a catalog with `zirbana_docker_tests::image`, which pulls it once for all cases
- Images that only fixtures use are in [`images.toml`](../../tests/crates/containers/docker/images.toml)
- [`images.sh`](../../tests/crates/containers/docker/images.sh) pulls the images of the engine's host suite before its first case
- `Service` starts a registry, an object store or a stand-in for a cloud. `own` and `unique_name` give Docker objects that go away with the case
- `Hierarchy` of `zirbana-dns-tests` starts the name servers of a parent and its zones, and a resolver that follows the delegation
- Connect to the Docker Engine at `engine_socket`, which is the one the `docker` command uses
- What all SDKs share stands in the JSON files under [`tests/sdks/`](../../tests/sdks/), one row for each exchange with the engine
- Each SDK plays those rows against [`engine.js`](../../tests/sdks/engine.js), which stands in for the engine and notes what it is sent
- `pytest` builds the [C# program](../../tests/sdks/dotnet/Zirbana.Engine/Program.cs) once and runs it for the cases of .NET
- `app::examples` of the host suite runs `generate` and the tests of [`orders`](../../examples/orders) and [`receipts`](../../examples/receipts)
- Both examples use the packages and crates of the checkout
- `remote::examples` deploys `orders` to a machine, which builds its image from those packages and downloads the .NET SDK for it
- Cases on what an app can do with a service lease it through [`zirbana-fixtures`](../../crates/definition/fixtures/README.md), as an app's tests do
- [`Container::order`](../../tests/crates/hosts/ssh/container.rs) boots a server from the user data of an order, with its distribution's cloud-init
- `launch_systems` beside it starts [machines](#03-machines) and signs in to each as `root`
- [`server.sh`](../../tests/crates/databases/postgres/server.sh) starts one PostgreSQL server for the cases of a run
- Cases create their own databases and roles there. One that changes the server itself starts an `OwnServer`
- [`cluster.sh`](../../tests/crates/containers/kubernetes/cluster.sh) starts one K3s server for the cases of a run, on a machine of its own
- `SharedCluster::namespace` gives a case its place there. Cases about a lost or drained node take a machine of their own into the cluster with `join`
- `before_first_change` lets a rival act between a read of the library and the change that follows
- `cut_after` ends a connection after so many changes
- [`Hosts`](../../tests/crates/containers/k3s/lib.rs) gives a case machines with K3s releases on their disks, and `replace` puts an empty one in
- [`World`](../../tests/crates/containers/k3s/world.rs) simulates hosts, etcd and nodes, and refuses each step that would take the quorum
- `--config 'env.PROPTEST_CASES="<count>"'` after `cargo nextest run` sets the sample count of property tests that state none

## [03]-[MACHINES]

Cases under [`tests/host/remote/`](../../tests/host/remote/) deploy to real machines. Each is a container that runs systemd, an SSH server and a Docker Engine of its own, with an address on a network of the case. [`machines.sh`](../../tests/crates/containers/docker/machines.sh) builds their image once, and a machine is ready within a second. In [`.config/nextest.toml`](../../.config/nextest.toml), `machines` prepares that image alone. `services` adds a volume with the images of the engine and `clusters` one with K3s, which all machines read. Give a suite the least it needs, as a new sandbox fills these volumes first.

Machines start from an overlay, which no kernel exports over NFS. With `--volume=/system` among the options of `Launch`, they start from a disk of their own, which also holds `/var/lib`, as the servers in the cases of `zirbana-volumes` do. A server exports each folder on the way to a shared one, so none of them may stand on the overlay.

[`Deployment`](../../tests/host/support/deployment.rs) holds the definition, the checkouts of its author and of a runner, and the machines of a case:

```rust
let shop = Deployment::on("left", ["web", "edge"]).await?;
let [web, edge] = &shop.machines;
shop.define(&apps, &environment)?;
shop.converge().await?;

let outage = edge.interrupt(Outage::PowerLoss).await?;
assert_eq!(web.served("example.org").await?, "page");
outage.end().await?;
```

- `Outage` takes the power of a machine, its time or its peers away until `end`
- Machines without power are silent, as in a cloud: nothing refuses a connection to them. Their disks stay, and `end` boots them again
- Frozen machines go on where they stopped, as a former leader does
- `web.intercept(&point, is_effect)` puts a [`Failpoint`](../../tests/faults/README.md) between the engine and the Docker of a machine
- `with_shared_state` keeps the state on a server that none of the machines holds, and `install_controller` installs a controller on one of them
- `web.components()` finds the containers of an app by its address in the definition. Names of containers belong to the engine and change with it
- `connecting(names, web, work)` replaces the `cloudflared` that starts on `web` during `work`, as only Cloudflare accepts the real one
- This stand-in takes the present token of the tunnel alone. Visitors go through the container of every connector Cloudflare counts as connected
- Nest one `connecting` per machine that starts a connector
- Connectors that stop during `work` take no new request and end after their last one. Cloudflare forgets them at once
- `visitors.download(host, &web)` keeps a request under way
- `names.start_authority(&shop.network)` starts a certificate authority that looks for its proofs in the zone of the case
- Engine and controllers reach this authority through the proxy of the suppliers, so they trust it like any other
- `names.suggest_renewal(&certificate)` makes that authority ask for one renewal now, as after a mass revocation
- `names.guide(&edge)` lets a controller on `edge` resolve the zone
- `Deployment::over(Network::public()?, ..)` gives machines public addresses. `join` on a second network then adds the private one at their supplier
- `shop.network.join(container)` puts a server beside the machines, and `web.publish(listener)` brings a listener of the case to one
- Sandbox firewalls drop every other way from a machine to the test host
- Commands on a machine block the thread of the case. Call them through `spawn_blocking` while the case itself has to answer a machine
- One deployment goes through steps that need each other. Independent outcomes get cases of their own where a deployment is cheap

## [04]-[SANDBOXES]

On Ogden, Navgan routes linked commands to the checkout's sandbox when a stream is a terminal or the caller sets `NAVGAN_ROUTE`. Forge sets it for agents. Linked commands include `cargo`, `pnpm`, `uv`, `dotnet`, `docker`, `pytest`, `ty`, `tsc` and `oxlint`. Navgan returns changed files. Macs run these commands locally.

Edit `devSandbox` in [`flake.nix`](../../flake.nix) to change the sandbox. Shell entry links the generated profile at `.cache/navgan/profile.toml`. A root `navgan.toml` can override individual settings.

- Type each command as usual. `node`, `ruff` and `git` run on this machine, and so do calls that need sources alone, such as `cargo fmt`
- Run the commands of a checkout in turn. A second one at the same time can take another sandbox and build from nothing there
- `docker` is the exception. It goes to the sandbox that holds the checkout's containers, also while another command runs there
- Pass variables to the sandbox with `navgan run env NAME=value <command>`
- Use `navgan run sh -c '<line>'` to run a shell line with the project's tools. `navgan run --sh '<line>'` skips `flakenv`
- In a plain `sh -c '<line>'`, only the programs above go there. The rest of the line changes this machine
- After a change to `flake.nix` or `flake.lock`, use `flakenv exec --current -- <command>` to refresh the shell before running the command
- Read the last line of a failed run. Above 30% CPU steal, repeat a case that failed on time before you look for a defect
- Run `navgan release` when the work in a checkout is finished
- Run a command on this machine with `NAVGAN=1 flakenv exec -- <command>`
