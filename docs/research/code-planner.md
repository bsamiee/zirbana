# [CODE_PLANNER]

Inventory of `crates/planner` read whole on 2026-11-29: 20 files, 3,721 lines, every line read, against `docs/DESIGN.md` sections 05.3, 06.4, 07.4, 07.5, 08.3, 09.3, 15.4, 16.3, 17, 18, 19, 20.3, 20.5, and 26.2, the peer inventories `peers-compute.md` and `peers-engine.md`, and the crate's consumers in `crates/executor`, `crates/drivers`, and `crates/cli` where a verdict needs them. Peer sources were read at their default branch on 2026-11-29: Docker Compose `internal/planning/plan.go` and `pkg/compose/reconcile.go`, Uncloud `pkg/client/deploy/{container,strategy,deploy}.go`. Crate members were checked in `~/.cargo/registry/src` at the version `Cargo.lock` holds. Tests of the crate live in `tests/src` and are outside this scope, so no test is judged here. A finding read from code alone with no trial is marked inferred.

## [01]-[FILES]

| [INDEX] | [PATH]                      | [LINES] | [VERDICT] | [DESIGN]                     |
| :-----: | :-------------------------- | ------: | :-------: | :--------------------------- |
|  [01]   | `Cargo.toml`                |      45 |   Keep    | None                         |
|  [02]   | `src/lib.rs`                |      19 |  Rebuild  | None                         |
|  [03]   | `src/error.rs`              |     116 |  Rebuild  | 17.8, 17.3, 19.1             |
|  [04]   | `src/plan.rs`               |     305 |  Rebuild  | 26.2, 19.6                   |
|  [05]   | `src/docker.rs`             |     688 |  Rebuild  | 17.6–17.9, 18.4, 20.3        |
|  [06]   | `src/docker/access.rs`      |      72 |  Rebuild  | 17.3                         |
|  [07]   | `src/docker/deadline.rs`    |      51 |   Keep    | 18.6                         |
|  [08]   | `src/docker/guest.rs`       |     156 |  Rebuild  | 17.4, 19.1                   |
|  [09]   | `src/docker/probe.rs`       |      39 |   Keep    | 18.4                         |
|  [10]   | `src/docker/registry.rs`    |     125 |   Keep    | 17.8                         |
|  [11]   | `src/folder.rs`             |     133 |   Keep    | 19.1                         |
|  [12]   | `src/machine.rs`            |      75 |  Rebuild  | 16.3                         |
|  [13]   | `src/proxy.rs`              |      99 |  Rebuild  | 15.4                         |
|  [14]   | `src/session.rs`            |     113 |   Keep    | 20.5                         |
|  [15]   | `src/share.rs`              |     430 |  Rebuild  | 06.4, 07.4, 07.5, 08.3, 09.3 |
|  [16]   | `src/supervisor.rs`         |     418 |  Rebuild  | 19.2–19.4, 19.6              |
|  [17]   | `src/supervisor/launchd.rs` |     221 |   Keep    | 19.3, 19.5, 19.6             |
|  [18]   | `src/supervisor/systemd.rs` |     228 |   Keep    | 18.2, 19.3, 19.5, 19.6       |
|  [19]   | `src/tend.rs`               |     177 |   Keep    | 19.6, 18.6                   |
|  [20]   | `src/variables.rs`          |     211 |  Rebuild  | 05.3, 13.3                   |

What each file of that table does:

