# [CLI]

`zirbana` runs, deploys and repairs the backend that the nearest [definition](../docs/design/definition.md) in the current folder or a parent describes. Start with [installation](#016-installation) or `zirbana <command> --help`.

```sh
zirbana up
zirbana plan production
zirbana apply production
zirbana apply production app:shop
zirbana logs app:shop/process:web production --tail 20
zirbana rollback production
```

`production` is an environment of the definition. Commands without an environment work on this computer, for the current checkout alone. Parts of the backend are named by their [address](../docs/design/definition.md#02-identity), such as `app:shop/process:web`, `app:shop/database:db` or `container:proxy`.

`plan` and `apply` take apps after the environment and change those alone, with what they need. Everything else keeps running as it is.

## [01]-[COMMANDS]

### [01.1]-[THIS_COMPUTER]

| [INDEX] | [COMMAND]                    | [CHANGES]                                                              | [KEEPS]                       |
| :-----: | :--------------------------- | :--------------------------------------------------------------------- | :---------------------------- |
|  [01]   | `up`                         | Runs all apps and their services until Ctrl+C, and follows your edits  | Databases with their data     |
|  [02]   | `exec app:shop -- <command>` | Starts services of that app for one command of yours                   | Apps, which it does not start |
|  [03]   | `generate`                   | Writes the typed connection file of each app                           |                               |
|  [04]   | `apply`                      | Installs services, containers and daemons that outlast a session       | Apps, which only `up` starts  |
|  [05]   | `prune`                      | Removes what ended sessions, unused engines and deleted checkouts left | Volumes, which it lists       |
|  [06]   | `rebind <engine>`            | Binds the checkout to the Docker engine in use, in place of a lost one | Engines that hold its data    |
|  [07]   | `copy ../main`               | Starts this checkout with the data of another checkout                 | Data here without `--replace` |
|  [08]   | `init`                       | Discovers apps and writes a backend definition                         | Existing definitions          |

`exec` starts your command in the folder of the app and passes every word after `--` on unchanged. Your shell expands an unquoted pattern first, in the folder you are in. Quote it, as in `zirbana exec app:shop -- sh -c 'ls *.sql'`, to have it read in the folder of the app.

`prune` prints the engines and checkouts it removed. [Development](../docs/design/development.md) explains sessions and how to delete local data. On a machine you deploy to, `prune --system` cleans the engine installed there. A timer runs it every 15 minutes, after a boot once Docker runs. When Docker drops a connection, it tries again for a minute.

### [01.2]-[RELEASES]

| [INDEX] | [COMMAND]                    | [CHANGES]                                                         | [KEEPS]                              |
| :-----: | :--------------------------- | :---------------------------------------------------------------- | :----------------------------------- |
|  [01]   | `plan production`            | Nothing                                                           |                                      |
|  [02]   | `apply production`           | Makes the environment match the definition                        | Data and servers no longer declared  |
|  [03]   | `rollback production`        | Nothing until `--apply`, which returns apps to an earlier release | Data, schemas, effects of tasks      |
|  [04]   | `promote staging production` | Nothing until `--apply`, which releases there what `staging` runs | Settings, routes and secrets of both |
|  [05]   | `repeat <task> production`   | Nothing until `--apply`, which runs a failed task again           | What the failed run did              |
|  [06]   | `destroy production`         | Nothing until `--apply`, which removes what is not declared       | Data that no `--delete` names        |
|  [07]   | `delivery`                   | Applies a GitHub branch, or the preview of a pull request         | Data                                 |

[Delivery](../docs/design/releases.md#06-delivery) shows the GitHub workflow.

`apply` makes a new plan and runs it. To run exactly what somebody reviewed, save the plan and apply the file, here or on another computer:

```sh
zirbana plan production --out release.json
zirbana apply --plan release.json
```

- Use matching definitions, schemas, state and bundle revisions. Builds without a revision require the same executable
- With a [`registry`](../docs/design/builds.md#04-delivery), `plan --out` uploads the source of each app. Without one, both need the same files
- Plans of chosen apps stay valid when other apps are released
- `--out` replaces a plan saved before, and refuses to write over any other file
- `promote`, `rollback`, `repeat`, `destroy`, `backup remove`, `backup restore` and `backup forget` accept `--out`
- With `--apply`, these operations also start and follow a run. To detach or hand off, use `apply --plan` with the saved file

`apply` starts and follows a worker. Use `--detach` for an immediate receipt or `--handoff` to leave a named run for an enrolled controller with shared state.

```sh
zirbana apply production --detach --json
zirbana run follow <id> production --json
zirbana run cancel <id> production
zirbana run resume <id> production
```

`run follow` waits for the run to finish. It exits with status 0 when it delivers the report, even if the deployment failed. If the worker was killed and no controller takes over, it exits with status 75 and prints the command that goes on. Read `status.state` for the outcome and `status.failure` for the cause when available. The events of a successful run can contain a `failed` one from an earlier attempt, so they never decide the outcome. Each report includes every event after `--after`, and each event identifies the worker attempt.

Failed or cancelled runs can report `end: null` when the final sequence is unknown. Once the event pages are readable and their claims have ended, repeat `run follow` with the last cursor you processed. This recovers the sequence without starting another attempt.

With `--progress json`, events arrive while the run goes on. To reconnect after consuming the stream, pass the last processed `runEvent.sequence` as `--after`.

Cancellation can take time while a step finishes. [Resuming a run](../docs/design/releases.md#03-interruption) keeps its ID, definition and event sequence. When present, `supersedes` names a newer release that the retained definition can replace.

### [01.3]-[RUNNING_SYSTEM]

| [INDEX] | [COMMAND]                                           | [EFFECT]                                                          |
| :-----: | :-------------------------------------------------- | :---------------------------------------------------------------- |
|  [01]   | `logs app:shop production`                          | Prints every copy of every process, and the last run of each task |
|  [02]   | `logs instance:main/container:pgbouncer production` | Prints the pooler beside a PostgreSQL server                      |
|  [03]   | `connect machine:web production`                    | Opens an SSH shell                                                |
|  [04]   | `connect app:shop/process:web production`           | Opens a shell in the container                                    |
|  [05]   | `connect app:shop/database:db production`           | Opens `psql` with the login of the app                            |
|  [06]   | `connect instance:main production`                  | Opens `psql` as administrator of the server                       |
|  [07]   | `daemon restart daemon:sync production`             | Restarts the installed daemon, and does not update it             |

- `connect <address> production -- <command>` runs one command there. It gets no database login
- After Ctrl+C such a command ends on the other side too, and also when the reader of its output leaves, as in `| head`
- Databases and buckets at a provider are out of reach of `connect`
- During a rollout, `logs` prints the copies of both releases, afterwards those of the new one alone. `connect` takes the newest copy at an address

### [01.4]-[STATE]

State records what the engine made, which releases an environment had and who changes it at this moment. It lies in `~/.zirbana/store` on the computer that deploys, until the definition names a [store](../docs/design/definition.md#05-stores).

`state --help` lists the commands that read, repair and move it. None of them touches your data, and only `state repair` touches containers. Before a second person or a runner deploys, [move the state to a store](#047-teammate_needs_access).

`state authority production` prints the certificate of the environment's own authority, which a browser needs for some [private routes](../docs/design/routes.md#013-private_routes).

`state inspect`, `state history` and `state unlock` take `local` for the state of this checkout, which lies in `~/.zirbana/checkouts`. They also take the name of a preview, as `zirbana preview list production` prints it.

### [01.5]-[OTHER_COMMANDS]

- [`backup`](../docs/design/backup-and-movement.md) creates, rehearses, restores and removes archives
- [`controller`](../docs/design/releases.md#041-controllers) installs, updates and removes controllers and reports leadership
- [`workload`](../docs/design/processes.md#041-scheduled_and_requested_runs) starts jobs on request and reads scheduled and requested runs
- [`queue`](../docs/design/jobs-and-streams.md) manages jobs, dead letters and consumer groups
- [`maintain`](../docs/design/machines.md#031-upkeep) applies pending host updates during a maintenance window
- [`machine`](../docs/design/machines.md#07-loss) shows the state of each machine, drains one, brings it back, declares it lost or replaces it
- [`rotate`](../docs/design/security.md#041-rotation) shows what new credentials would restart, and replaces them with `--apply`
- [`grant`](../docs/design/definition.md#034-grants) lists what an environment lends and borrows, and ends the access of one consumer with `--apply`
- [`preview`](../docs/design/releases.md#061-previews) lists and removes pull request environments
- [`drift` and `inventory`](../docs/design/releases.md#011-observation) compare declarations, records and live objects
- [`images`](../docs/design/builds.md#041-retention) shows why each image stays in its registry, and removes with `--apply` what nothing needs
- `reindex` rebuilds the PostgreSQL indexes that an extension update left as they were. [Extensions](../docs/design/postgresql.md#05-extensions)
- [`cost`, `metrics`, `telemetry` and `alert`](../docs/design/observability.md) report prices, observations and alert history
- `mcp` serves these commands to an [agent](../crates/infrastructure/mcp/README.md)

### [01.6]-[INSTALLATION]

Use the [installation bundle](../README.md#01-start) to run a TypeScript definition with the standalone command and evaluator. To import an SDK into your app, install the npm tarball, wheel or NuGet package from the bundle. [TypeScript](../sdks/typescript/zirbana/README.md), [Python](../sdks/python/zirbana/README.md), [.NET](../sdks/dotnet/Zirbana.Engine/README.md)

For deployments from macOS, a GNU/Linux source build or a different CPU architecture, set `ZIRBANA_ENGINE_ASSETS` to the absolute path of the bundle's `engines` directory. It holds `SHA256SUMS`, `zirbana-linux-x64` and `zirbana-linux-arm64`. The command sends the matching build over SSH. A static Linux musl executable can install itself on a Linux host of the same architecture.

In a repository with one HTTP app, replace the example values with your port, server and domain.

```sh
zirbana init --port 8080 --host deploy.example.com --domain example.com
zirbana up
```

End `up` with Ctrl+C and run `zirbana apply production` to deploy.

- [Discovery](../docs/design/development.md#031-initialization) finds .NET executables and Node, Python and Rust apps with locked dependencies
- `--app` selects a folder or manifest. A Dockerfile takes precedence in its folder unless you name a manifest
- For static files, select a subfolder with `index.html`, such as `--app public`
- Supply `--port` for a single HTTP app and `--host` to add an SSH machine in `production`. `--user` and `--ssh-port` set its login
- Set `ZIRBANA_MACHINE_SERVER_KEY` for the generated machine or declare its SSH agent in the definition
- Point the DNS record for `--domain` at the deployment machine before applying
- `--language` selects `typescript`, `python`, `csharp` or `rust`. The default is the language all apps share, or TypeScript

Choose a supported lockfile for your package manager. [Build inputs](../docs/design/builds.md)

## [02]-[OPTIONS]

Choose a starting folder with `-C`, `--directory` or `ZIRBANA_DIR`. For a name beginning with a hyphen, attach the value with `=`, as in `zirbana --directory="-team's checkout" apply production`. `init` writes in that folder. Project commands resolve paths from the nearest definition.

Use `--definition <file>` for a [compiled definition](../docs/design/definition.md#011-compiled_definitions) in place of the one in your folder, or `--definition -` to read it from standard input. Its paths start in the folder you chose, without a search. `mcp` refuses `-`, as its requests arrive there.

- Commands use the shorter of `--timeout` and the declared `timeout`. Deployment workers get their limit from the request
- Time limits cover startup for `up`, `exec`, `connect`, `logs --follow` and `telemetry probe --watch`. These run until you stop them
- `--parallel` limits concurrent deployment operations
- `--progress json` writes one [event](#031-progress) per line and suppresses tracing
- `--progress none` or `-q` hides progress. An explicit `--progress` takes precedence over `-q`
- Invalid `--log` or `ZIRBANA_LOG` filters stop the CLI before definition evaluation, even with `--progress json`. SDK operations ignore both
- Use an absolute `--history` path to share telemetry across folders
- Relative `--history` paths start in the definition's folder for project commands and the starting folder for standalone commands

Installed in a Python virtual environment, `zirbana` runs `backend.py` with that environment's Python, also before you activate it. To complete commands, options and files with Tab, add the line of your shell to its start file, in `zsh` after `compinit`:

```sh
source <(ZIRBANA_COMPLETE=bash zirbana)
source <(ZIRBANA_COMPLETE=zsh zirbana)
ZIRBANA_COMPLETE=fish zirbana | source
```

Commands use the [declared secret sources](../docs/design/security.md#011-sources). Without a source, supply values in your environment.

| [INDEX] | [VARIABLE]                     | [HOLDS]                                                                                    |
| :-----: | :----------------------------- | :----------------------------------------------------------------------------------------- |
|  [01]   | `ZIRBANA_MACHINE_WEB_KEY`      | Private SSH key for `machine:web` without a passphrase, unless its login uses an SSH agent |
|  [02]   | `ZIRBANA_APP_SHOP__STRIPE_KEY` | Value of the `secret()` that `app:shop` calls `stripeKey`                                  |
|  [03]   | `ZIRBANA_ROOT_KEY`             | Your key to a shared state                                                                 |
|  [04]   | `DOCKER_AUTH_CONFIG`           | Registry logins, in place of those that `docker login` saved                               |
|  [05]   | `DOPPLER_TOKEN`                | Access to Doppler, where the definition selects it for the other values                    |
|  [06]   | `GITHUB_TOKEN`                 | Access of `delivery` to the repository                                                     |
|  [07]   | `TMPDIR`                       | Folder for dumps, layers and clones, `/var/tmp` on Linux without it                        |

[Providers](../docs/design/providers.md#01-accounts) and [stores](../docs/design/definition.md#05-stores) list the names for accounts and buckets.

## [03]-[RESULTS]

Reports go to standard output, errors and progress to standard error. Commands can print partial reports before failing. After `error:` with the causes, a line with `next:` can suggest a command. Run it from the same working directory so relative paths in `--directory` and `--definition` still select the same project. After `--definition -` no command is suggested, as it could not read the same input again.

Use `--json` for a report as JSON. `apply`, `destroy` and others whose answer can be a receipt, a plan or a result print its `kind` beside its `value`. `config` prints the evaluated definition and `config --json` includes the defaults the engine applies. For a typed result, failure and progress events, use the [TypeScript](../sdks/typescript/zirbana/README.md), [Python](../sdks/python/zirbana/README.md) or [.NET](../sdks/dotnet/Zirbana.Engine/README.md) SDK.

SDK operation timeouts start before the engine reads the arguments. If the deadline expires during that read, the SDK receives a failure of class `retry` without a run ID or partial result.

| [INDEX] | [STATUS] | [MEANING]                                                                         |
| :-----: | :------: | :-------------------------------------------------------------------------------- |
|  [01]   |   `0`    | Done, or nothing to do                                                            |
|  [02]   |   `3`    | New version waits for a person at the step that `release status` names            |
|  [03]   |   `64`   | Wrong command line                                                                |
|  [04]   |   `65`   | Refused, and refused again until you correct a definition, value or record        |
|  [05]   |   `69`   | No answer from a provider, machine or service, or a report with unread parts      |
|  [06]   |   `70`   | Defect of the engine                                                              |
|  [07]   |   `75`   | Stopped, out of time or in conflict with another run. Repeating it later can help |
|  [08]   |   `77`   | Login or permission missing, or a machine shows another host key                  |

`connect` and `exec` return the status of your command, or 128 plus the number of the signal that ended it. Use the table for failures of the CLI itself.

### [03.1]-[PROGRESS]

Commands that change something print a line for each thing that happened. In a terminal, a line for each part still on its way stands below them, with what it is doing, the bytes of a transfer and the time since that step began.

```text
app:api/artifacts completed in 41s
instance:primary ready at 127.0.0.1:49731 for port 5432
app:worker/artifacts      [build 4/6] RUN npm ci                 12s
app:api/process:web       waits for app:api/process:migrate       3s
```

- `up` prints its lines to standard output, as they are its result
- With `up --json`, standard output gets the whole session after each change, and the lines go to standard error
- All other commands print their lines to standard error and their report to standard output
- Without a terminal the same lines go out as text, without the changing ones below them
- `exec`, `connect` and `logs` leave a redirected standard error to your command, unless you set `--progress`
- `apply` prints a line for each step of a schema change, each tenth of a table that a backfill has read and each session that holds the change up
- Failed builds, starts and probes print their reason on their line. For a build, what the failed step printed stands below it

Before `backup restore --apply` or `apply --plan` submits a bucket restore, a line per bucket names the write conditions and what its ETag can miss. After `telemetry alert` sent an unconfirmed part of a message again, a line warns of a possible duplicate. Neither belongs to the numbered events that `run follow` replays.

## [04]-[SITUATIONS]

### [04.1]-[APPLY_STOPPED]

Ctrl+C or a lost connection can leave a worker running. Follow the run ID with `zirbana run follow <id> production --json`. To request a stop, use `zirbana run cancel <id> production`. Omit `production` for a local run.

After a timeout, failure or cancellation, review `zirbana state history production`. Use `zirbana run resume <id> production` to continue from retained inputs. A fresh `apply` uses your current definition.

- One app failed -> it serves its former version, and the others are released. Correct it and apply again
- `another order that may exist at its supplier` -> you edited the definition in between. Run `state repair production`, then `apply`
- Order that stays open after the repair -> [settle it](#043-order_without_answer)
- You want to go back -> `rollback production --apply`. If it refuses because a `release` task ran, restore the former definition and apply it

`release` and `seed` tasks that failed, or lost their container, are not repeated by the next `apply`, which reports the same failure. The first command shows the failed run with its output. Look at what it did to your data, then run it again with the second:

```sh
zirbana repeat app:shop/process:migrate production
zirbana repeat app:shop/process:migrate production --apply
```

[Tasks](../docs/design/processes.md#04-tasks) says which tasks it refuses.

### [04.2]-[ANOTHER_RUN_HOLDS_AN_ADDRESS]

```text
error: app:shop in `production` is claimed since 2026-12-24T10:12:07Z by 1000 on runner-7, running `apply production app:shop` in zirbana-deployment 0.0.0
next: zirbana state inspect production
```

Another run holds a conflicting claim. The error names no address when both runs need the whole environment. `state inspect` lists each holder and leaves the claims in place. Retry your command once the conflict ends.

- Active holder -> wait for it to finish
- Stopped holder in shared state -> its claim expires within a minute of its last renewal
- To end a claim sooner, wait for the holder to stop, then run `zirbana state unlock production app:shop --json`

`state unlock` targets conflicting claims from its first read. Naming `app:shop` can end a claim on the whole environment. Omitting addresses targets every claim in that environment at the time of the read. Work a former holder already started can still change the same resources.

Read `removed` in the JSON report for the holders whose claims the command ended. Another run can already hold the same scope, even when `removed` is empty. Use `state inspect production` to see who holds it now.

### [04.3]-[ORDER_WITHOUT_ANSWER]

`apply` stops with `has an unknown outcome` when a provider never answered an order and a second one could buy a second object. That error holds the ID of the request, as `state inspect production` does. Look for the object in the console of the provider, say what you found and apply again.

```sh
zirbana state settle production 0c9f6d0e-5f0e-4a0b-9d0e-3f8d2c7b1a55 --id i-0123456789abcdef0
zirbana state settle production 0c9f6d0e-5f0e-4a0b-9d0e-3f8d2c7b1a55 --absent
```

- `--id` continues with that object once its provider shows it, and manages it from then on, removal included. A wrong ID changes nothing
- `--absent` asks the provider once more. Where it shows nothing, the next `apply` orders again. Objects you overlooked stay and are billed
- If the provider shows the object after all, the command records it
- If the provider is still at work or cannot be asked, the request stays open and the report says why
- Order at Hostinger that waits for its payment -> `--absent` closes it and names the risk, as the payment can settle hours later
- Task whose container is gone -> `--absent`, and the next `apply` runs it
- Task whose machine is gone too -> recover the machine or take it out of the definition, then use `--absent`
- Archive whose store is gone for good -> `--absent`, and the next `backup create` captures the data again

### [04.4]-[PLAN_REFUSED]

- `unresolved:` -> something could not be read or placed. `apply` still runs what does not depend on it
- `is protected` -> declare `protect: false` and apply that first. [Protection](../docs/design/definition.md#022-protection)
- `is the server of` -> list the former address in [`aliases`](../docs/design/definition.md#021-aliases), or give a new server another name
- `requires a volume transfer`, `is stored on` -> restore the original placement or [move the data](../docs/design/backup-and-movement.md#06-moves)

### [04.5]-[BAD_RELEASE]

```sh
zirbana rollback production
zirbana rollback production --apply
```

Without `--apply`, rollback shows which app returns to which release. Rollback suspends automatic promotion until `zirbana release resume production`. Revert the bad change before a direct `apply` or resuming delivery.

- Another `rollback` goes forward to the release you left
- `--to <id>` takes a release from `state history production`. IDs under `apps` in its `--json` report return one app alone
- Interrupted rollback -> [follow or resume the run](#041-apply_stopped). A new rollback plan also selects the interrupted release

If the rollback is refused, [Rollback](../docs/design/releases.md#05-rollback) says why and what to do.

### [04.6]-[RUNNER_DIED]

With shared state, a controller can take over after the worker's claim expires. To [resume](#041-apply_stopped) from another computer, supply the definition and credentials for that state.

If state was on a lost disk, [reclaim surviving machines](../docs/design/machines.md#073-lost_state). Preserve backend and environment names, service addresses, engines, mounts and containers. `apply` can [recover access](../docs/design/backup-and-movement.md#051-databases) from each service volume's access file or, if absent, a matching container that mounts it.

### [04.7]-[TEAMMATE_NEEDS_ACCESS]

Each person and each runner needs a key of their own, made with [age](https://age-encryption.org) 1.3 or later. Make yours, then move the state with the definition that still names the old place and with the credentials of both stores.

```sh
age-keygen -pq > root-key.txt
export ZIRBANA_ROOT_KEY="$(cat root-key.txt)"
zirbana state move --to '{"google.storage":{"bucket":"studio-state"}}'
```

`state move` reports completed and remaining transfers. Keep the original definition and repeat until none remain. Update `state` and reinstall [controllers](../docs/design/releases.md#041-controllers) for the new store. After `--to local`, remove `state` to use plain files on this computer.

Teammates and runners make a key the same way and send you the line that `age-keygen -y root-key.txt` prints. Put all lines into one file, yours included, and run `share`.

```sh
zirbana state share readers.txt
```

- This file replaces the list. Missing keys open nothing written from then on
- When somebody leaves, also change what they could copy. [Departures](../docs/design/security.md#06-departures)
- If every key is lost, nobody can open the state. [State keys](../docs/design/security.md#03-state_keys)

Teammates also need the [variables](#02-options) of the environment.

### [04.8]-[REMOVE_SOMETHING]

Take it out of the definition and run `apply production`, which stops what ran for it. Plans then list as `undeclared:` what stayed, such as data, addresses and DNS names. `destroy` removes those, and data only when you name it.

```sh
zirbana destroy production --delete app:shop/database:db
zirbana destroy production --delete app:shop/database:db --apply
```

Review the whole plan before adding `--apply`. `destroy` removes every listed object selected for deletion without copying its data.

- Data that nobody recorded, such as a database made by hand, keeps the volume of its server. `--delete instance:rows/runtime` deletes all of it
- Select retained volumes with `--delete volume:data`, `--delete container:worker` or `--delete app:shop/process:web`
- To select one copy, include its machine and replica, as in `--delete app:shop/process:web/machine:web/replica:1`
- For a [failed order](../docs/design/releases.md#07-removal), use its full address, as in `--delete machine:web/order:<uuid>`
- Ordered servers run on and cost money until [`retireMachine`](../docs/design/machines.md#08-retirement) names them
- Servers you own run on, and `destroy` [empties them](../docs/design/machines.md#09-servers_you_keep) once they left the definition
- Finish a pending release before removing obsolete resources
- After an interruption, [follow or resume the run](#041-apply_stopped)

`destroy production --workloads --apply` can abandon a pending release. It stops workloads and removes routes. Machines, managed servers and volumes stay. Use [workload removal](../docs/design/releases.md#07-removal) separately from `--delete` and machine retirement.

Use the declared volume or workload address when choosing retained data. [Volumes](../docs/design/machines.md#051-volumes)

### [04.9]-[MACHINE_GONE]

SSH failures leave machines unresolved. Look up the machine's recorded ID at the supplier and locate surviving disks. After a reinstall, set `connection.host` to the confirmed host key.

For an owned machine the supplier deleted, keep its declaration and review `zirbana machine replace production machine:web`, then add `--apply`. [Replacement](../docs/design/machines.md#071-replacement) reattaches surviving disks and reserves archives for lost machine-local data.

When `awaitingRestore` lists data, keep writers stopped. Review `zirbana backup restore production` and [restore the reserved archives](../docs/design/backup-and-movement.md#05-recovery) before resuming writes. Without pending selections, that command targets all covered databases. For a server the engine cannot order again, use [manual recovery](../docs/design/machines.md#072-manual_recovery).
