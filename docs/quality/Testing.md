# [TESTING]

In shared work, the coordinator runs builds, lints and tests at checkpoints from the checkout root. Subagents work on sources alone. Group related changes and their callers in one run.

## [01]-[REGRESSIONS]

Start with a failure the caller can observe. A provider may accept a purchase and lose the reply. Resume the operation with the recorded identity and observe which resource the caller receives and how many purchases the provider accepted.

- Extend the smallest existing case that distinguishes the defect. Establish the failure before the fix and exercise the same case afterward
- Derive the expected outcome from the protocol or an independent example. Compare typed records, failure variants and durable effects
- Remove cases that match diagnostic text, repeat constants or confirm implementation details. Remove fixtures that lose their last consumer
- Put cases with one question into a table of rows that read as sentences, as [`a_plan_refuses`](../../tests/crates/infrastructure/deployment/plan.rs)
- Give each mistake in a table of refusals an answer of its own. A row stays green with its defect if a later step returns the same error
- Take the answers of a stand-in from its supplier's published specification. Answers written after our struct cannot show that it is wrong
- Build definitions with `zirbana-declarations` and recorded state with `Snapshot::place`. JSON belongs in cases about decoding
- Hold each implementation of a contract to one law over drawn histories, as [`History`](../../tests/crates/messaging/jobs/delivery.rs) does for jobs
- State the parameter types of a closure in an `rstest` row, as the macro binds each argument before the call
- Lead programs that can meet through every switch between them with [`interleave`](../../tests/faults/README.md#02-rivals)
- Let the place such programs share be in use before they begin. A first use that sleeps runs them one after the other
- Use a controlled clock or an observed event for ordering. Reserve a real host for behavior that depends on its processes or services
- Reuse a finished trial's deployment in a sweep, as [`one_whole_version_answers…`](../../tests/crates/containers/docker/host/replacement.rs) does
- Start a trial from a new deployment when a used one lacks what the fault could destroy, such as a volume that Docker removes with its container
- Trials of a sweep share one thread. A `Drop` that waits for a server stops all of them, and the server may be waiting for one
- Let the trial of a sweep without a fault assert that its program succeeds. A program that fails by itself otherwise passes as an interrupted one

Use [Rust benchmarks](../benchmarks/rust.md) for performance measurements.

## [02]-[COMMANDS]

Each package has one test target. Its `host` module holds the cases that need a real Docker Engine with API 1.57 or later, or the services of this machine. In `zirbana-cli`, the target `commands` runs the executable, and the target `host` takes definitions, plans, applies and sessions to a real Docker Engine. Both drive its commands through [`commands.rs`](../../tests/host/support/commands.rs), under a time limit of their own. An operation one of them never calls is dead code there, so [`workers.rs`](../../tests/host/support/workers.rs) has what the host suite alone needs. [Nextest](../../.config/nextest.toml) leaves the host cases out by default and runs them alone with `--profile host`, from the same build.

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
|  [11]   | TypeScript lint and types      | `oxlint`, `tsc -p sdks/typescript/zirbana --noEmit` and `tsc -p tests`           |

- Cargo skips targets with unmet `required-features` in a bulk run. Select the features of the target when narrowing a run
- Host suites of `hosts/ssh`, `infrastructure/state`, `messaging/jobs` and `storage/backup` belong to their test packages, such as `zirbana-ssh-tests`
- [Nextest](../../.config/nextest.toml) sets the process limits and timeouts of the host profile
- Mistakes a type rules out stand as programs in the documentation of the test package. ` ```compile_fail,E0521 ` states the expected error
- Those of a definition stand in `misuse.ts` and `misuse.py` under [`tests/sdks/`](../../tests/sdks/), where `tsc` and `ty` fail once one is accepted
- Fixtures prepare what a case needs at its first use. Nextest names no suite for that
- [`prepare`](../../tests/crates/containers/docker/preparation.rs) runs a script once per run. Every case that asks gets its answer or its failure
- Scripts of `prepare` outlast the case that began them. A case that waits for one spends its own time
- Scripts get the name of an object as `$0`. Containers, networks and volumes with that name go when the run ends
- Built images and the volumes of machines outlast a run. A newer version removes those that no present run asked for
- Take an image from a catalog with `zirbana_docker_tests::image`, which pulls it once for all cases
- `Catalog` lists what the engine or a toolchain pulls. `pull` fetches a list before a case depends on it
- Images that only fixtures use are in [`images.toml`](../../tests/crates/containers/docker/images.toml)
- `Engine` of `zirbana-docker-tests` answers at a socket as a Docker Engine with an ID and volumes of your choice, and holds no containers
- `Proxy` beside it passes a Docker socket on, at a `socket` for a client or `DOCKER_HOST`
- `Proxy::intercept` puts a [`Failpoint`](../../tests/faults/README.md) before each `Call` a predicate selects, such as `Call::is_start`
- `Proxy::withdraw` takes the socket away. Both last until their `Interception` is dropped
- `intercepted(&engine, &point, Call::is_write)` gives a client with a proxy of its own
- `events_during(&engine, work)` answers with the result of `work` and what happened to the project's containers meanwhile
- `Service` starts a registry, an object store or a stand-in for a cloud. `own` and `unique_name` give Docker objects that go away with the case
- `Service::zot` is a registry with the referrers API, and it deletes nothing that an index names. `Service::registry` lacks both
- `ArchiveStore` of `zirbana-backup-tests` is an object store with a bucket for archives and the logins `WRITER` and `REMOVER`
- `on(&network)` joins it to the machines of a case, and `proxy()` gives it a second address
- `intercept(&point, StoreCall::is_upload)` of that proxy puts a `Failpoint` before the requests a predicate selects
- `Shelf` of `zirbana-accounts-tests` answers as one supplier, with the objects and prices of a case. `Suppliers` puts shelves behind their hosts
- `stock` takes the kind and ID of an object from its path. State the other fields of the case alone
- `counts` says how many objects of each kind a shelf holds, so that a case compares what a removal leaves with what stood before
- Open an account there with `accounts::aws`, `azure`, `digitalocean`, `google`, `incus` or `neon`
- `Shelf::github` answers for repository `acme/shop`. `publish("lag", &json!(3))` keeps the newest record out of its next 3 listings
- `CodeHosts` of `zirbana-code-hosts-tests` serves the repositories of a folder over HTTPS beside that shelf, as `github.com` does
- `answering` gives a stand-in an answer of the case, and `preceded` a rival's request before one it saw
- `interposed` puts a future of the case around a request, as work on a real server after the change
- Add `in_real_time` where such a server or another program takes part
- Without it, the clock of a stand-in runs a thousand times faster and ends the limits of the case
- `keeps_the_contract` holds a supplier to creation, adoption, release and removal. `sweep` of `Internet` loses each request of any other work in turn
- `Hierarchy` of `zirbana-dns-tests` starts the name servers of a parent and its zones, and a resolver that follows the delegation
- Connect to the Docker Engine at `engine_socket`, which is the one the `docker` command uses
- What all SDKs share stands in the JSON files under [`tests/sdks/`](../../tests/sdks/), one row for each exchange with the engine
- Each SDK plays those rows against [`engine.js`](../../tests/sdks/engine.js), which stands in for the engine and notes what it is sent
- `pytest` builds the [C# program](../../tests/sdks/dotnet/Zirbana.Engine/Program.cs) once and runs it for the cases of .NET
- `app::examples` of the host suite runs `generate` and the tests of [`orders`](../../examples/orders) and [`receipts`](../../examples/receipts)
- Both examples use the packages and crates of the checkout
- Cases on what an app can do with a service lease it through [`zirbana-fixtures`](../../crates/definition/fixtures/README.md), as an app's tests do
- [`Container::order`](../../tests/crates/hosts/ssh/container.rs) boots a server from the user data of an order, with its distribution's cloud-init
- `launch_systems` beside it starts [machines](#03-machines) and signs in to each as `root`
- `SharedServer::of_this_run` starts one PostgreSQL server for the cases of a run. Its log is in `/tmp/zirbana-tests.postgres.log`, also after the run
- `SharedServer::of_the_oldest_version` starts one of PostgreSQL 18 beside it, with its log in `/tmp/zirbana-tests.postgres_18.log`
- `SharedServer::database` creates a database there. It goes with its value, as does each one whose name begins with its name
- Roles stay on that server until the run ends
- Start an `OwnServer` for a case that changes the server itself
- `SharedCluster::of_this_run` starts one K3s server for the cases of a run, on a machine of its own
- `SharedCluster::with_namespace` gives a case its place there. `join` takes a machine of the case into the cluster, whose node it can lose or drain
- `behind` puts a [`Failpoint`](../../tests/faults/README.md) before each change of a namespace, for a rival or a connection that is cut
- [`Hosts`](../../tests/crates/containers/k3s/lib.rs) gives a case machines with K3s releases on their disks, and `replace` puts an empty one in
- [`World`](../../tests/crates/containers/k3s/world.rs) simulates hosts, etcd and nodes, and refuses each step that would take the quorum
- `--config 'env.PROPTEST_CASES="<count>"'` after `cargo nextest run` sets the sample count of property tests that state none

## [03]-[MACHINES]

Cases under [`tests/host/remote/`](../../tests/host/remote/) deploy to real machines. Each is a container that runs systemd, an SSH server and a Docker Engine of its own, with an address on a network of the case. [`SystemContainer::boot`](../../tests/crates/containers/docker/systems.rs) builds their image once, and a machine is ready within a second. `volume` of `Launch` adds what all machines read: `Volume::Images` has the images of the engine and `Volume::K3s` the releases of K3s. Name one only where the case needs it, as a new sandbox fills these volumes in up to ten minutes.

Machines start from an overlay, which no kernel exports over NFS. With `--volume=/system` among the options of `Launch`, they start from a disk of their own, which also holds `/var/lib`, as the servers in the cases of `zirbana-volumes` do. A server exports each folder on the way to a shared one, so none of them may stand on the overlay.

[`Deployment`](../../tests/host/support/deployment.rs) holds the definition, the checkouts of its author and of a runner, and the machines of a case:

```rust
let shop = Deployment::on("left", ["web", "edge"]).await?;
let [web, edge] = &shop.machines;
let page = site("web", "page");
shop.deploy(&shop.backend().apps(&page).environments(shop.serving(&page, web))).await?;

let outage = edge.interrupt(Outage::PowerLoss).await?;
assert_eq!(web.served("example.org").await?, "page");
outage.end().await?;
```

- `backend()` has the name and state store of the case, and `production()` its machines. `hosting(machines)` takes others in their place
- `deploy` declares a backend and applies it whole. `declare` writes it alone, before a command of the case, and `converge` applies it once more
- Add everything else with the [builders](../../crates/definition/declarations/README.md)
- `serving(&app, web)` is that environment with a private route to the app, which runs twice on `web`
- Machines are handles too, as in `place(&app).on(edge)` and `ingress([web, edge])`. `edge.handle()` takes settings such as `upkeep`
- [`programs`](../../tests/host/support/programs.rs) has a server for one page, as an app or a container, a file server and programs that only run
- [`Checkout`](../../tests/host/support/checkout.rs) is a folder on this computer, with the local Docker Engine and an `up` that follows edits
- Both have a `Workspace`: `backend`, `declare`, `converge`, `deploy`, `write`, `engine`, `answer`, `state` and `store`
- `path` names a file in the home of their commands
- `Login::issued(&state, "shop_db")` is the recorded login of a share, and `administrator` that of its server
- `database()` and `keys()` connect with such a login
- `Tenant::recorded(&state, "shop")` has the logins of a `tenant` to its database, keys and files
- `through(web)` leads a `Login` or a `Tenant` to a machine, and `asked_by` asks for the data of one with the login of another
- Add to `shop.author.credentials` what commands and controllers have to know. `shop.elsewhere(&[..])` runs a command in the folder of the runner
- `page(&up.session, &site)`, `serving` and `container` take an app with one process, or `site.select("web")`
- Pass `site.address()` or `api.select(&db).address()?` to a command and compare with it, so that a case names each thing once
- `shop.engine(&[..])` is a command. One of the operations below ends it, within 2 minutes
- `text()` gives what a successful command printed. `answer`, `answered`, `recorded` and `report` add `--json`
- `answer::<T>()` decodes the answer, and `answered::<T>()` that of a command that may fail, beside its exit status
- `recorded::<T>()` reads what an `apply` or a command with `--apply` reports, and `report()` the engine's own `Outcome` of a deployment
- `refused(ExitCode::DataErr)` gives the diagnostics of a command that ends with that status, `within(limit)` the plain output under another limit
- `start()` gives a command under way, and the operations above end that one too
- `until(event)`, `hears(notice)` and `paused(pause)` wait beside a command under way, and fail with its last output when it ends first
- `submitted()` gives the ID of the run it began, and `shop.run(Action::Follow, id)` is a command on that run from the folder of the runner
- `eventually(visit)` repeats a visit until it succeeds, and ends with its last failure after 2 minutes
- `settles(observe, expected, subject)` repeats an observation until it equals what the case expects
- `undisturbed(visit, work)` repeats a visit while `work` goes on, and fails with the first visit that fails
- `visited_every(pause, visit, work)` does the same with your pause between the visits
- `trial.proxy()` passes the Docker of a checkout on. Commands reach it `through(&proxy.socket)`, and a session process by `session_through`
- `trial.up()` is a session
- `until(is_reached)` waits for a report of the session, `settled()` for the one after the next edit and `edited()` for one without a failure
- `trial.fixtures()` is the engine from which a test leases, in the home and folder of that checkout
- `Holder::start(&mut trial.engine(&[]))` is the process of a test that leases fixtures, and a case can kill it
- `trial.objects()` lists what the home of a checkout has at Docker and on disk, by kind and name
- `revise(&trial.store, &environment, change)` changes what is recorded of an environment, under a claim
- `shop.until(limit, question, is_reached)` repeats a question. When the limit ends, it fails with the last answer and the journals of the controllers
- `shop.review()` reads a plan with its changes, notes and paths as the types of the engine
- `shop.last_release()` reads the newest release of the history, with what it covers and the version of each app
- `shop.inspect()` tells who claims the environment and what is recorded of it, `unlock` ends these claims and `lose_state` removes the record
- `Outage` takes the power of a machine, its time or its peers away until `end`
- Machines without power are silent, as in a cloud: nothing refuses a connection to them. Their disks stay, and `end` boots them again
- Frozen machines go on where they stopped, as a former leader does
- `web.intercept(&point, Call::is_upload)` puts a [`Failpoint`](../../tests/faults/README.md) between the engine and the Docker of a machine
- [`Call`](../../tests/crates/containers/docker/proxy.rs) is such a request, as a type
- `web.record(Call::is_write)` lists the requests to that Docker which a predicate selects, until its interception is dropped
- `web.kill_worker(&mut command, &point, is_moment)` kills the worker of a command there, and `web.killed` the command itself
- Both fail when the command ends before that moment
- `web.hold(&mut command, pause, is_moment)` starts a command and keeps it at that moment, such as `creates_a_component`
- `ended` and `report` let the held command go on and wait for its end
- `web.holds(database, condition)` asks PostgreSQL there whether something is so, and `web.until` waits for it
- `web.inside(address, script)` runs a shell line in the newest copy of an app or process, or in the container at any other address
- `web.copy(address)` gives the ID of that container
- `web.psql(address, "$ZIRBANA_DB_URL", statement)` asks a database with the login of an app, whose image has `psql`. A refusal is what `psql` told
- `shop.unit(name)` is the systemd unit of a daemon or a `HostDuty`, and `web.state_of(&unit, property)` what systemd says about it
- `with_credentials(login)` gives every command and controller a login, such as `WRITER` of an archive store
- `with_archives()` starts an archive store that commands and machines reach, and gives every command its logins
- It answers with the deployment, whose `production()` backs up to that store, and the `ArchiveStore`
- Add `backups(bucket_of(&stored))` with settings of its own where a case needs a schedule or a deletion
- `ARCHIVE_DELETE` is the credential that may delete in that store
- No machine reaches the `proxy()` of that store. Declare it for the commands of a case alone
- `shop.back_up(&[..])`, `restore(&[..])` and `archives()` in [`archives.rs`](../../tests/host/support/deployment/archives.rs) work on that store
- `perform(&web, HostDuty::Backup)` runs the scheduled backup of a machine
- `shop.saved(&["plan", "production"])` saves what a command proposes, and `shop.replay()` is its `apply` from the folder of the runner
- `files.export("/media")` starts an NFS server on a machine and answers with the declaration of that folder. Its files stand below `EXPORTS`
- `with_shared_state` keeps the state on a server that none of the machines holds, and `install_controller` installs a controller on one of them
- `with_registry` starts a registry beside the machines, which `backend()` reaches over HTTP. `registry.repository("apps")` names a repository there
- `Incus::serve(&shop)` is a supplier whose servers are containers
- `incus.adopted(&web)` declares a machine that stands as one of these servers, and `incus.ordered(name, Incus::IMAGE)` one to order
- `DigitalOcean::new(&shop, limit)` sells servers of one size at a price by the hour, and `DigitalOcean::pool(name, members)` declares a pool of them
- `web.supplied(capacity)` declares a machine that stands at any other supplier
- `web.components()` and `trial.docker.components()` find containers by their address in the definition, and `addresses()` lists what runs
- Names of containers belong to the engine and change with it
- `shop.beside(&edge, purpose)` is a second backend with a folder and state of its own on one of the machines
- `lends(object)` names what a backend grants
- `borrows(contracts, declared)` declares a backend that uses the grants and pins the revisions its plan states
- `obtains(&shop, contracts, declared)` goes on until the apps of that backend run with their logins
- `in_zone(Deployment::on(..), async |shop, names| ..)` gives a case the zone `HOST` at a stand-in for Cloudflare, and name servers that serve it
- Every command of `shop` resolves through these name servers
- `names.leads(HOST)` says where DNS leads a name, and `names.entrances(HOST)` at which machines its visitors arrive, also through a tunnel
- Compare both with `Destination::of([&web, &edge])`
- `Visitors::new(shop, names, "page")` asks for `HOST` and `BESIDE` as resolvers do that still hold former answers
- `during(work)` fails with the first visitor who gets anything but that page
- `visitors.expire_answers()` lets the lifetime of every answer pass, for the visitors and in the state
- `names.connecting(shop, work)` replaces each `cloudflared` that starts during `work`, as only Cloudflare accepts the real one
- This stand-in takes the present token of the tunnel alone. Visitors go through the container of every connector Cloudflare counts as connected
- Connectors that stop take no new request and end after their last one. Cloudflare forgets them at once
- `visitors.download(&web)` keeps a request under way
- `names.start_authority()` starts a certificate authority that looks for its proofs in the zone of the case, and `account()` is an account there
- Engine and controllers reach this authority through the proxy of the suppliers, so they trust it like any other
- `names.suggest_renewal(&certificate)` makes that authority ask for one renewal now, as after a mass revocation
- `names.guide(&edge)` lets a controller on `edge` resolve the zone
- `Deployment::over(Network::public()?, ..)` gives machines public addresses
- `join` on a second network then adds the private address at their supplier, which `private_network` declares
- `shop.network.join(container)` puts a server beside the machines, and `web.publish(listener)` brings a listener of the case to one
- Sandbox firewalls drop every other way from a machine to the test host
- Commands on a machine block the thread of the case. Call them through `spawn_blocking` while the case itself has to answer a machine
- One deployment goes through steps that need each other. Independent outcomes get cases of their own where a deployment is cheap

## [04]-[SANDBOXES]

On Ogden, Navgan routes linked commands to the checkout's sandbox when a stream is a terminal or the caller sets `NAVGAN_ROUTE`. Forge sets it for agents. Linked commands include `cargo`, `pnpm`, `uv`, `dotnet`, `docker`, `pytest`, `ty`, `tsc` and `oxlint`. Navgan returns changed files. Macs run these commands locally.

[`navgan.toml`](../../navgan.toml) has the name of the project and the size of its machines, which hold for every checkout. Edit `devSandbox` in [`flake.nix`](../../flake.nix) to change what a sandbox prepares. Shell entry links that part at `.cache/navgan/profile.toml`, so enter the shell of a new worktree once with `flakenv exec --current -- true` before its first command goes to a sandbox.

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
