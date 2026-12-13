# [COMMANDS]

Commands of the engine, what `plan` prints, how `apply` limits its operations, the MCP server, how each command logs, how long a run may take, and how each exits.

## [01]-[SET]

Commands of the engine, each a command a person types, and each act among them a call of the declaring package and a tool of the MCP server:

| [INDEX] | [COMMAND]                                              | [DOES]                                                                          |
| :-----: | :----------------------------------------------------- | :------------------------------------------------------------------------------ |
|  [01]   | `zirbana plan [environment]`                           | Previews changes to an environment's managed resources                          |
|  [02]   | `zirbana apply [environment]`                          | Prints its plan, then makes that environment match the definition               |
|  [03]   | `zirbana up`                                           | Starts the parts this directory's apps need, for a working session              |
|  [04]   | `zirbana exec <app> -- <command>`                      | Runs one command here with an app's values, or a process's as `<app>.<process>` |
|  [05]   | `zirbana emit`                                         | Prints the document the definition produces                                     |
|  [06]   | `zirbana generate`                                     | Writes the workflow file and its `actions.lock`                                 |
|  [07]   | `zirbana connect <name>`                               | Opens a shell on a machine, a client on a part, or the dashboards               |
|  [08]   | `zirbana logs <name>`                                  | Reads logs of a machine, part, app, or daemon                                   |
|  [09]   | `zirbana sandbox <part or image>`                      | Makes a container outside every environment                                     |
|  [10]   | `zirbana unlock <unit>`                                | Takes a lapsed lock over by the takeover rule, printing the holder replaced     |
|  [11]   | `zirbana delete <instance>`                            | Deletes a retired instance, after its target's first tried restore              |
|  [12]   | `zirbana rollback <environment> [--to <release>]`      | Applies a kept release of that environment                                      |
|  [13]   | `zirbana restore <environment> [instance] --to <time>` | Restores an instance, one database as `<app>.<key>`, or all, to a time          |
|  [14]   | `zirbana adopt <environment> <kind>:<name>`            | Takes in an object another backend's mark holds, by an `Import`                 |
|  [15]   | `zirbana rotate <environment> [<name>]`                | Rotates generated credentials by successor, release, and retirement             |
|  [16]   | `zirbana mcp`                                          | Serves every act as a tool of a stateless MCP server over stdio                 |
|  [17]   | `zirbana ci <job>`                                     | Runs a job of the generated workflow                                            |
|  [18]   | `zirbana session serve`, `zirbana session attach`      | Runs the session process, and holds a test process's place on it                |
|  [19]   | `zirbana housekeeping [--system]`                      | Runs housekeeping of this computer once                                         |
|  [20]   | `zirbana relay`, `zirbana gateway`                     | Runs the relay or the gateway as its daemon or workload, never by a person      |
|  [21]   | `zirbana instance-manager`                             | Runs a PostgreSQL instance's manager beside it, never by a person               |
|  [22]   | `zirbana supervise`, `zirbana probe`                   | Runs a daemon's program under launchd, or a daemon's readiness check            |

- Acts are `plan` to `rotate` (rows [01] to [15]), and rows [16] to [22] are entry points their owners start
- `<instance>` is one argument word wherever a command names an instance, `delete` and `restore` alike
- Acts resolve a name to its kind, environment, and logical identity, and an unqualified name more than one thing holds is refused, listing each `<kind>:<name>`
- `delete` names a retired instance by name, adding the machine or vendor it retired from where one name holds more than one retirement, as `plan` prints
- `plan`, `apply`, `up`, `exec`, `emit`, `generate`, `logs`, `connect`, `unlock`, `delete`, `rollback`, `restore`, `adopt`, `rotate`, and `ci` start from the definition, and no copy is kept between commands
- `mcp` starts from the definition at each tool call of an act, never at its own start
- `sandbox`, a bare fixture, and housekeeping need no definition
- Each command that starts from the definition writes the file each app reads, which Git ignores

## [02]-[PLAN]