| [INDEX] | [PATH]                      | [DOES]                                                                                   |
| :-----: | :-------------------------- | :--------------------------------------------------------------------------------------- |
|  [01]   | `Cargo.toml`                | Manifest: 24 dependencies, harness off                                                   |
|  [02]   | `src/lib.rs`                | Module list and the `PlanError` export                                                   |
|  [03]   | `src/error.rs`              | One 30-variant `PlanError` and the `Held` refusal formatter                              |
|  [04]   | `src/plan.rs`               | Plan rows of `local` and of a named environment, text and JSON; engine copy; secret gate |
|  [05]   | `src/docker.rs`             | Create bodies, config hash, parts, images, pulls, the container reconcile, labels        |
|  [06]   | `src/docker/access.rs`      | Docker install argv, `/etc/passwd` and `/etc/group` reads, `sg docker` rerun             |
|  [07]   | `src/docker/deadline.rs`    | Expiry deadline and renewal by received bytes                                            |
|  [08]   | `src/docker/guest.rs`       | Lima guest file, listing judgment, `limactl` steps, login agent                          |
|  [09]   | `src/docker/probe.rs`       | Health check or helper probe words for `ready`                                           |
|  [10]   | `src/docker/registry.rs`    | Registry read as a state machine: each answer judged, next request named                 |
|  [11]   | `src/folder.rs`             | Every path of the engine folder from one `Own` value                                     |
|  [12]   | `src/machine.rs`            | Machine baseline judgment: four steps from raw command bytes                             |
|  [13]   | `src/proxy.rs`              | Traefik files for object storage fronts and unlocked buckets                             |
|  [14]   | `src/session.rs`            | Session label and the hold counts of the session process                                 |
|  [15]   | `src/share.rs`              | Share reconcile of PostgreSQL, Valkey, and SeaweedFS, pooler limits                      |
|  [16]   | `src/supervisor.rs`         | Daemon files, status reads, removals, `after` ranks, the `tend` timer                    |
|  [17]   | `src/supervisor/launchd.rs` | Property list writer and reader over `quick-xml`                                         |
|  [18]   | `src/supervisor/systemd.rs` | Unit writer, quoting by position, unit reader, `tend` timer units                        |
|  [19]   | `src/tend.rs`               | Sweep and trim decisions of `tend`                                                       |
|  [20]   | `src/variables.rs`          | Connection values of an app on this computer, local telemetry variables                  |

Reason behind each verdict of that table:
- `Cargo.toml`: Rows follow the rebuild; each dependency has a reader today
- `src/lib.rs`: Module set changes with one planning model; exports a `Held` that four modules name differently
- `src/error.rs`: One error spans Lima listings, `/etc/group`, store records, TOML, and systemd quoting
- `src/plan.rs`: 2 unrelated plan forms, a second vocabulary re-naming every change, and a secret check that is no plan
- `src/docker.rs`: Sound label-and-hash model, but networks and volumes inferred from bodies, waves by list position, 53 lines past 150
- `src/docker/access.rs`: Builds a `std::process::Command` in a pure crate, parses account files by hand, holds pins outside `catalog`
- `src/docker/deadline.rs`: Matches the design rule for rule, pure, small
- `src/docker/guest.rs`: Guest file is an untyped `json!` object, and edits are `yq` text
- `src/docker/probe.rs`: Matches the design, one function
- `src/docker/registry.rs`: Only module whose shape is the target model: observed answer in, next step as data out
- `src/folder.rs`: One source for every path; names `Own` and `kept` and a duplicate `SESSION` constant change
- `src/machine.rs`: Four of the baseline's steps, raw bytes decoded lossily, release parsed after construction
- `src/proxy.rs`: Fronts alone of the proxy's design, a hand subset of Traefik's file schema, four passes over one iterator
- `src/session.rs`: Pure state machine over a monotonic instant the caller passes, as the design states
- `src/share.rs`: 3 members' procedures in one file, one bag struct of every member's fields, a copy of `resolver`'s types
- `src/supervisor.rs`: `decided` and `Act` are sound; `planned` is 80 dense lines and status text is parsed through a fabricated JSON object
- `src/supervisor/launchd.rs`: Writer matches `plutil`; the reader's recursion takes a bound
- `src/supervisor/systemd.rs`: Quoting follows the design's table; the reader parses each value twice
- `src/tend.rs`: Decisions match the design; label parses go through `serde` and a lint-forced exhaustive match
- `src/variables.rs`: Empty-string defaults, port meaning by list position, loopback values alone

Counts: keep 9, rebuild 11, delete 0.

## [02]-[ONE_MODEL_OR_SPECIAL_CASES]

Planning here is a set of per-kind special cases, each with its own observed type, its own change type, and its own ordering rule, joined by the binary and by `executor`'s fixed sequence:

