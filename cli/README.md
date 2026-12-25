# [CLI]

`zirbana` runs, deploys and repairs the backend that `backend.ts` or `backend.py` in the current folder defines. When a command failed, start at the [situations](#04-situations). `zirbana <command> --help` lists every option.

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

`prune` prints the engines and checkouts it removed. [Development](../docs/design/development.md) explains sessions and how to delete local data. On a machine you deploy to, `prune --system` cleans the engine installed there.

### [01.2]-[RELEASES]

| [INDEX] | [COMMAND]                  | [CHANGES]                                                         | [KEEPS]                                |
| :-----: | :------------------------- | :---------------------------------------------------------------- | :------------------------------------- |
|  [01]   | `plan production`          | Nothing                                                           |                                        |
|  [02]   | `apply production`         | Makes the environment match the definition                        | Data and servers you stopped declaring |
|  [03]   | `rollback production`      | Nothing until `--apply`, which returns apps to an earlier release | Data, schemas, effects of tasks        |
|  [04]   | `repeat <task> production` | Nothing until `--apply`, which runs a failed task again           | What the failed run did                |
|  [05]   | `destroy production`       | Nothing until `--apply`, which removes what is not declared       | Data that no `--delete` names          |
|  [06]   | `delivery`                 | Applies a GitHub branch, or the preview of a pull request         | Data                                   |

[Delivery](../docs/design/releases.md#06-delivery) shows the GitHub workflow.

`apply` makes a new plan and runs it. To run exactly what somebody reviewed, save the plan and apply the file, here or on another computer:

```sh
zirbana plan production --out release.json
zirbana apply --plan release.json
```

- Both computers need the same definition, schema files, state and engine release. Development builds (`0.0.0`) must be the identical program
- With a [`registry`](../docs/design/builds.md#04-delivery), `plan --out` uploads the source of each app. Without one, both need the same files
- Plans of chosen apps stay valid when other apps are released
- After an interruption, the same file continues
- `--out` replaces a plan saved before, and refuses to write over any other file
- `rollback`, `repeat`, `destroy`, `backup remove` and `backup restore` save such a file with `--out` too
- After an interruption, plan a rollback again, and finish a `repeat` with `apply`

### [01.3]-[RUNNING_SYSTEM]

| [INDEX] | [COMMAND]                                 | [EFFECT]                                                          |
| :-----: | :---------------------------------------- | :---------------------------------------------------------------- |
|  [01]   | `logs app:shop production`                | Prints every copy of every process, and the last run of each task |
|  [02]   | `connect machine:web production`          | Opens an SSH shell                                                |
|  [03]   | `connect app:shop/process:web production` | Opens a shell in the container                                    |
|  [04]   | `connect app:shop/database:db production` | Opens `psql` with the login of the app                            |
|  [05]   | `connect instance:main production`        | Opens `psql` as administrator of the server                       |
|  [06]   | `daemon restart daemon:sync production`   | Restarts the installed daemon, and does not update it             |

- `connect <address> production -- <command>` runs one command there. It gets no database login
- After Ctrl+C such a command ends on the other side too, and also when the reader of its output leaves, as in `| head`
- Databases and buckets at a provider are out of reach of `connect`

### [01.4]-[STATE]

State records what the engine made, which releases an environment had and who changes it at this moment. It lies in `~/.zirbana/store` on the computer that deploys, until the definition names a [store](../docs/design/definition.md#05-stores).

`state --help` lists the commands that read, repair and move it. None of them touches your data, and only `state repair` touches containers. Before a second person or a runner deploys, [move the state to a store](#047-teammate_needs_access).

`inspect`, `history` and `unlock` take `local` for the state of this checkout, which lies in `~/.zirbana/checkouts`.

### [01.5]-[OTHER_COMMANDS]

- `backup` archives the databases and key-value stores on your machines, tests that an archive loads and removes one by its ID. `backup restore` returns a hosted database to a backup of its supplier. [Backups](../docs/design/backup-and-movement.md)
- `reindex` rebuilds the PostgreSQL indexes that an extension update left as they were. [Extensions](../docs/design/postgresql.md#05-extensions)
- `cost`, `metrics` and `telemetry` read prices and bills, sample an environment and check endpoints. [Observability](../docs/design/observability.md)
- `mcp` serves these commands to an [agent](../crates/infrastructure/mcp/README.md)
## [02]-[OPTIONS]

- `--timeout` and the `timeout` of the definition stop a command as Ctrl+C does. The shorter one counts
- Both limit only the start of `up`, `exec`, `connect`, `logs --follow` and `telemetry probe --watch`, which then run until you stop them
- `--parallel` limits the steps at once on each machine, and not how many apps are released at once
- `-v` prints each change as it starts and ends

Installed in a Python virtual environment, `zirbana` runs `backend.py` with that environment's Python, also before you activate it. To complete commands, options and files with Tab, add the line of your shell to its start file, in `zsh` after `compinit`:

```sh
source <(ZIRBANA_COMPLETE=bash zirbana)
source <(ZIRBANA_COMPLETE=zsh zirbana)
ZIRBANA_COMPLETE=fish zirbana | source
```

Commands read credentials from their environment, and `plan` names each one that is missing.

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

Reports go to standard output, errors and progress to standard error. Commands that fail halfway still print their report. After `error:` with the causes, a line with `next:` can name the command that helps. Read the situation below before you run it.

| [INDEX] | [STATUS] | [MEANING]                                                                         |
| :-----: | :------: | :-------------------------------------------------------------------------------- |
|  [01]   |   `0`    | Done, or nothing to do                                                            |
|  [02]   |   `64`   | Wrong command line                                                                |
|  [03]   |   `65`   | Refused, and refused again until you correct a definition, value or record        |
|  [04]   |   `69`   | No answer from a provider, machine or service, or a report with unresolved parts  |
|  [05]   |   `70`   | Defect of the engine                                                              |
|  [06]   |   `75`   | Stopped, out of time or in conflict with another run. Repeating it later can help |
|  [07]   |   `77`   | Login or permission missing, or a machine shows another host key                  |

`connect` and `exec` return the status of your command, or 128 plus the number of the signal that ended it.

## [04]-[SITUATIONS]

### [04.1]-[APPLY_STOPPED]

Repeat the same command, also after Ctrl+C, a timeout or a lost connection. It continues with what is missing. Finished apps, databases, schema statements and tasks are not repeated.

- One app failed -> it serves its former version, and the others are released. Correct it and apply again
- `another order that may exist at its supplier` -> you edited the definition in between. Run `state repair production`, then `apply`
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

Another run works on that address. Your command changed nothing and does not wait. The error names no address when both runs need the whole environment. `state inspect` lists each holder and ends nothing.

- It works -> wait for its end and repeat your command
- It was killed, and state lies in a store -> its claim ends within a minute. Repeat your command then
- You cannot wait -> make sure that the program has ended, then run `state unlock production app:shop`

Never unlock a run that still works. It learns of the loss at its next write, and until then both change the same containers. Without an address, `state unlock` ends all claims of the environment.

### [04.3]-[ORDER_WITHOUT_ANSWER]

`apply` stops with `has an unknown outcome` when a provider never answered an order and a second one could buy a second object. That error holds the ID of the request, as `state inspect production` does. Look for the object in the console of the provider, record what you found and apply again.

```sh
zirbana state settle production 0c9f6d0e-5f0e-4a0b-9d0e-3f8d2c7b1a55 --id i-0123456789abcdef0
zirbana state settle production 0c9f6d0e-5f0e-4a0b-9d0e-3f8d2c7b1a55 --absent
```

- `--id` continues with that object and manages it from then on, removal included
- `--absent` lets the next `apply` order again. Objects you overlooked stay and are billed
- Task whose machine is gone for good -> `--absent`, and the next `apply` runs it

### [04.4]-[PLAN_REFUSED]

- `unresolved:` -> something could not be read or placed. `apply` still runs what does not depend on it
- `is protected` -> declare `protect: false` and apply that first. [Protection](../docs/design/definition.md#022-protection)
- `requires a volume transfer`, `is stored on` -> undo the edit, as [no command moves data](../docs/design/backup-and-movement.md#06-moves)
- Same message for an app copy or a container -> [`apply` once without it](../docs/design/processes.md#01-declarations)

### [04.5]-[BAD_RELEASE]

```sh
zirbana rollback production
zirbana rollback production --apply
```

Without `--apply`, the command shows which app returns to which release. Then revert the definition as well, or the next `apply` deploys the bad version again.

- Another `rollback` goes forward to the release you left
- `--to <id>` takes a release from `state history production`. IDs under `apps` in its `--json` report return one app alone
- Interrupted rollback -> repeat it. It returns to the same release, also without `--to`

If the rollback is refused, [Rollback](../docs/design/releases.md#05-rollback) says why and what to do.

### [04.6]-[RUNNER_DIED]

With state in a store, repeat the command on any computer that has the definition and the credentials, or `apply --plan` with the saved file. Claims of the dead run end within a minute. Both versions of an app can run until that `apply` finishes or removes the new one.

State on the disk of that runner is gone with it, and so are the generated passwords of the databases. Zirbana then refuses to start a server on a volume it finds.

### [04.7]-[TEAMMATE_NEEDS_ACCESS]

Each person and each runner needs a key of their own, made with [age](https://age-encryption.org) 1.3 or later. Make yours, then move the state with the definition that still names the old place and with the credentials of both stores.

```sh
age-keygen -pq > root-key.txt
export ZIRBANA_ROOT_KEY="$(cat root-key.txt)"
zirbana state move --to '{"google.storage":{"bucket":"studio-state"}}'
```

`state move` prints the value for `state` in the definition. From then on, commands with the old definition fail and name the new store. Environments that another run holds stay behind, and the answer names them. Keep the old definition and repeat the command until none is left, also after an interruption. `--to local` moves the state back into plain files on this computer.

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

Read the first report before you run the second command. `destroy` removes everything on its list, not only what you named, and makes no copy of data.

- Data that nobody recorded, such as a database made by hand, keeps the volume of its server. `--delete instance:rows/runtime` deletes all of it
- Volumes that app copies and declared containers kept stay, and `docker volume rm` on their machine deletes them
- Ordered servers run on and cost money until [`retireMachine`](../docs/design/machines.md#08-retirement) names them
- Servers you own run on, and `destroy` [empties them](../docs/design/machines.md#09-servers_you_keep) once they left the definition
- While a release is unfinished, `destroy` refuses. Complete it with `apply` first
- After an interruption, repeat the command

`destroy production --workloads --apply` stops the whole environment: all containers, daemons and public DNS names, declared or not. Volumes, machines and managed servers stay, and the next `apply` starts everything on the same data. [Removal](../docs/design/releases.md#07-removal) says what happens to each kind of object, and how to close an environment for good.

### [04.9]-[MACHINE_GONE]

While a machine does not answer, `plan` lists it as `unresolved:` and `apply` runs what does not need it. Processes can start on another machine their `place` allows. Services wait for the machine that holds their data.

- Reinstalled at the same address -> the new host key is refused. Make sure that it is yours, state it as `connection.host` and apply
- No longer at its provider -> name it in `retireMachine` and run `destroy production --apply`. Then declare it again under the same name

Services, app copies and containers that lost a volume do not start empty, and the error says `retained volume ... is missing` with its owner, path and machine. [Loss](../docs/design/machines.md#07-loss) shows how to give the data of a service up, and [recovery](../docs/design/backup-and-movement.md#05-recovery) how to load an archive. An app copy or a container starts empty after one `apply` without it.