`plan` and `apply` take the environment as their one positional argument, `local` where none is given, since `local` is the one environment every definition holds:
- Environments the document lacks are refused, naming `local` and each environment it holds
- `plan` observes existing endpoints and leaves Docker installation and guest startup to commands applying resources
- Endpoints an earlier operation makes print as deferred, as `containers: planned once Docker answers` where Docker does not answer
- Backends with no container start no guest and install no Docker, at plan and at apply
- Plans of a named environment read its secret store and refuse each missing secret by name, and change nothing there
- `plan` exits 0 whether or not it names changes, since a change is no failure, as `terraform plan` does unless asked for a detailed code
- `plan` prints text, and JSON under `--json`, as `terraform plan` and `pulumi preview` do

Each operation prints by its address, its action's word in lower case, and its cause, grouped by address:
- Text rows read `<kind> <name>: <action> (<cause>)`, as `container search: create (absent)`, and an unchanged address prints no row
- Changed and drifted rows name each path, as `container search: update (changed env.LOG_LEVEL)`, and a secret path by its path alone
- Create and delete of one address print as one replacement, `replace, start first` or `replace, stop first`, naming the immutable paths
- Unknown fields print by their path and the address that supplies them
- Vendor objects print as every other kind, as `droplet web: create (absent)` and `r2-bucket uploads: update (drifted cors)`
- Operations waiting for a window print with the hour each waits for
- JSON rows hold `id`, `address` as `{ unit, kind, name }`, `action`, `cause` with its paths, `scope`, and `after` as the `id` of each operation it waits on

Plans of a named environment also print:
- Where each thing runs as placement places it, sorted by kind and then name
- Processes name each machine with their replica count, as `on box (2), web (1)` and in JSON `"on": {"box": 2, "web": 1}`
- Processes print what they run and how, as ``running `node dist/migrate.js` once at each release`` and `running its base's entry continuously`
- Stated `entry` prints as one POSIX shell line of its words, followed by `once at each release`, `once per new database`, or `continuously`
- Processes print each of `memory`, `cpus`, and `gpus` they state after `with`, memory in binary units, as `with memory 512.0 MiB, cpus 2`
- JSON rows of a process hold `entry` as its words, `runs` as `release`, `seed`, or `continuously`, and memory in bytes, each unstated field `null`
- Every other thing names each machine it runs on with its role where it holds one, `on box (primary), web (standby)`, or its vendor, `at <vendor>`
- JSON rows of such a thing hold `"on": {"box": "primary", "web": "standby"}`, a daemon's every machine, or `"at": "<vendor>"`
- Each image a placed container or app pulls prints its routes and digest, as `image ghcr.io/<owner>/<name>:1 signed by ghcr.io: at sha256:<digest>`
- Signed image names its signing host alone, in text, JSON, and `Debug` alike, and never its credential
- Each route, stated or derived, prints by its host, as `route search.example.com/api: to portfolio.web`, and in JSON under `routes`
- Route's target prints as `<app>.<process>` for a process, as its identity `container:<name>` for a container, and as `identity` for the directory
- Each app's build input and which case rebuilds it
- Its `window`, each stateful instance's use, limit, and days left, its cost, its pin, and each instance's recovery interval and tried restore

## [03]-[APPLY]

- `apply` prints its plan, then walks it
- Each operation runs under its endpoint's concurrency limit, and each vendor call under the rate limit of every quota scope it falls under
- `--parallel <n>` lowers every endpoint's concurrency limit to `n` and no rate limit, and `plan` reads each endpoint under the same limit
- Pulumi and Compose spell that limit `--parallel`, and 0 is refused as usage
- Operations left `Unresolved` with no recovery evidence block their dependents and every operation over their mutation scope
- Independent branches finish, and the run then exits naming each such address, its request, and each evidence read

`adopt` moves an object from the backend whose mark holds it, as Terraform's `removed` block in the source and `import` block in the target do:
- It opens the source backend's state by the operator's age identity and takes an exclusive claim on the unit owning the object
- It recovers each outstanding `Request` of that unit over the object, so no interrupted or concurrent apply of the source still acts on it
- It plans a `Forget` of the address in the source unit, then an `Import` of its physical identity here, and prints both before it applies them
- Creation-only outputs the source unit sealed for the object are sealed again into this unit's credentials by the `Import`
- Kinds whose mark changes in place (a tag, a label, a record comment) take this backend's mark by an `Update` under the vendor's precondition after the `Import`
- Docker labels are fixed at create, so an adopted container takes this backend's labels at its next replacement, and an adopted volume keeps its own
- Marks naming a backend whose `Forget` this unit's `Import` recorded read as this backend's own, so a fixed label refuses nothing
- Sources whose state the operator's identity cannot open are refused by name, and a source holding no unit that claims the object is skipped to the `Import`