| [INDEX] | [KIND]             | [OBSERVED]                                     | [CHANGE]                                             |
| :-----: | :----------------- | :--------------------------------------------- | :--------------------------------------------------- |
|  [01]   | Containers         | `docker::Observed` `docker.rs:160`             | `docker::Change` `docker.rs:177`                     |
|  [02]   | Networks, volumes  | Same reads                                     | Same enum, inferred from container bodies            |
|  [03]   | Daemons            | `supervisor::Observed` `supervisor.rs:105`     | `supervisor::Act` and `Change` `supervisor.rs:66,81` |
|  [04]   | Engine copy, timer | `differs: bool` the caller computes            | `Install` `plan.rs:119`                              |
|  [05]   | Mac guest          | Listing bytes `guest.rs:71`                    | `Guest` and argv `Vec<Vec<&str>>` `guest.rs:31,128`  |
|  [06]   | Machine baseline   | `machine::Read` of raw bytes `machine.rs:25`   | `machine::Step` `machine.rs:15`                      |
|  [07]   | PostgreSQL shares  | `share::Server` `share.rs:88`                  | `share::Step`, 15 variants `share.rs:127`            |
|  [08]   | Valkey shares      | `BTreeMap<String, share::Held>`                | `share::Acl` `share.rs:176`                          |
|  [09]   | SeaweedFS shares   | `share::Objects` `share.rs:191`                | `share::Action` `share.rs:203`                       |
|  [10]   | Proxy files        | `Option<&[u8]>`                                | `Option<Vec<u8>>` `proxy.rs:72`                      |
|  [11]   | `tend` sweep, trim | `tend::Observed`, `tend::Held` `tend.rs:26,52` | `Sweep`, `Trim` `tend.rs:35,61`                      |
|  [12]   | Named environment  | None: `Placement` of `resolver` alone          | None: rows of where things run `plan.rs:81,266`      |

Ordering rule of each kind of that table:

| [INDEX] | [KIND]             | [ORDERING]                                                               |
| :-----: | :----------------- | :----------------------------------------------------------------------- |
|  [01]   | Containers         | `Steps` buckets, waves by a unit's index in its part `docker.rs:480,534` |
|  [02]   | Networks, volumes  | Fixed bucket `prepared` or `cleared` `docker.rs:544-545`                 |
|  [03]   | Daemons            | Removals, then `after` layers `supervisor.rs:332-365`                    |
|  [04]   | Engine copy, timer | `executor/src/lib.rs:73-79`, first                                       |
|  [05]   | Mac guest          | `executor::guested`, before everything                                   |
|  [06]   | Machine baseline   | Array order `machine.rs:74`                                              |
|  [07]   | PostgreSQL shares  | Concatenation order `share.rs:351,355`                                   |
|  [08]   | Valkey shares      | None                                                                     |
|  [09]   | SeaweedFS shares   | Concatenation order `share.rs:419`                                       |
|  [10]   | Proxy files        | None                                                                     |
|  [11]   | `tend` sweep, trim | Fixed in `drivers::docker::sweep`                                        |
|  [12]   | Named environment  | Sorted rows                                                              |

What follows from the table:
- Eleven change vocabularies exist, and `plan.rs:23-66,246-258` maps 2 of them onto a twelfth (`Thing`, `Act`) to print them, so each new kind edits the printer
- No change carries a cause, an identity shared across kinds, or an edge to what it waits on
  - Order is position: wave index, `after` rank, concatenation, `executor`'s fixed sequence
- Cross-kind order the design states lives in the binary and `executor`, never in a plan the plan command can print
  - Order of `DESIGN.md` 07.4: a part's server, its gate, PgBouncer, its gate, then its shares
- `ARCHITECTURE.md` 02.1 gives `planner` "units, changes per unit in order", and no unit exists in the crate: `Unit` appears only as `catalog::Unit`, a container of a member
- Named environment's "plan" reads no live state and names no change: `Plan::Placed` prints placement (`plan.rs:81,266-305`)

Peers plan as one model:
- Compose v5: one `Plan` of `PlanNode { Operation { Type, ResourceID, Cause }, DependsOn, Group, Phase }`
  - Nodes sit in topological order (`internal/planning/plan.go:124-170`)
  - One `reconcile` over networks, volumes, and containers produces the plan (`pkg/compose/reconcile.go:274-433,704-1180`)
  - Consumers of each object drive its recreation
- Pulumi: one step generator turns every registration into a step of one kind set against one snapshot (`peers-engine.md` 02.2 row [03])
  - Kinds are same, create, update, replace, delete, read, and import, and steps run as a DAG
- OpenTofu: one graph of nodes built by transformers and walked under a parallelism bound (`peers-engine.md` 02.2 row [01])
- Uncloud: one `ServicePlan` of operations per service (`pkg/client/deploy/container.go:12-60`)
  - Plan comes from `EvalContainerSpecChange`'s 3 states `UpToDate`, `NeedsUpdate`, `NeedsRecreate`
  - Host port and single-replica volume choose stop-first or start-first per container (`strategy.go:452-475`)

