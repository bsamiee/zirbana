# [COMMANDS]

Commands of the engine, what `plan` prints, how `apply` bounds its operations, how each command logs, and how each exits.

## [01]-[SET]

Commands of the engine, each a command a person types, a call of the declaring package, and a tool of the MCP server:

| [INDEX] | [COMMAND]                                              | [DOES]                                                                      |
| :-----: | :----------------------------------------------------- | :-------------------------------------------------------------------------- |
|  [01]   | `zirbana plan [environment]`                           | Prints what an apply of that environment would change, and changes nothing  |
|  [02]   | `zirbana apply [environment]`                          | Prints its plan, then makes that environment match the definition           |
|  [03]   | `zirbana up`                                           | Starts the parts this directory's apps need, for a working session          |
|  [04]   | `zirbana exec <app> -- <command>`                      | Runs one command on this computer with that app's values and settings set   |
|  [05]   | `zirbana emit`                                         | Prints the document the definition produces                                 |
|  [06]   | `zirbana generate`                                     | Writes the workflow file and its `actions.lock`                             |
|  [07]   | `zirbana connect <name>`                               | Opens a shell on a machine, a client on a part, or the dashboards           |
|  [08]   | `zirbana logs <name>`                                  | Reads logs of a machine, part, app, or daemon                               |
|  [09]   | `zirbana sandbox <part or image>`                      | Makes a container outside every environment                                 |
|  [10]   | `zirbana unlock <unit>`                                | Takes a lapsed lock over by the takeover rule, printing the holder replaced |
|  [11]   | `zirbana delete <instance>`                            | Deletes a retired instance, after its target's first tried restore          |
|  [12]   | `zirbana rollback <environment> [--to <release>]`      | Applies a kept release of that environment                                  |
|  [13]   | `zirbana restore <environment> <instance> --to <time>` | Restores an instance, or one database as `<app>.<key>`, to a time           |
|  [14]   | `zirbana ci <job>`                                     | Runs a job of the generated workflow                                        |
|  [15]   | `zirbana session serve`, `zirbana session attach`      | Runs the session process, and holds a test process's place on it            |
|  [16]   | `zirbana housekeeping [--system]`                      | Runs housekeeping of this computer once                                     |

- `<instance>` is one argument word wherever a command names an instance, `delete` and `restore` alike
- `plan`, `apply`, `up`, `exec`, `emit`, `generate`, `logs`, `connect`, `rollback`, `restore`, and `ci` start from the definition, and no copy is kept between commands
- `sandbox`, a bare fixture, and housekeeping need no definition
- Each command that starts from the definition writes the file each app reads, which Git ignores

## [02]-[PLAN]

`plan` and `apply` take the environment as their one positional argument, `local` where none is given, since `local` is the one environment every definition holds:
- Environments the document lacks are refused, naming `local` and each environment it holds
- `plan` installs and starts nothing, since a plan prints what an apply would change and changes nothing
- Endpoints an earlier operation makes print as deferred, as `containers: planned once Docker answers` where Docker does not answer
- Backends with no container start no guest and install no Docker, at plan and at apply
- Plans of a named environment read its secret store and refuse each missing secret by name, and change nothing there
- `plan` exits 0 whether or not it names changes, since a change is no failure, as `terraform plan` does unless asked for a detailed code
- `plan` prints text, and JSON under `--json`, as `terraform plan` and `pulumi preview` do

Each operation prints by its address, its action's word in lower case, and its cause, grouped by address:
- Text rows read `<kind> <name>: <action> (<cause>)`, as `container search: create (absent)`, and an address of `NoOp` as `<kind> <name>: unchanged`
- Changed and drifted rows name each path, as `container search: update (changed env.LOG_LEVEL)`, and a secret path by its path alone
- Create and delete of one address print as one replacement, `replace, start first` or `replace, stop first`, naming the immutable paths
- Unknown fields print by their path and the address that supplies them
- Vendor objects print as every other kind, as `droplet web: create (absent)` and `r2-bucket uploads: update (drifted cors)`
- Operations waiting for a window print with the hour each waits for
- JSON rows hold `address` as `{ unit, kind, name }`, `action`, `cause` with its paths, and `after` as the addresses each waits on