## [04]-[MCP]

`zirbana mcp` serves the acts to an agent as an MCP server of revision 2026-07-28, which holds no session and no `initialize`:
- Agents' clients start `zirbana mcp` in the definition's folder and speak JSON-RPC over its stdin and stdout, one message per line
- Logs go to stderr under the levels of every command, and stdout holds MCP messages alone
- `rmcp`, the protocol's official Rust SDK, serves the transport, and `cli` holds each tool's handler
- Each request carries its protocol version and client capabilities in `_meta`, and the server answers each alone, as every request of the revision is
- Each tool call runs the definition again, as every act does, so calls share nothing but stored state and the engine folder
- Versions the server does not serve are answered `UnsupportedProtocolVersionError` listing `2026-07-28`, and an `initialize` the same way
- Stdin reaching its end ends the server: `rmcp` waits 5 seconds for calls in progress, then cancels each
- Operations a cancel cuts stay `Pending`, which the next run recovers

`server/discover`, which every server of the revision answers, names the server `zirbana` at the engine's version and its one capability, `tools`, and no `logging`, which the revision deprecates in favor of stderr.

Tools:
- Each act of rows [01] to [15] is one tool named for its command, `plan` to `rotate`
- Each tool's `inputSchema` and `outputSchema` are generated from the act's argument and result types in `document`, the one description every generator reads
- Tool results hold the act's JSON output as `structuredContent` and its text output as one text block, the same bytes `--json` and the text form print
- MCP tool calls are requests a client times out, so no tool holds its call open past its act's own work
- Each tool takes its command's arguments and options as named fields, so `apply` prints its plan into its result and walks it as the command does
- `exec` answers its command's status and output once the command ends
- `up` answers once its parts are ready, with their loopback ports and the app files written, and the server holds those parts until its stdin ends
- `logs` answers the records of its window and the time of its last, and a call whose window starts there answers each record after it
- Agents so follow a log by successive calls
- `sandbox` answers the container's name and lifetime, and its later acts take that name
- `connect` holds no terminal as a tool: its `input` text is the standard input of the shell or client the command opens
- Its call answers that program's output and status, as `zirbana connect <name> < <file>` does
- `connect telemetry` answers the dashboards' URL, held by the server until its stdin ends
- `notifications/progress` reports each operation's outcome while `apply`, `rollback`, `restore`, `adopt`, and `rotate` run, under the `progressToken` its request holds, and a request holding none takes no progress
- `notifications/cancelled` stops an act before its next operation

Errors:
- Refusals and failed acts answer `isError: true` and one text block of the command's `sysexits` name and code and its error chain
- Their results hold no `structuredContent`, since `outputSchema` states the act's result alone
- Malformed requests and unknown tools answer a JSON-RPC error, as the revision states for a protocol fault
- Acts meeting another run's live lock answer `TEMPFAIL`, and the agent's next call plans again

Peers:
- Aspire's `aspire agent mcp` serves an AppHost's resources over stdio as tools (`list_resources`, `list_console_logs`, `execute_resource_command`), which `mcp` takes
- Aspire's tools reach a running AppHost, where each of Zirbana's runs the definition again, since the revision holds no session between calls

## [05]-[LOGGING]

- Each command logs to standard error: warnings by default, information under `-v`, debugging under `-vv`, and nothing under `-q`
- `-v` and `-q` are global and exclusive, as `clap-verbosity-flag` parses them, and its level is the default directive of `EnvFilter`
- `clap-verbosity-flag` reads `-q` as errors alone and `-qq` as none, and the engine takes both as none
- `ZIRBANA_LOG` holds `tracing-subscriber` filter directives, which replace that level wherever the variable holds one
- Empty `ZIRBANA_LOG` keeps the level, and a value that holds no filter is refused as usage
- `ZIRBANA_LOG` takes the product's `ZIRBANA_` prefix, so a consumer's `RUST_LOG` reaches no engine
- Failed commands write `error:` and their chain of causes to standard error under every level