## [03]-[FINDINGS]

### [03.1]-[LIB_AND_ERROR]

- `lib.rs:19`, `machine.rs:39`, `share.rs:166`, `tend.rs:52`: four public types named `Held`, a broad word holding four kinds
  - Meanings are a refused Docker name, a machine's baseline reading, a Valkey user's rules, and the engine folder's entries
- `error.rs:33-98`: `PlanError` holds 30 variants, and each module returns every other module's failures:
  - Lima (`Home`, `Listed`), Linux groups (`Unlisted`, `Grouped`, `Group`, `Nul`), supervisors (`Status`, `Path`, `Broken`)
  - Store records (`Unported`, `Unrecorded`, `Unlogged`, `Unvalued`, `Unhomed`)
  - Docker (`Platformless`, `Gateway`, `Bridgeless`, `Undigested`, `Untunnelled`), TOML (`Toml`), and hashing (`Hash`)
- `error.rs:39,76,78`: `#[from]` on `serde_path_to_error::Error`, `serde_json::Error`, and `toml::ser::Error` lets `?` turn any such failure in any module into one variant
  - Message of that variant names one cause: `Listed` names Lima's listing for every path-tracked decode
- `error.rs:49,52-56,60,68`: `String` fields (`label`, `output`, `user`, `spelling`, `image`, `found`) where typed values exist (`Name`, `Reference`)
- `error.rs:87`: `Time(Box<Refusal>)` wraps a `Refusal` as an error, where `STANDARD.md` 02 holds refusals as `Refusal` of `types`
- `error.rs:13`: the error module imports `docker::access::GROUP` to spell remedies, so messages own a constant of another module

### [03.2]-[PLAN]

- `plan.rs:79-82`: `Plan` joins `Local` and `Placed`, which share no field and no meaning; one is a diff against live state, the other a placement listing
- `plan.rs:23-66,246-258`: `Thing` and `Act` restate `docker::Change` and `supervisor::Act` for display, and `From<&supervisor::Act>` re-names each variant; the change type itself should print
- `plan.rs:104-116,230-231`: `Local<C = Option<Steps>>` with a higher-ranked `Into<Option<&Steps>>` bound serves one alternate parameter, speculative generality (inferred from the 2 constructions in `cli/src/commands/{plan,apply}.rs`)
- `plan.rs:119-123,217`: `Install.version` always holds `env!("CARGO_PKG_VERSION")`, a field carrying what the operation knows, and `differs: bool` is a judgment the caller makes outside the planner
- `plan.rs:220-228`: `unheld` judges secrets against the secret store, a resolution concern with no plan row; it belongs beside the secret store's reading
- `plan.rs:236`: the engine row's name is built by `format!("{version} {scope}")`, text standing for a typed pair
- `plan.rs:292-294`: a route's address is assembled by hand from zone, subdomain labels, and path, where the route type should display itself
- `plan.rs:149-157`: `Copies` names replicas, the field's word (`DESIGN.md` 26.2 says "replica count"), and `Runs` restates `Restart`

### [03.3]-[DOCKER]

- `docker.rs:483-498,536-537`: wanted networks and volumes are recovered from the string keys of each body's `EndpointsConfig` and from mount sources
  - Neither is a wanted object, and network labels are guessed by `all_equal_value` over joining rows (`docker.rs:489`)
  - Compose v5 reconciles both as objects (`reconcile.go:274-600`)
- `docker.rs:513,658-671`: `Option<Option<ContainerUpdateBody>>` encodes recreate, unchanged, and update as `None`, `Some(None)`, `Some(Some)`; Uncloud's `ContainerSpecStatus` names the 3 states
- `docker.rs:480,534`: waves are a unit's index in its part
  - PgBouncer follows its server by list position, and a declared container's dependence on a part has no edge
- `docker.rs:305`: `observed.iter().find` per wanted container, a linear search per row over keyed data
- `docker.rs:322,336-339,355-359`: the reverse proxy is a `bool` in a `(bool, Reach)` tuple
  - Its fronts, flags, and upload are built inside the container planner, a category special-cased in the generic path
