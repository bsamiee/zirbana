# [CLI]

`zirbana` runs a backend on this computer, deploys it and operates it. [Build the engine](../README.md#02-run), write a [definition](../README.md#01-definition) as `backend.ts` or `backend.py`, and start it from that folder.

```sh
zirbana up
```

`up` starts every app with the services it needs and prints their addresses. Ctrl+C ends the session and keeps its databases. The other commands read the same definition.

```sh
zirbana plan production
zirbana apply production
zirbana plan production app:shop
zirbana apply production app:shop
zirbana logs app:api/process:web production --tail 20
zirbana daemon status daemon:sync
zirbana daemon restart daemon:sync production --machine machine:worker-1
zirbana rollback production --out rollback.json
zirbana apply --plan rollback.json
zirbana backup list production --instance postgres --database app
zirbana cost production --billed-from 2026-11-01 --billed-until 2026-12-01
```

Name a declaration by its address (`app:api/process:web`, `app:api/database:db`, `container:proxy`). For `connect` and `logs`, put `machine:<name>/` before it to select a host. `logs app:api` reads every replica of every process and starts each line with its address.

Name one or more apps after the environment to change those alone. Their processes, routes, databases, queues and other dependencies come with them. Everything else keeps running as it is, on shared servers too. The plan lists who else is affected and why, such as apps on the same database server and senders of a queue. Local plans always cover the services of every app.

`plan` prints the changes `apply` runs. Each states its reason, settings, interruption, effect on data, cost and the changes it waits for. Unknown effects and missing prices are reported as unknown. A database change lists its [statements, hazards and locks](../docs/design/postgresql.md#03-declarative_schema), and a daemon change [what its host runs](../docs/design/processes.md#05-host_supervisors). Without an environment, `plan` covers this computer.

`destroy production` lists what the definition no longer declares and removes it with `--apply`. It keeps data and protected objects, and prints why. Add `--delete <address>` for each database, bucket or key-value store whose data should go. Each goes whatever else its server holds, and a volume goes with the last of them. A server that no longer runs is started alone on its volume to say what is on it. Data nobody recorded keeps the volume, and the report names both. `--delete instance:rows/runtime` deletes such a volume with everything on it. A managed server, network or zone goes only after it says what it holds, and anything there that you did not name keeps it. Repeat the command after an interruption, or run the saved plan again. What is already gone is reported as absent. A machine that left the definition leaves the removal unresolved only while it still holds something, which the report names.

`cost production` prints catalog prices for the machines and hosted databases this environment declares or still runs. It lists what has no known price, what does not exist yet, and what exists but is managed elsewhere. `--billed-from` and `--billed-until` add the charges of the accounts that hold the machines.

Use `daemon status` to read process state and `daemon restart` to request a restart from the supervisor. Local requests address the current checkout. Named requests inspect declared machines and machines retained in deployment state. Use `--machine` to select a host. Restart requires one installed unit across user and system scopes.

To deploy a reviewed release from a second checkout, use the same engine release, evaluated definition, schema files and state store. Development builds (`0.0.0`) require identical engine bytes. Share state across machines through a [store](../docs/design/definition.md#05-stores) of its own, and set `ZIRBANA_ROOT_KEY` to an identity from `age-keygen -pq`. Supply credentials on each runner. Claims left by a stopped runner expire a minute after their last renewal. `state unlock production app:shop` ends those on one app at once, and `state unlock production` ends all of them.

Runs for different apps of one environment can proceed at the same time. A run that needs an address another one holds stops with status 75 and names the address and its holder. `rollback` claims the apps it moves, `destroy` what it removes and `backup create` the databases it captures. `apply` without apps needs the whole environment. `state inspect` lists the holders, and each release with the apps it covers.

```sh
zirbana plan production --out release.json
zirbana apply --plan release.json
```

Every change of a named environment can be saved, including machines, networks, disks, services, queues, routes and daemons that do not exist yet. The file holds the changes with the digest of each image, captured source, schema and host program, what was read of the live databases and daemons, and the state they were decided on. An app is bound to its own [captured source](../docs/design/builds.md#02-capture), also for a machine that does not exist yet. A plan with unresolved parts cannot be saved.

`apply --plan` also runs the plans `rollback --out` and `destroy --out` save. Run the same command to resume a deployment, which continues when everything left of a change was reviewed. If an input, recorded state or a live resource changed independently, the command names the address that changed and does nothing. A plan for chosen apps compares what those apps use, so a release of another app leaves it valid. Repeating a completed plan verifies that its containers keep their IDs and remain running, then returns its release.

- Reports print as text, or as JSON with `--json`. `up --json` prints the ports and endpoints of a session once it runs
- `-C <folder>` or `ZIRBANA_DIR` selects another project. File arguments and the command of `exec` start from that folder
- `--timeout <duration>` or `ZIRBANA_TIMEOUT` bounds a project operation. An open `connect`, `exec` or `up` session outlives it
- Failures print causes and recovery commands on standard error and return the exit status below
- `connect` and `exec` return the status of the command they ran
- In a Python virtual environment, the engine runs `backend.py` with the environment's Python, also before you activate it
- `-v` to `-vvv` show what the engine does. `ZIRBANA_LOG` takes filter directives instead, such as `zirbana=debug`
- Directives for libraries, such as `aws_smithy_runtime=debug`, can log credentials
- `zirbana mcp` serves the same operations to an agent over standard input and output
- `zirbana prune` removes what ended sessions, expired containers, deleted checkouts, unused engines and unneeded build inputs left in this home
- `zirbana prune --system` does so for the engine's system folder on a machine
- `zirbana internal` holds the commands a service or library starts

To complete commands, options and files with Tab, add the line of your shell to its start file, in `zsh` after `compinit`.

```sh
source <(ZIRBANA_COMPLETE=bash zirbana)
source <(ZIRBANA_COMPLETE=zsh zirbana)
ZIRBANA_COMPLETE=fish zirbana | source
```

| [INDEX] | [STATUS] | [FAILURE]                                                                       |
| :-----: | :------: | :------------------------------------------------------------------------------ |
|  [01]   |    64    | Invalid command line                                                            |
|  [02]   |    65    | Refused definition, argument or recorded state, which the caller corrects       |
|  [03]   |    69    | Unavailable provider, machine or service, or a result with unresolved parts     |
|  [04]   |    70    | Defect of the engine                                                            |
|  [05]   |    75    | Cancellation, timeout or a claim another run holds, which a later run can clear |
|  [06]   |    77    | Missing permission or login                                                     |

CLI and MCP operations share requests and failure classes from `zirbana-deployment::requests`.

## [01]-[STATE]

State starts in the files of this computer. Move it to a [store](../docs/design/definition.md#05-stores) that the team shares, then name that store in the definition.

```sh
export ZIRBANA_ROOT_KEY="$(age-keygen -pq)"
zirbana state move --to '{"google.storage":{"bucket":"studio-state"}}'
```

Run `state move` with the definition that names the old store, and supply the credentials of both. It moves every environment in that store, declared or not, and prints the value for `state`. `--to local` moves state back into plain files on this computer.

- Environments held by another run stay in the old store, and the others move. The answer names them
- Keep the definition and run the command again until no environment remains
- The same command also continues after an interruption. A move that was killed holds its claim for up to a minute
- Later commands with the old definition fail and name the new store

To let another person or a runner read the state, collect the public key of each one with `age-keygen -y` in one file.

```sh
zirbana state share readers.txt
```

`state share` seals every environment to those keys alone and refuses a file without your own. A removed reader can still read copies it already made. New environments and plans saved with `--out` take the same readers, and `apply --plan` opens such a plan with `ZIRBANA_ROOT_KEY`. Without a shared store, saved plans stay plain JSON.

Killed runs can leave requests that nothing confirmed. `state repair` reads each at its supplier and records what happened. It finishes container replacements, orders nothing, and names the command that continues the rest. `--machine` limits it to one machine.

```sh
zirbana state repair production
zirbana state adopt production machine:db
```

`state adopt` records a server the definition declares with `adopt` or `existing`, and the SSH host key of its first login. On a server already recorded it reads the key alone and changes nothing at the supplier.

When a supplier never answered an order, `apply` waits for a decision where the order cannot be repeated safely. `state inspect` lists the open request. Look for its object at the supplier, then record what you found.

```sh
zirbana state settle production 0c9f6d0e-5f0e-4a0b-9d0e-3f8d2c7b1a55 --id i-0123456789abcdef0
zirbana state settle production 0c9f6d0e-5f0e-4a0b-9d0e-3f8d2c7b1a55 --absent
```

`--id` continues with that object. `--absent` lets the next `apply` order again. When a request consists of more than one order, the decision concerns the last one.