Plans of a named environment also print:
- Where each thing runs as placement places it, sorted by kind and then name
- Processes name each machine with their replica count, as `on box (2), web (1)` and in JSON `"on": {"box": 2, "web": 1}`
- Processes print what they run and how, as ``running `node dist/work.js --queue 'mail jobs'` once`` and `running its base's entry continuously`
- Stated `entry` prints as one POSIX shell line of its words, and `once` or `continuously` follows from its `once`
- Processes print each of `memory`, `cpus`, and `gpus` they state after `with`, memory in binary units, as `with memory 512.0 MiB, cpus 2`
- JSON rows of a process hold `entry` as its words, `runs` as `once` or `continuously`, and memory in bytes, each unstated field `null`
- Every other thing names its one machine, `on web` and `"on": "web"`, or its vendor, `at <vendor>` and `"at": "<vendor>"`
- Each image a placed container or app pulls prints its routes and digest, as `image ghcr.io/<owner>/<name>:1 signed by ghcr.io: at sha256:<digest>`
- Signed image names its signing host alone, in text, JSON, and `Debug` alike, and never its credential
- Each route, stated or derived, prints by its host, as `route search.example.com/api: to portfolio.web`, and in JSON under `routes`
- Route's target prints as `<app>.<process>` for a process, as its identity `container:<name>` for a container, and as `identity` for the directory
- Each app's build input and which case rebuilds it
- Its `window`, each stateful instance's use, limit, and days left, its cost, its pin, and each instance's recovery interval and tried restore

## [03]-[APPLY]

- `apply` prints its plan, then walks it
- Each operation runs under its endpoint's own bound: concurrency per endpoint, and a vendor account's stated rate apart from it
- `--parallel <n>` lowers every endpoint's concurrency to `n`, and `plan` reads each endpoint under the same bound
- Pulumi and Compose spell that bound `--parallel`, and a bound of 0 is refused as usage
- Applies stop at an operation left `Unresolved` with no recovery evidence, naming its address, its request, and each evidence read

## [04]-[LOGGING]

- Each command logs to standard error: warnings by default, information under `-v`, debugging under `-vv`, and nothing under `-q`
- `-v` and `-q` are global and exclusive, as `clap-verbosity-flag` gives them, and its level is the default directive of `EnvFilter`
- `ZIRBANA_LOG` holds `tracing-subscriber` filter directives, which replace that level wherever the variable holds one
- Empty `ZIRBANA_LOG` keeps the level, and a value that holds no filter is refused as usage
- `ZIRBANA_LOG` takes the product's `ZIRBANA_` prefix, so a consumer's `RUST_LOG` reaches no engine
- Failed commands write `error:` and their chain of causes to standard error under every level

## [05]-[EXIT]

Commands that succeed exit 0, as do `--help` and `--version`. A failed command exits with the `sysexits` code of its cause:

| [INDEX] | [CODE] | [NAME]        | [CAUSE]                                                                                        |
| :-----: | :----- | :------------ | :--------------------------------------------------------------------------------------------- |
|  [01]   | 64     | `USAGE`       | Argument the parser refuses, an environment or app the definition lacks, a filter              |
|  [02]   | 65     | `DATAERR`     | Document refused, a failed build, an unread share or record, an undecoded credential           |
|  [03]   | 66     | `NOINPUT`     | No definition in this directory                                                                |
|  [04]   | 69     | `UNAVAILABLE` | Docker, a machine, a vendor, or the secret store not answering, or a step not reached          |
|  [05]   | 70     | `SOFTWARE`    | Fault of the engine itself                                                                     |
|  [06]   | 71     | `OSERR`       | This computer's facts unread                                                                   |
|  [07]   | 73     | `CANTCREAT`   | Object another backend's mark holds under a wanted name                                        |
|  [08]   | 75     | `TEMPFAIL`    | Live lock of another run, an `Unresolved` operation, an image moved under its pin, a held port |
|  [09]   | 76     | `PROTOCOL`    | Answer the engine cannot read                                                                  |
|  [10]   | 77     | `NOPERM`      | Key, token, or host key refused                                                                |
|  [11]   | 78     | `CONFIG`      | Both definition files, a failed definition, a missing secret, an untunnelled Docker            |

- `Unresolved` operations exit 75, since the next run plans its `Read` again and resolves it once its system answers
- File or socket errors exit with the code their I/O kind maps to