## [06]-[RUNS]

Each act is one run, a command or one MCP tool call, and `timeout` of `backend` states how long a run can take, a duration counted from the command's start:
- Runs catch `INT` and `TERM` from their start, the definition's own program included, which ends with its run
- The definition's program runs before its document states the `timeout`, so a run whose program outlasts it ends as soon as its document is read
- A run that starts the engine again under Docker's group carries its start into the new process, so one run holds one deadline
- The `timeout` bounds the engine's own work and ends where a held or delegated session begins: `up`'s hold, `exec`'s command, `connect`'s shell or client, and `logs` following
- A run's work is one future its deadline and the signals race, so when either ends it the run stops waiting on each call it holds, starts no other, and no call holds a timeout of its own
- A system that accepted a request can still complete it, and the next run reads what it left before acting over it, each operation of the journal that a cut leaves `Pending` among them
- Processes a run started end with it, and its runtime ends in the background, so a blocking call it held, a name lookup or a file lock, delays no exit
- Runs ended by their `timeout`, an `INT`, or a `TERM` exit 75, naming the command and the `timeout` or the signal, and `up`'s hold ends at either with 0

Unstated, a run takes its invoker's deadline and the engine states none, as a worker with no `timeout` has none:
- A person's `INT`
- An agent client's `notifications/cancelled`, which ends that tool call's run alone
- CI's job limit, at which the runner sends `INT`, then `TERM`, to the step's process, which the workflow makes the engine itself

Peers:
- Terraform and Pulumi bound each operation of a provider's resource, a default the provider states, and hold no deadline over a run, stopping at a first `INT`
- Pulumi's interrupted update leaves `pending_operations` in its checkpoint, which a later `refresh` reads
- Kamal bounds a container's health and its drain alone, and Aspire's waits and deploy run on a cancellation token alone
- A Kubernetes Job's `activeDeadlineSeconds` and a CI job's limit bound a whole run
- Zirbana takes one deadline over a whole run from the Job and the CI job, the pending operations a cut leaves from Pulumi, and no default per operation, since such a default is a number no owner states

## [07]-[EXIT]

Commands that succeed exit 0, as do `--help` and `--version`. A failed command exits with the `sysexits` code of its cause:

| [INDEX] | [CODE] | [NAME]        | [CAUSE]                                                                                                   |
| :-----: | :----- | :------------ | :-------------------------------------------------------------------------------------------------------- |
|  [01]   | 64     | `USAGE`       | Argument the parser refuses, a name the definition lacks or more than one thing holds, a filter           |
|  [02]   | 65     | `DATAERR`     | Document refused, a failed build, an unread share or record, an undecoded credential                      |
|  [03]   | 66     | `NOINPUT`     | No definition in this directory                                                                           |
|  [04]   | 69     | `UNAVAILABLE` | Docker, a machine, a vendor, or the secret store not answering, an endpoint not reached, a runtime absent |
|  [05]   | 70     | `SOFTWARE`    | Fault of the engine itself                                                                                |
|  [06]   | 71     | `OSERR`       | This computer's facts unread                                                                              |
|  [07]   | 73     | `CANTCREAT`   | Object another backend's mark holds under a wanted name                                                   |
|  [08]   | 74     | `IOERR`       | File or socket that cannot be read or written, a folder in the definition's place                         |
|  [09]   | 75     | `TEMPFAIL`    | Live lock of another run, an `Unresolved` operation, an image moved under its pin, a held port            |
|  [10]   | 76     | `PROTOCOL`    | Answer the engine cannot read                                                                             |
|  [11]   | 77     | `NOPERM`      | Key, token, or host key refused                                                                           |
|  [12]   | 78     | `CONFIG`      | Definitions past one or failed, untunnelled Docker, missing secret or store config, unset `DOPPLER_TOKEN` |

- `Unresolved` operations exit 75, since the next run plans its `Read` again and resolves it once its system answers
- Runs that their `timeout`, an `INT`, or a `TERM` ends exit 75, since the next run reads what they cut