- `docker.rs:324,352`: a unit's loopback port is `Result<Option<NonZero<u16>>, NonZero<u16>>`, an error channel carrying "no port recorded" through a tuple of 3
- `docker.rs:379-381`: parts are always `Start::Manual`, `Restart::Never`, `Lifetime::Ephemeral`, so `parts` plans development parts of `local` alone and no part on a machine
- `docker.rs:370-372`: secrets are written into `Env` as plain `String`, and `Wanted`'s `Debug` redacts by splitting each pair on `=` (`docker.rs:89-96`)
- `docker.rs:394-397`: `containers` walks its names twice, once to collect refusals and again to map them
- `docker.rs:405-406`: a member's platforms are keyed by `"os/arch"` text that the planner splits and compares, and found by a linear `find`
- `docker.rs:219-230`: `allocated` and `outdated` read Docker's error text; Docker gives no code for either, so the reading stays and is the judgment `ARCHITECTURE.md` 02.1 assigns the planner
- `docker.rs:287-291`: CIDR coverage of `127.0.0.0/8` is computed by hand from split text; no network type sits in the graph (`ipnet` is absent from `Cargo.lock`), so a row would enter for it
- `docker.rs:445`: the registry image pin sits in the planner, and `access.rs:15-19` pins Docker's script and release there too, where `ARCHITECTURE.md` 06.2 places every pin in `catalog` for `cargo xtask bump`
- `docker.rs:520-529`: a match naming every variant to pick creates and recreates, which disappears once each change carries its wanted object uniformly
- `docker.rs:532-533`: pulls sorted then deduplicated by a pair, where an ordered set keyed by (name, digest) holds each once
- `docker.rs:649-652`: `labelled` allocates `key.to_string()` on every lookup, called for each of 8 keys per container per plan
- `docker.rs:654-680`: `resources!` classifies every field of `ContainerUpdateBody` as updated or fixed; keep this
  - Macro destructures the default with both lists, so a `bollard-stubs` field added unclassified fails the build
- `docker.rs`: 53 of 688 lines pass 150 columns and 110 pass 120, density standing in for declarations

### [03.4]-[DOCKER_MODULES]

- `access.rs:5,51-71`: `regrouped` returns `std::process::Command`, a process handle in a crate `STANDARD.md` 02 keeps from I/O; the rerun is data (program, arguments, one variable) the driver turns into a process
- `access.rs:34-40,53-56`: `/etc/passwd` and `/etc/group` are parsed by `split(':')`
  - `sysinfo` 0.40.4, a ledger crate, gives `User::id`, `name`, and `groups` (`src/common/user.rs:58,95,112`) to the driver
  - Driver would hand typed accounts in (inferred equal on every input, untried)
- `access.rs:43-49` against `DESIGN.md` 16.3: a computer runs the script from a file and a machine from standard input, 2 forms of one install
- `guest.rs:39-69`: Lima's file is a `serde_json::json!` object with `"vz"`, provision modes, and a shell script spelled as text
  - `limactl generate-jsonschema` prints Lima's own schema, from which a typed record could be generated (inferred, untried)
