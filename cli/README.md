# [CLI]

`zirbana` runs, deploys and repairs the backend that `backend.ts` or `backend.py` in the current folder defines. This page says what to type, what it changes and [what to do](#04-situations) when something went wrong. `zirbana <command> --help` lists every option.

```sh
zirbana up
zirbana plan production
zirbana apply production
zirbana apply production app:shop
zirbana logs app:shop/process:web production --tail 20
zirbana rollback production
```

`production` is an environment of the definition. Commands without an environment work on this computer, for the current checkout alone. Parts of the backend are named by their [address](../docs/design/definition.md#02-identity), such as `app:shop/process:web`, `app:shop/database:db` or `container:proxy`.

`plan` and `apply` take apps after the environment and change those alone, with what they need. Everything else keeps running as it is. Under `Outside this change`, the plan lists others that feel it, such as apps on the same database server.

## [01]-[COMMANDS]

### [01.1]-[THIS_COMPUTER]

| [INDEX] | [COMMAND]                    | [CHANGES]                                                              | [KEEPS]                       |
| :-----: | :--------------------------- | :--------------------------------------------------------------------- | :---------------------------- |
|  [01]   | `up`                         | Runs all apps and their services until Ctrl+C                          | Databases with their data     |
|  [02]   | `exec app:shop -- <command>` | Starts services of that app for one command of yours                   | Apps, which it does not start |
|  [03]   | `generate`                   | Writes the typed connection file of each app                           | Services                      |
|  [04]   | `plan`                       | Nothing                                                                |                               |
|  [05]   | `apply`                      | Installs services, containers and daemons that outlast a session       | Apps, which only `up` starts  |
|  [06]   | `prune`                      | Removes what ended sessions, unused engines and deleted checkouts left | Volumes, which it lists       |

`prune` prints the engines and checkouts it removed. [Development](../docs/design/development.md) explains sessions and how to delete local data. On a machine you deploy to, `prune --system` cleans the engine installed there.

### [01.2]-[RELEASES]

| [INDEX] | [COMMAND]             | [CHANGES]                                                         | [KEEPS]                                |
| :-----: | :-------------------- | :---------------------------------------------------------------- | :------------------------------------- |
|  [01]   | `plan production`     | Nothing                                                           |                                        |
|  [02]   | `apply production`    | Makes the environment match the definition                        | Data and servers you stopped declaring |
|  [03]   | `rollback production` | Nothing until `--apply`, which returns apps to an earlier release | Data, schemas, effects of tasks        |
|  [04]   | `destroy production`  | Nothing until `--apply`, which removes what is not declared       | Data that no `--delete` names          |
|  [05]   | `delivery`            | Applies a GitHub branch, or the preview of a pull request         | Data                                   |

`plan` prints each change with its reason, interruption, effect on data and cost. `apply` makes a new plan and runs it. To run exactly what somebody reviewed, save the plan and apply the file, here or on another computer:

```sh
zirbana plan production --out release.json
zirbana apply --plan release.json
```

- Both computers need the same definition, schema files, state and engine release. Development builds (`0.0.0`) must be the identical program
- With a [`registry`](../docs/design/builds.md#04-delivery), `plan --out` uploads the source of each app. Without one, both need the same files
- Plans of chosen apps stay valid when other apps are released
- After an interruption, the same file continues. After its completion, it changes nothing and prints the release
- `--out` replaces a plan saved before, and refuses to write over any other file
- `rollback --out`, `destroy --out` and `backup remove --out` save one too. Repeat a removal that was cut from its file, and plan a rollback again

`delivery` chooses by the GitHub event it runs in. `delivery promote`, `delivery preview <number>` and `delivery drift` do one part by hand, and `delivery pipeline` prints the workflow. [Delivery](../docs/design/releases.md#06-delivery)

### [01.3]-[RUNNING_SYSTEM]

| [INDEX] | [COMMAND]                                 | [EFFECT]                                                          |
| :-----: | :---------------------------------------- | :---------------------------------------------------------------- |
|  [01]   | `logs app:shop production`                | Prints every copy of every process, and the last run of each task |
|  [02]   | `connect machine:web production`          | Opens an SSH shell                                                |
|  [03]   | `connect app:shop/process:web production` | Opens a shell in the container                                    |
|  [04]   | `connect app:shop/database:db production` | Opens `psql` with the login of the app                            |
|  [05]   | `connect instance:main production`        | Opens `psql` as administrator of the server                       |
|  [06]   | `daemon status daemon:sync production`    | Prints what the supervisor of each host reports                   |
|  [07]   | `daemon restart daemon:sync production`   | Restarts the installed daemon, and does not update it             |

- Put `machine:web/` before an address to choose the host. When more than one container matches, `connect` lists them
- `connect <address> production -- <command>` runs one command there. It gets no database login
- Databases and buckets at a provider are out of reach of `connect`
- `logs` prints the whole log. Limit it with `--tail`, `--since` and `--until`, or stay on it with `--follow`
- `daemon restart` needs `--machine machine:worker-1` when more than one host runs the daemon

### [01.4]-[STATE]

State records what the engine made, which releases an environment had and who changes it at this moment. It lies in `~/.zirbana/store` on the computer that deploys, until the definition names a [store](../docs/design/definition.md#05-stores).

| [INDEX] | [COMMAND]                            | [EFFECT]                                                                   |
| :-----: | :----------------------------------- | :------------------------------------------------------------------------- |
|  [01]   | `state inspect production`           | Prints claims, releases, objects and open requests                         |
|  [02]   | `state history production`           | Prints the ID of each release, the newest first                            |
|  [03]   | `state repair production`            | Completes requests and container changes that were cut off, orders nothing |
|  [04]   | `state settle production <id>`       | Records what became of a request without an answer                         |
|  [05]   | `state unlock production [address]`  | Ends claims, so that their holders can no longer write                     |
|  [06]   | `state adopt production machine:web` | Records a declared machine or its new host key, and changes nothing there  |
|  [07]   | `state move --to <store>`            | Moves the state of all environments and closes the old store               |
|  [08]   | `state share <file>`                 | Replaces the list of keys that open the state                              |

Only `state repair` touches containers. None of these commands touches your data. `state inspect local` and `state unlock local` concern the state of this checkout, which lies in `~/.zirbana/checkouts`.

### [01.5]-[BACKUPS]

| [INDEX] | [COMMAND]                                            | [EFFECT]                                                         |
| :-----: | :--------------------------------------------------- | :--------------------------------------------------------------- |
|  [01]   | `backup create production`                           | Archives each PostgreSQL database on your machines               |
|  [02]   | `backup list production`                             | Prints archives, also of databases you stopped declaring         |
|  [03]   | `backup test production main shop_db`                | Restores the newest archive into a temporary server and compares |
|  [04]   | `backup test production --live app:shop/database:db` | Does the same with a fresh copy of the live database             |
|  [05]   | `backup remove production main shop_db <id>`         | Nothing until `--apply`, which deletes this archive              |

Take `main` and `shop_db` from `backup list`, and select one database for `create` or `list` with `--instance main --database shop_db`. If `backups` declares a `schedule`, `backup create` also deletes the oldest archives beyond its `keep`. `backup remove` refuses an archive under a lock, and one of a protected database. No command puts an archive back into service, which [recovery](../docs/design/backup-and-movement.md#05-recovery) describes.

### [01.6]-[MEASUREMENTS]

| [INDEX] | [COMMAND]                                  | [EFFECT]                                                                     |
| :-----: | :----------------------------------------- | :--------------------------------------------------------------------------- |
|  [01]   | `cost production`                          | Prints prices, and bills with `--billed-from` and `--billed-until`           |
|  [02]   | `metrics production`                       | Prints one sample. `--retain` stores it, `--otlp` sends it to your collector |
|  [03]   | `telemetry serve`                          | Receives OpenTelemetry data and shows it at `127.0.0.1:4318`                 |
|  [04]   | `telemetry query errors`                   | Prints stored `errors`, `series`, `services` or `batches` of the last hour   |
|  [05]   | `telemetry probe https://shop.example.com` | Checks an endpoint and stores the result. `--watch` repeats it every minute  |
|  [06]   | `telemetry slo --target 0.999`             | Evaluates those checks. `--webhook` sends alerts                             |
|  [07]   | `telemetry releases production`            | Copies the releases of an environment into the history                       |
|  [08]   | `telemetry retention logs --age 30d`       | Deletes older logs from the history. Without arguments it prints the limits  |

`probe` and `slo` also need `--namespace`, `--environment`, `--name` and `--location`. All of these commands share one history file on this computer. [Observability](../docs/design/observability.md) explains what they measure.

### [01.7]-[PROGRAMS_AND_AGENTS]

`config` prints the evaluated definition as JSON, and `config --schema` the schema behind it. `mcp` serves the commands of this page to an agent over standard input and output, without `telemetry serve`. There, `up` answers once the apps run, and they stay until `down`, the next `up` or the end of the server. Agents cannot pass `--apply` to `rollback`, `destroy` or `backup remove`. They save the plan with `out` and give the file to `apply`, where your client can ask you. `internal` holds commands that services and libraries start.

## [02]-[OPTIONS]

| [INDEX] | [OPTION]               | [DEFAULT]              | [EFFECT]                                                            |
| :-----: | :--------------------- | :--------------------- | :------------------------------------------------------------------ |
|  [01]   | `-C <folder>`          | Current folder         | Selects another project, as `ZIRBANA_DIR` does                      |
|  [02]   | `--timeout <duration>` | `timeout` you declared | Stops the command as Ctrl+C does. Shorter of both counts            |
|  [03]   | `-v`, `-q`             | Warnings               | `-v` prints each change as it starts and ends, `-q` errors alone    |
|  [04]   | `--json`               | Text                   | Prints the report as one line of JSON                               |
|  [05]   | `--parallel <number>`  | Your processors        | Limits steps at once on each machine, but not apps released at once |

Both time limits bound only the start of `up`, `exec`, `connect`, `logs --follow` and `telemetry probe --watch`. After that, these run until they end or you stop them. `prune` reads no definition, so `--timeout` alone limits it.

Installed in a Python virtual environment, `zirbana` runs `backend.py` with that environment's Python, also before you activate it. To complete commands, options and files with Tab, add the line of your shell to its start file, in `zsh` after `compinit`:

```sh
source <(ZIRBANA_COMPLETE=bash zirbana)
source <(ZIRBANA_COMPLETE=zsh zirbana)
ZIRBANA_COMPLETE=fish zirbana | source
```

Commands read credentials from their environment, and `plan` names each one that is missing.

| [INDEX] | [VARIABLE]                     | [HOLDS]                                                                 |
| :-----: | :----------------------------- | :---------------------------------------------------------------------- |
|  [01]   | `ZIRBANA_MACHINE_WEB_KEY`      | Private SSH key for `machine:web`, unless its login uses an SSH agent   |
|  [02]   | `ZIRBANA_APP_SHOP__STRIPE_KEY` | Value of the `secret()` that `app:shop` calls `stripeKey`               |
|  [03]   | `ZIRBANA_ROOT_KEY`             | Your key to a shared state                                              |
|  [04]   | `DOCKER_AUTH_CONFIG`           | Registry logins, in place of those that `docker login` saved            |
|  [05]   | `DOPPLER_TOKEN`                | Access to Doppler, where the definition selects it for the other values |
|  [06]   | `GITHUB_TOKEN`                 | Access of `delivery` to the repository                                  |
|  [07]   | `TMPDIR`                       | Folder for dumps, layers and clones, `/var/tmp` on Linux without it     |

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

When parts fail for different reasons, the status is the first of 70, 77, 65, 75 and 69 that applies. `connect` and `exec` return the status of your command, or 128 plus the number of the signal that ended it.

## [04]-[SITUATIONS]

### [04.1]-[APPLY_STOPPED]

Repeat the same command, also after Ctrl+C, a timeout or a lost connection. It continues with what is missing. Finished apps, databases, schema statements and tasks are not repeated. Its report shows what was left: `waits for` names what a change needed, and `pending` a change that never started.

- One app failed -> it serves its former version, and the others are released. Correct it and apply again
- `another order that may exist at its supplier` -> you edited the definition in between. Run `state repair production`, then `apply`
- You want to go back -> `rollback production --apply`. If it refuses because a `release` task ran, restore the former definition and apply it

`release` tasks that failed, or lost their container, are not repeated by the next `apply`, which reports the same failure. Look at what it did to your data. To run it again without a change to the app, find its request with `state inspect production` and declare it undone:

```sh
zirbana state settle production 0c9f6d0e-5f0e-4a0b-9d0e-3f8d2c7b1a55 --absent
zirbana apply production
```

For a failed `seed` task, the same command releases the app without its rows. [Tasks](../docs/design/processes.md#04-tasks) and [interruption](../docs/design/releases.md#03-interruption) explain both.

### [04.2]-[ANOTHER_RUN_HOLDS_AN_ADDRESS]

```text
error: app:shop in `production` is claimed since 2026-12-24T10:12:07Z by 1000 on runner-7, running `apply production app:shop` in zirbana-deployment 0.0.0
next: zirbana state unlock production app:shop
```

Another run works on that address. Your command changed nothing and does not wait. `next:` appears also when that run is healthy, so look at the named host first.

- It works -> wait for its end and repeat your command
- It was killed, and state lies in a store -> its claim ends within a minute. Repeat your command then
- It was killed, and state lies on this computer -> its claim ended with it. Repeat your command
- You cannot wait -> make sure that the program has ended, then run `state unlock production app:shop`

Never unlock a run that still works. It learns of the loss at its next write, and until then both change the same containers. Without an address, `state unlock` ends all claims of the environment.

Runs for different apps go on side by side. `apply` without apps, `state move` and `state share` need the whole environment for themselves. Commands that only read never need a claim.

### [04.3]-[ORDER_WITHOUT_ANSWER]

`apply` stops with `has an unknown outcome` when a provider never answered an order and a second one could buy a second object. That error holds the ID of the request, as `state inspect production` does. Look for the object in the console of the provider, record what you found and apply again.

```sh
zirbana state settle production 0c9f6d0e-5f0e-4a0b-9d0e-3f8d2c7b1a55 --id i-0123456789abcdef0
zirbana state settle production 0c9f6d0e-5f0e-4a0b-9d0e-3f8d2c7b1a55 --absent
```

- `--id` continues with that object and manages it from then on, removal included. Compare the ID before you press Enter
- `--absent` lets the next `apply` order again. Objects you overlooked stay and are billed
- When a request consists of more than one order, your answer concerns the last one

### [04.4]-[PLAN_REFUSED]

- `written at backend.ts:12` -> correct the definition at that line. Nothing was changed
- `missing:` -> set the variable it names
- `unresolved:` -> something could not be read or placed. `apply` runs what does not depend on it, and the plan cannot be saved
- `is protected` -> declare `protect: false` and apply that first. [Protection](../docs/design/definition.md#022-protection)
- `requires a volume transfer`, `is stored on` -> undo the edit, as [no command moves data](../docs/design/backup-and-movement.md#06-moves)
- `the saved plan ... no longer applies` -> the named address, definition or engine changed after the review. Plan and review again

### [04.5]-[BAD_RELEASE]

```sh
zirbana rollback production
zirbana rollback production --apply
```

Without `--apply`, the command shows which app returns to which release. Then revert the definition as well, or the next `apply` deploys the bad version again. Data, schemas and what tasks did stay as they are.

- Another `rollback` goes forward to the release you left
- `--to <id>` takes a release from `state history production`. IDs under `apps` in its `--json` report return one app alone
- Interrupted rollback -> repeat it with `--to` and the same release. Without `--to` it returns to the bad one

It is refused when a release task ran since, a database had another schema, a request was renamed or nobody holds the image. [Rollback](../docs/design/releases.md#05-rollback) says what to do then.

### [04.6]-[RUNNER_DIED]

With state in a store, repeat the command on any computer that has the definition and the credentials, or `apply --plan` with the saved file. Claims of the dead run end within a minute. Both versions of an app can run until that `apply` finishes or removes the new one.

State on the disk of that runner is gone with it, and so are the generated passwords of the databases. Zirbana then refuses to start a server on a volume it finds. Move the state to a store before a second computer deploys.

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

- This file replaces the list. Missing keys open nothing written from then on, and a file without your key is refused
- New environments and plans saved with `--out` use the same list
- When somebody leaves, also change what they could copy. [Departures](../docs/design/security.md#06-departures)
- If every key is lost, nobody can open the state. [State keys](../docs/design/security.md#03-state_keys)

Teammates also need the [variables](#02-options) of the environment.

### [04.8]-[REMOVE_SOMETHING]

Take it out of the definition and run `apply production`, which stops what ran for it. Plans then list as `undeclared:` what stayed, such as data, addresses and DNS names. `destroy` removes those, and data only when you name it.

```sh
zirbana destroy production --delete app:shop/database:db
zirbana destroy production --delete app:shop/database:db --apply
```

Read the first report before you run the second command. `destroy` removes everything on its list, not only what you named, and makes no copy of data. Volumes of a database server go with the last database on it.

- Data that nobody recorded, such as a database made by hand, keeps the volume. `--delete instance:rows/runtime` deletes all of it
- Managed servers, networks and zones stay while they hold something you did not name, and the status is 69
- Ordered servers run on and cost money until [`retireMachine`](../docs/design/machines.md#08-retirement) names them
- While a release is unfinished, `destroy` refuses. Complete it with `apply` first
- After an interruption, repeat the command. What is already gone counts as done

`destroy production --workloads --apply` stops the whole environment: all containers, daemons and public DNS names, declared or not. Volumes, machines and managed servers stay, and the next `apply` starts everything on the same data. [Removal](../docs/design/releases.md#07-removal) lists each kind of object, and the order for closing an environment.

### [04.9]-[MACHINE_GONE]

While a machine does not answer, `plan` lists it as `unresolved:` and `apply` runs what does not need it. Processes can start on another machine their `place` allows. Services wait for the machine that holds their data.

- Reinstalled at the same address -> the new host key is refused. Make sure that it is yours, state it as `connection.host` and apply
- No longer at its provider -> name it in `retireMachine` and run `destroy production --apply`. Then declare it again under the same name

Services that lost their volume do not start empty, and the error says `retained volume ... is missing`. [Loss](../docs/design/machines.md#07-loss) shows how to give the data up, and [recovery](../docs/design/backup-and-movement.md#05-recovery) how to load an archive.