- `guest.rs:101-105,33`: `Guest::Made.edits` holds `yq` expressions (`.cpus = 4`), a change spelled as text in place of the fields it changes
- `guest.rs:84-88`: `Status` decodes `Running`, `Stopped`, `Broken`; a listing in any other status fails the plan as unreadable (inferred from Lima's status set, unread)
- `guest.rs:140-154`: the login agent is a `Daemon` planned through the supervisor, the one place a special case joins a general model
- `registry.rs:49-56`: `Unread` has no `Display` and `Unread::Status` carries nothing, so the driver supplies the status and body the design names

### [03.5]-[FOLDER_MACHINE_PROXY]

- `folder.rs:67-90,95`: `Own` and `kept` are words no field uses for a path and its function; the values are engine-folder paths
- `folder.rs:38` against `folder.rs:17`: `SESSION` restates `Subfolder::Session`'s word
- `folder.rs:6`: the folder module imports `docker::guest::NAME`, a dependency pointing from paths into one driver concern
- `machine.rs:25-30,50-57`: exit codes as `u32` and outputs as raw bytes, the release decoded by `from_utf8_lossy` (`machine.rs:56`) and parsed only in `baseline` (`machine.rs:63`), so an unreadable release travels as a valid `Held`
- `machine.rs:62-75` against `DESIGN.md` 16.3: Docker, start, group, and Git alone
  - Store filesystem, `xfsprogs`, tailnet join, `tend` system timer, engine copy, and daemon units are absent
  - No record of owned files exists (`peers-compute.md` 01 says the same)
- `proxy.rs:17-68`: Traefik's dynamic file is a hand subset of the schema Traefik publishes for its file provider
  - Subset holds routers, middlewares, and services (inferred: schema not fetched)
- `proxy.rs:83-96`: `fronted` walks one cloned iterator four times for flags, routers, middlewares, and services
- `proxy.rs:72-81`: the change is `Option<Vec<u8>>` of new bytes, one more change form

### [03.6]-[SHARE]

- `share.rs:54-62`: `Wanted` holds PostgreSQL's `extensions`, `folder`, `replicas`, `work` beside SeaweedFS's `lock`
  - `planned` ignores `lock` (`share.rs:314`) and `drivers/src/share/seaweedfs.rs:221` reads it, so a bucket share can carry extensions
  - `resolver::ShareKind` already states each kind's fields
- `share.rs:66-77,222-237`: `Row` and `Home` copy `resolver::Work` and `resolver::Home` with names spelled to text, and `stream: bool` restates `Category::Stream`
- `share.rs:307,380,423`: 3 `merge_join_by` reconciles of wanted against observed by name, one per member
  - Each holds its own create, keep, and retire arms: one reconcile shape written 3 times
- `share.rs:272-357`: `planned` is 85 lines holding capacity arithmetic, role reconcile, and per-database steps, with constants `MOVERS`, `SPARE`, and `2048` inline (`share.rs:273-274,287`)
- `share.rs:299`: roles are read per share (`Observed.roles`) and merged into one map
  - PostgreSQL holds roles once per server, so the observed shape misstates its source (inferred)
- `share.rs:338-350` against `DESIGN.md` 06.4 row [04]: `Use` and `Send` grant a queue's roles and no step revokes a sender no request names
- `share.rs:295-297`: `limits.ini` is rendered by `format!`, compared by bytes as the design states
- `share.rs:148-163,362-369`: Valkey rules carry categories and commands as `String` (`"admin"`, `"dangerous"`, `"all"`, `"info"`), and `Other(String)` holds every rule the reader cannot type
- `share.rs:45`: `IDLE` is the duration `"1min"` as text, which the driver interpolates into SQL
- `share.rs:392-396`: the IAM policy is an untyped `json!` object
- `share.rs:202`: `Action` derives `IntoStaticStr`, so a variant's name is the IAM `Action` parameter, a string spelled by a Rust identifier (inferred from the derive and `drivers/src/share/seaweedfs.rs`)

### [03.7]-[SUPERVISOR]

- `supervisor.rs:61` and `docker.rs:32`: `OWN`, the product's identity prefix, sits in the supervisor module, and Docker labels import it from there
- `supervisor.rs:74-78,113-118,147,167`: `File`, `Filed`, `filed`, and `files` name a file's bytes, a file's parsed facts, a job file's path, and a daemon's rendered files; four meanings under one stem
- `supervisor.rs:204-272`: `launchctl list` and `systemctl show` text is turned into a `serde_json::Value` object and decoded through `serde_path_to_error`, a decode of a document nobody wrote
- `supervisor.rs:224-229`: the wait status is split by hand into exit code and signal; `rustix` 1.1.6's `WaitStatus` builds only from a wait (`process/wait.rs:84-86`, `new` is `pub(crate)`), so the hand decode stays
- `supervisor.rs:303-312` and `tend.rs:101-107`: a match naming all five `Refusal` variants to discard a parse error
  - Lints refuse `.ok()` and forced the match; per `CLAUDE.md` a rule forcing this form is rebuilt in Rasm
- `supervisor.rs:317`: held files are matched to daemons by `strip_prefix`, `split_once('.')`, and `Name::try_new` of a file name
- `supervisor.rs:332-341`: `after` ranks are a hand layering by `iter::successors`, quadratic per layer
  - Cycle yields an empty layer, its members take no rank and group under `None`, which sorts before rank 0
  - Case is unreachable while check refuses cycles (`DESIGN.md` 19.3)
- `supervisor.rs:286-366`: `planned` is 80 lines mixing refusals, rendering, removal discovery, ranking, and act decisions; 21 lines pass 150 columns
- `supervisor.rs:390-398`: `decided` is the design's table of `load`, `reload`, `write`, `unchanged` as one match; keep it

### [03.8]-[LAUNCHD_SYSTEMD_TEND]

- `launchd.rs:119-129`: `&`, `<`, `>` are escaped by hand; `quick-xml` 0.42.0's `partial_escape` also escapes `\r` (`src/escape.rs:128-130`), which `plutil` writes raw, so the hand form stays
- `launchd.rs:174-221`: the property list reader recurses through `children` and `value` with no depth bound, against `CLAUDE.md`'s bound on recursion
- `launchd.rs:182-187`: `loop { break match .. continue }` is a skip loop written as a match
- `systemd.rs:143`: every entry parses its value as both `NonZero<u64>` and `NonZero<u32>` before its key is matched
- `systemd.rs:206-228`: `unquoted` reads systemd's command-line quoting by hand; `shlex` reads POSIX quoting, not systemd's, so the hand form stays
- `tend.rs:79,125`: `Renew` and `LifetimeDiscriminants` are parsed from label text through `serde`'s `StrDeserializer`, where a `FromStr` from `strum` or `derive_more` states the parse
- `tend.rs:94,154`: the previous sweep's instant is computed twice the same way
- `tend.rs:141`: a log belongs to the engine where its name starts with `OWN` or equals `SESSION`, text deciding ownership

### [03.9]-[VARIABLES]

- `variables.rs:87`: `routed.map_or_default(..)` yields 3 empty strings where no home exists, an empty-string default `STANDARD.md` 01 refuses
- `variables.rs:133-166`: `&[server, pooler]` and `&[_, pooler]` give a port its meaning by its position in `catalog::ports(member)`
- `variables.rs:107-179`: every value is `127.0.0.1` and a loopback port, so connection values exist for this computer alone, and `TLS` is always `false` (`variables.rs:176`)
- `variables.rs:56-105`: `connected` is 50 lines resolving queue homes, credentials, and values in one closure
- `variables.rs:182-200`: OpenTelemetry variables of local runs sit in the connection module, with per-base special cases for Node and Python
- `variables.rs:51-52`: an app needing object storage pulls the reverse proxy in by a category check, the same special case as `docker.rs:322`

## [04]-[PEER_DESIGNS]

| [INDEX] | [PEER]                                   | [PEER_SECTION]                  |
| :-----: | :--------------------------------------- | :------------------------------ |
|  [01]   | Compose v5 `internal/planning/plan.go`   | `peers-compute.md` 02 row [08]  |
|  [02]   | Compose v5 `pkg/compose/reconcile.go`    | `peers-compute.md` 02 row [08]  |
|  [03]   | Uncloud `pkg/client/deploy/container.go` | `peers-compute.md` 02 row [03]  |
|  [04]   | Uncloud `strategy.go`                    | `peers-compute.md` 02 row [03]  |
|  [05]   | Pulumi step generator                    | `peers-engine.md` 02.2 row [03] |
|  [06]   | OpenTofu graph builders and walk         | `peers-engine.md` 02.2 row [01] |
|  [07]   | NixOS `switch-to-configuration-ng`       | `peers-compute.md` 01 row [01]  |
|  [08]   | `system-manager` `register.rs`           | `peers-compute.md` 01 row [07]  |
|  [09]   | `pyinfra` two-phase plan over facts      | `peers-compute.md` 01 row [11]  |
|  [10]   | Nomad `plan_apply.go`                    | `peers-compute.md` 02 row [10]  |
|  [11]   | Ryuk                                     | `peers-work.md` row [01]        |

Code each peer design of that table changes:

| [INDEX] | [PEER]                                   | [CHANGES]                                                                 |
| :-----: | :--------------------------------------- | :------------------------------------------------------------------------ |
|  [01]   | Compose v5 `internal/planning/plan.go`   | `docker.rs:177-194`, `plan.rs`, `executor/src/lib.rs`, `share.rs:127`     |
|  [02]   | Compose v5 `pkg/compose/reconcile.go`    | `docker.rs:483-498,536-542`                                               |
|  [03]   | Uncloud `pkg/client/deploy/container.go` | `docker.rs:508-518,654-680`                                               |
|  [04]   | Uncloud `strategy.go`                    | Recreate order of `docker::Change::Recreate` once parts run on machines   |
|  [05]   | Pulumi step generator                    | `plan.rs:23-66`, `supervisor::Act`, `share::{Step, Acl, Action}`, `Guest` |
|  [06]   | OpenTofu graph builders and walk         | `supervisor.rs:332-365`, `docker.rs:480,534`, `executor/src/lib.rs:71-87` |
|  [07]   | NixOS `switch-to-configuration-ng`       | `supervisor.rs:286-398`                                                   |
|  [08]   | `system-manager` `register.rs`           | `machine.rs`, `supervisor.rs:313-329`                                     |
|  [09]   | `pyinfra` two-phase plan over facts      | `machine.rs:25-75`, `access.rs:34-71`                                     |
|  [10]   | Nomad `plan_apply.go`                    | `plan.rs`: a plan carries what it observed, which apply checks            |
|  [11]   | Ryuk                                     | `session.rs`, kept                                                        |

Design taken from each peer of that table:
- Compose v5 `internal/planning/plan.go`: One plan of nodes, each an operation with resource identity, cause, and dependency edges, in topological order
- Compose v5 `pkg/compose/reconcile.go`: Networks and volumes reconciled as objects, recreated through their consumers
- Uncloud `pkg/client/deploy/container.go`: Container change as up to date, update in place, or recreate, mutable resources set aside before comparing
- Uncloud `strategy.go`: Stop-first where a host port or a one-replica volume forbids a second copy, start-first elsewhere
- Pulumi step generator: One step kind set over every resource kind (same, create, update, replace, delete) from one diff
- OpenTofu graph builders and walk: One dependency graph across kinds walked under one parallelism bound
- NixOS `switch-to-configuration-ng`: Unit diff of old and new units into stop, start, restart, reload sets
- `system-manager` `register.rs`: Register of every file and unit written, so removal deletes those exactly
- `pyinfra` two-phase plan over facts: Facts gathered as typed values before operations yield commands
- Nomad `plan_apply.go`: Plan refused when the state it was made against changed
- Ryuk: Already taken: prune after the last close and a wait

## [05]-[GAPS]

What the design sections this crate implements promise and the crate lacks:
- Units: `ARCHITECTURE.md` 02.1 and 06.2 give `planner` units and changes per unit in order, and no unit type exists
- Plan of a named environment against live state: `DESIGN.md` 17.8 reads each placed container's reference at `plan`, and `Plan::Placed` holds no observed state and no change (`plan.rs:81`)
- Parts on machines: `docker::parts` builds development parts of `local` alone (`docker.rs:379-381`)
- Connection values off this computer: `variables::outputs` writes loopback values alone (`variables.rs:108`), where `DESIGN.md` 05.3 holds `TLS` and hosted forms
- Reverse proxy for apps: `DESIGN.md` 15.4's services over every replica, active and passive checks, retries, failover, and entry points are absent
  - `proxy.rs` writes fronts and bucket routers alone
- Machine baseline: store filesystem, `xfsprogs`, tailnet join, `tend` system timer, engine copy, and daemon units of `DESIGN.md` 16.3 are absent from `machine.rs`
- Queue retirement: `DESIGN.md` 06.4 row [04] revokes grants, and `share::Step` has no revoke
- Per-endpoint refusals: `DESIGN.md` 17.1 refuses at planning each container default a guest or a Linux daemon lacks, and no such refusal exists in the crate
- Release order: `DESIGN.md` 15.4's add-new-replica, wait on every proxy, remove-old sequence has no plan form
- Cluster: `DESIGN.md` 16.4 and 16.5 plan K3s and its objects, and no module exists (phase work not yet due)

## [06]-[JUDGMENT]

Crate code is pure and takes what drivers read as values, and its sound leaves match the design rule for rule: the registry read state machine (`docker/registry.rs`), the supervisor's act table (`supervisor.rs:390-398`), the session counts (`session.rs`), expiry and renewal (`docker/deadline.rs`), probes (`docker/probe.rs`), the update-versus-recreate field classification (`docker.rs:654-680`), and the property list and unit writers. Those stay and move under the new model.

Planning core is not a base to rebuild in place. It has no model: eleven change vocabularies, each kind with its own observed type and ordering rule, order by position instead of by dependency, wanted networks and volumes recovered from container bodies, a named environment's plan that observes nothing, and no unit. Each new kind (vendor resources, machines, clusters, routes, releases) would add a twelfth vocabulary, a printer arm, and an executor stage. The core (`plan.rs`, `docker.rs`'s `planned` and `parts`, `share.rs`, `machine.rs`, `proxy.rs`, `variables.rs`, and `error.rs`) is rewritten whole as one model: typed wanted objects with an identity each, an observed form each driver reads, one diff into one step kind set with a cause, and dependency edges a plan prints and `executor` walks, taking Compose v5's plan graph, Uncloud's three-state container change, and Pulumi's step kinds.
