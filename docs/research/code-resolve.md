# [CODE_RESOLVE]

Inventory of `crates/catalog` (with `bases` and the PostgreSQL Dockerfile), `crates/resolver`, `crates/store`, and `crates/executor`, 3,481 lines across 31 files, each read whole on 2026-11-29 with its consumers in `crates/cli`, `crates/drivers`, `crates/planner`, `crates/document`, `tests/src`, `live-tests/tests`, and `xtask`. Every finding carries `path:line`, crate facts were read in `~/.cargo/registry/src` at the version `Cargo.lock` pins, and a judgment no source settles is marked inferred.

## [01]-[FILES]

| [INDEX] | [PATH]                                  | [LINES] | [DOES]                                                                                   | [DESIGN]              | [VERDICT] | [REASON]                                                                                                   |
| :-----: | :-------------------------------------- | :-----: | :--------------------------------------------------------------------------------------- | :-------------------- | :-------- | :--------------------------------------------------------------------------------------------------------- |
|  [01]   | `crates/catalog/Cargo.toml`             |   36    | Manifest: member and base dependencies together                                          | ARCHITECTURE 06.2     | rebuild   | Lockfile readers of four ecosystems ride in the catalog's manifest beside member pins                      |
|  [02]   | `crates/catalog/src/lib.rs`             |   360   | `Member`, `Property`, `Interface`, pins, ports, majors, machine forms                     | 06.1, 06.2, 06.3      | rebuild   | One member's facts sit in five `match` functions, two pins sit outside any member file, hand parsers       |
|  [03]   | `crates/catalog/src/postgres.rs`        |   219   | PostgreSQL request, extensions, pin, server and PgBouncer units                          | 07.2, 07.3, 07.4, 07.7 | keep     | Each setting answers DESIGN line by line; it lacks the memory budget alone                                 |
|  [04]   | `crates/catalog/src/postgres.Dockerfile` |  42    | Image: PGDG packages by exact version, pgschema built from its tag                       | 07.7                  | keep      | Substrate as DESIGN states; the `sed` patch of pgschema is the one fragile line                            |
|  [05]   | `crates/catalog/src/seaweedfs.rs`       |   52    | SeaweedFS pin, flags, secrets, health probe                                              | 09.2                  | keep      | Every flag of DESIGN's table, nothing beyond it                                                            |
|  [06]   | `crates/catalog/src/traefik.rs`         |   35    | Traefik pin, file provider folder, ping probe                                            | 15.4                  | keep      | Matches DESIGN's one-unit form                                                                             |
|  [07]   | `crates/catalog/src/valkey.rs`          |   46    | Valkey pin, cache and key-value settings, ACL file                                       | 08.2                  | rebuild   | `maxmemory` is a fixed size where DESIGN takes 75 percent of a memory budget                                |
|  [08]   | `crates/catalog/src/bases.rs`           |   240   | Base option types, generated Dockerfile text, rebuild hash                               | 23.1, 23.4, 23.6      | rebuild   | Three copies of one option set, a project file typed as a folder, a Dockerfile assembled as text           |
|  [09]   | `crates/catalog/src/bases/closure.rs`   |   160   | `Closure`, `Images`, evaluation key, path helpers, reachability                          | 23.3                  | rebuild   | One struct carries fields each of which one base alone fills                                               |
|  [10]   | `crates/catalog/src/bases/dotnet.rs`    |   189   | `global.json` roll-forward, restore graph, preprocessed imports                          | 23.1, 23.3            | keep      | `rollForward` semantics read right, feature bands included                                                 |
|  [11]   | `crates/catalog/src/bases/node.rs`      |   238   | pnpm lockfile closure, Node image by `engines`, pnpm pin                                 | 23.1, 23.3            | keep      | Follows pnpm's own reading of `devEngines` and `packageManager`; two string comparisons to fix             |
|  [12]   | `crates/catalog/src/bases/python.rs`    |   78    | uv workspace list and `uv export` closure                                                | 23.1, 23.3            | keep      | Runs uv, as DESIGN states, and decodes its answers                                                         |
|  [13]   | `crates/catalog/src/bases/recipe.rs`    |   109   | Per-base install, build, package, and run fragments as Dockerfile text                   | 23.1, 23.4            | rebuild   | Text fragments in `Option<String>` fields, a second quoting rule beside `shlex`                            |
|  [14]   | `crates/catalog/src/bases/rust.rs`      |   76    | Cargo lockfile closure, stubs for members outside it                                     | 23.3                  | keep      | `cargo-util-schemas` decodes both files; one rule repeats `Text`'s                                         |
|  [15]   | `crates/resolver/Cargo.toml`            |   21    | Manifest                                                                                 | ARCHITECTURE 06.4     | rebuild   | `serde_jcs` enters for one constant, `validated` is absent though refusals accumulate everywhere           |
|  [16]   | `crates/resolver/src/lib.rs`            |   85    | `resolved` of `local`, `Resources`, `twice`, `split`                                     | 04.1, 04.3            | rebuild   | `local` resolves on a path of its own beside `placed`                                                      |
|  [17]   | `crates/resolver/src/instances.rs`      |   129   | Instances landed from shares, written instances, forms in order                          | 04.3, 14.1, 14.2      | rebuild   | Form order is right; `serves` takes apps alone and placement defers to refusals                            |
|  [18]   | `crates/resolver/src/keep.rs`           |   95    | `keep` defaults per kept thing and each supervisor's refusals                            | 18.1, 18.3            | keep      | One row table per supervisor, each row a DESIGN refusal                                                    |
|  [19]   | `crates/resolver/src/placement.rs`      |   156   | `placed` of a named environment, routes, proxies, place rows                             | 14.3, 14.4, 15.4      | rebuild   | No derived placement: several machines, a list, or two replicas are refused                                |
|  [20]   | `crates/resolver/src/processes.rs`      |   50    | Process runs spread over machines                                                        | 04.6, 14.4            | rebuild   | Round robin by machine name, with no record, ranking, or capacity                                          |
|  [21]   | `crates/resolver/src/secrets.rs`        |   48    | Secrets a placement reads, each with its first reader                                    | 22.6                  | rebuild   | A `match` per vendor where `providers` states each credential                                              |
|  [22]   | `crates/resolver/src/shares.rs`         |   185   | Shares from `needs`, queue homes, spellings, limits                                      | 06.4, 06.5, 10.2      | rebuild   | Homes are right; one 130-line function with six local types                                                |
|  [23]   | `crates/store/Cargo.toml`               |   42    | Manifest: HTTP, TLS, S3, age, sockets, files                                             | ARCHITECTURE 02.3     | rebuild   | Carries the workspace's HTTP client and socket binding beside the store                                    |
|  [24]   | `crates/store/src/lib.rs`               |   15    | 34 exports, most free functions over `Store`                                             | 22                    | rebuild   | A service type whose operations are free functions                                                         |
|  [25]   | `crates/store/src/error.rs`             |   69    | `StoreError`, `Stored`                                                                   | 22.3, 22.4            | rebuild   | One error over files, buckets, Cloudflare's API, and age                                                   |
|  [26]   | `crates/store/src/exchange.rs`          |   56    | Bounded HTTP request and body read                                                       | 22.3                  | delete    | Seven driver modules use it; no stored thing does but the bucket, so it leaves the store's scope           |
|  [27]   | `crates/store/src/file.rs`              |   58    | File form: record under `File::lock`, staged write, folder sync                          | 22.2                  | keep      | Lock, rename, and both syncs as DESIGN states                                                              |
|  [28]   | `crates/store/src/record.rs`            |   201   | `Record`, secrets drawn, share credentials, loopback ports drawn by binding              | 22.2, 22.5            | rebuild   | Draws are sound; port allocation by socket binds is no storage                                             |
|  [29]   | `crates/store/src/bucket.rs`            |   284   | Units, objects, R2 bootstrap, probe, locks, sealing, listing                             | 22.3, 22.4            | rebuild   | No serial or lineage, unconditional state writes, one recipient, and no engine path holds a lock           |
|  [30]   | `crates/executor/Cargo.toml`            |   20    | Manifest                                                                                 | ARCHITECTURE 06.4     | rebuild   | Follows the crate's verdict                                                                                |
|  [31]   | `crates/executor/src/lib.rs`            |   87    | `Drivers` trait, container stages, daemon stages, engine copy and timer                  | 17.9, 19.4            | rebuild   | 87 lines with one implementor do not justify a crate; an apply over the whole plan would                   |

Counts: keep 10, rebuild 20, delete 1.

## [02]-[FINDINGS]

### [02.1]-[CATALOG]

`crates/catalog/src/lib.rs`:
- `lib.rs:238`, `lib.rs:264`, `lib.rs:282`, `lib.rs:330`, and `lib.rs:216` each `match` over members or categories, so a new member edits five functions of one file, where ARCHITECTURE 06.5 row [03] has it edit its own file and one list; one member value per file (pin, ports, major, forms, secrets, volume) and one list of them removes four of the five
- `lib.rs:88` and `lib.rs:90` hold RustFS's and Zitadel's pins in `lib.rs`, and `lib.rs:244` and `lib.rs:246` their ports inline, against the rule of one file per member
- `lib.rs:340` gives RustFS and Zitadel no form, so `members: [rustfs()]`, the one value `document::Member` holds (`crates/document/src/slots.rs:25`), is refused as unformed at `crates/resolver/src/instances.rs:107`, and every identity request is refused the same way: both members exist as pins with no way to run
- `lib.rs:250` (`digest`) and `lib.rs:298` (`tagged`) parse image references by hand in `const fn`s; `oci-spec` 0.10.0 `Reference::tag` and `Reference::digest` (`src/distribution/reference.rs:196`, `:201`) state both, and `xtask/src/bump.rs:9` and `tests/src/catalog.rs:144` already use it, the second as the oracle that the hand parser matches
- `lib.rs:313` makes `tagged` return zeros in silence for a tag with no digits, which `major` at `lib.rs:289` then unwraps at compile time; the bump could write the version and digest as typed fields of each pin, so no parser runs (inferred design)
- `lib.rs:96` holds `instance: (Category, Member)`, a tuple whose first half is the category that serves this one (relational for queue, stream, and mail) and second half the default member; two named fields say what `interface(category).instance.0` at `crates/resolver/src/instances.rs:50` and `:96` means
- `lib.rs:127` declares `Machine<U = Unit>`, a parameter no consumer sets (no `Machine<` outside the crate)
- `lib.rs:131` names a member's container `Unit`, the word `crates/store/src/bucket.rs:35` uses for a unit of state and locks and ARCHITECTURE 02.1 for what one plan changes; `Machine` at `lib.rs:127` is the machine form's container list, beside `Machine` the host; both are coined uses
- `lib.rs:146` stores `secrets` and `volume` of a form beside a `built` function whose units state the same volume (`postgres.rs:203` and `postgres.rs:97` read one constant twice), two sources of one fact
- `lib.rs:12` derives both `derive_more::Display` and `strum::IntoStaticStr` for one word of a fieldless enum, where STANDARD's ledger gives fieldless words to `derive_more` alone
- `lib.rs:59` names OAuth's client types `Widening`, a coined word, while its own `expect` reason cites RFC 6749 section 2.1, whose term is client type
- `lib.rs:75` and `lib.rs:81` name enums `Use` and `Reach`, verbs as type names
- `lib.rs:321` builds a `Name` from text at every call and `expect`s it

`crates/catalog/src/postgres.rs`:
- `postgres.rs:171` takes no memory budget, so DESIGN 07.2's `max_connections` of `LEAST(budget / 9531392, 5000)` and the memory settings exist nowhere in the workspace (`rg max_connections crates` finds the worker's pool alone)
- `postgres.rs:101` holds one major's image, where DESIGN 07.1 row [11] keeps the old major's image in the catalog for `pg_upgrade`
- `postgres.rs:152` holds hazard kinds as `Vec<String>` passed to pgschema; a closed set of the tool's hazard words would decode them (inferred)
- `postgres.rs:182` and `valkey.rs:42` write uid and gid `999` as literals twice

`crates/catalog/src/postgres.Dockerfile`:
- `postgres.Dockerfile:10` patches pgschema's Go source by `sed` to accept 19, guarded by the `grep` at line 11; `docs/research/peers-stores.md` section 02 records that pgschema `main` still refuses 19, so the patch stands until a release carries it

`crates/catalog/src/valkey.rs`:
- `valkey.rs:22` and `valkey.rs:26` fix `maxmemory` at `512mb` and `1gb`, where DESIGN 08.2 states 75 percent of each server's memory budget and the container's limit at that budget

`crates/catalog/src/bases.rs`:
- `bases.rs:49`, `bases.rs:73`, and `bases.rs:97` repeat `build`, `cache`, and `env` with the same annotations and descriptions three times (`:53`–`:66`, `:77`–`:90`, `:104`–`:117`); one source type with the base's own field beside them removes two copies
- `bases.rs:76` types a .NET project file as `Folder`, and `bases.rs:148` recovers its folder by `parent()` under an `expect`
- `bases.rs:134` passes the resources file as an unnamed `(&str, &str)` tuple
- `bases.rs:161` assembles the Dockerfile as text by `format!` and `join`, the form `docs/research/peers-compute.md` section 05 replaces with a typed plan of steps, layers, and caches written as LLB (Railpack `core/plan/`, `buildkit/build_llb/`), which `bollard-buildkit-proto` and `prost` of the ledger already carry
- `bases.rs:162` and `bases.rs:23` hold base pins as function-local and module constants, `node.rs:112`, `dotnet.rs:78`, `python.rs:48`, and `rust.rs:16` the same; the bump finds any literal, so placement varies with no rule
- `bases.rs:223` and `closure.rs:113` each build `json!`, encode RFC 8785, hash, and hex, as `crates/planner/src/docker.rs:368` and `:474` do: four copies of one digest the STANDARD 02 rule names

`crates/catalog/src/bases/recipe.rs`:
- `recipe.rs:11` holds a recipe as nine `Option<String>` Dockerfile fragments, so no consumer can read a step but as text
- `recipe.rs:68` escapes `\`, `"`, and `$` by hand for an `ENV` value beside `shlex` quoting at `recipe.rs:30`, a second quoting rule
- `recipe.rs:34` formats cache mounts as `bases.rs:193`–`:194` and `:216` do, twice

`crates/catalog/src/bases/closure.rs`:
- `closure.rs:26` gives every base `stubs` (filled by `rust.rs:71` alone), `installed` (false only from `python.rs:74`), and `closure.rs:40` `manager` (set by `node.rs:230` alone), so most closures carry fields no base of theirs can fill
- `closure.rs:27`–`:31` hold paths as `String`, and `closure.rs:120`–`:134` turn each through `display().to_string()` to join it again
- `closure.rs:151` pushes a node already queued but not yet popped a second time; the set hides it, the work repeats

`crates/catalog/src/bases/node.rs`:
- `node.rs:214` and `node.rs:221` decide behavior by comparing a package manager's name with `"pnpm"`, where a decoded enum with an `other` case states it
- `node.rs:134` parses pnpm's dependency specs by finding `@`, `(`, and `:` in text; it follows the lockfile's form, and a typed decode of the spec would hold the cases by name (inferred)

`crates/catalog/src/bases/rust.rs`:
- `rust.rs:42` refuses a NUL in a target name by hand as `Rule::Text`, the rule `Text` of `types` decodes elsewhere, since `TomlManifest` is foreign

### [02.2]-[RESOLVER]

`crates/resolver/src/lib.rs` and `crates/resolver/src/placement.rs`:
- `lib.rs:30` (`resolved`, for `local`) and `placement.rs:34` (`placed`, for a named environment) each run `twice`, `requested`, landing, `kept`, and derive the reverse proxy (`lib.rs:46`–`:48` against `placement.rs:64`–`:75`), returning two types (`Instance<Member>` and `Instance<Placed>`); DESIGN 04.1 makes `local` an environment whose one implied machine is this computer, so one path with this computer as its machine is the model, and the port collision check at `lib.rs:40` holds for `local` alone
- `lib.rs:36` refuses an unformed member as `instances.rs:107` does, twice
- `lib.rs:62` (`split`) hand-rolls the accumulation STANDARD's ledger row [11] gives to `validated`, which `crates/drivers` uses and the resolver's manifest lacks; `itertools` 0.15.0 `partition_map` (`src/lib.rs:3980`) states the split alone
- `Refusal::Unhonored { subject, field, by, within }` is built by hand at `lib.rs:38`, `lib.rs:54`, `instances.rs:56`, `instances.rs:93`, `instances.rs:125`, `keep.rs:55`, `placement.rs:91`, `placement.rs:96`, `processes.rs:37`, and `shares.rs:181`
- `placement.rs:124`–`:125` refuse a thing with no `place` row in an environment of several machines (`By::Several`), and `placement.rs:138`–`:140` a row naming two machines (`By::Choice`) or two replicas (`By::Copies`); DESIGN 14.4 places each by allocatable memory, CPUs, GPUs, and disk, sticky by a record, so placement today is one machine or a refusal, special cases where DESIGN has a model
- `placement.rs:109`, `:119`, and `:133` repeat the type `(Option<&NEVec<Id<{ Kind::Machine }>>>, Option<NonZero<u16>>)`, a place row without its name
- `placement.rs:35`–`:42` nest a function, a closure (`hosted`), a closure (`address`), and a `match`, four levels
- `placement.rs:148`–`:156` map `document::Member`, an enum of one variant, onto `catalog::Member`, two enums for one concept, and `instances.rs:46`–`:47` spell `zirbana_document::Member` and `zirbana_document::Instance` in full beside `catalog::Member` and the resolver's own `Instance`

`crates/resolver/src/instances.rs`:
- `instances.rs:99`–`:104` follow DESIGN 04.3's order (row's form, environment's `forms`, backend's `forms`, member), the one place the resolver's form choice is a model
- `instances.rs:57`–`:62` match `serves` against apps alone, and `Serve` (`crates/document/src/environment.rs:211`) holds a queue, refused at `instances.rs:54`, and an app, so a second instance cannot serve a named bucket or cache as DESIGN 14.2 states
- `instances.rs:28` carries `move` from the document to the output with no logic reading it

`crates/resolver/src/processes.rs`:
- `processes.rs:40`–`:46` spread replicas round robin by machine name, with no record of where they run, no count of things per machine, and no capacity, against DESIGN 14.4's stay, fewest of that process, fewest things, then first by name
- `processes.rs:15` names a type `Run`, a verb

`crates/resolver/src/keep.rs`:
- `keep.rs:36`–`:40` hold each supervisor's refusals as one row list, and each row is a DESIGN 18.3 refusal
- `keep.rs:14` reads `serde_jcs::MAX_SAFE_INTEGER` for one bound, the resolver's one use of `serde_jcs` (`Cargo.toml:14`); the bound belongs to the duration's own decode (inferred)

`crates/resolver/src/secrets.rs`:
- `secrets.rs:15`, `:27`–`:30`, and `:33`–`:36` match per vendor (`Capacity::Digitalocean`, `Bucket::Backblaze`, `Bucket::Cloudflare`, `Zone::Cloudflare`), where `zirbana_providers::credential` at `secrets.rs:38` already states a form's; each vendor value stating its own credential removes the matches

`crates/resolver/src/shares.rs`:
- `shares.rs:53`–`:185` is one 130-line function with six local types (`Homing`, `Held`, `Entry`, `Sender`, `Homed`, `Walked`), coined names for one walk; its homes follow DESIGN 10.2 row for row
- `shares.rs:15` names the count of client copies `replicas`, which `lib.rs:33` fills with a process count and `placement.rs:83`–`:87` with a sum of copies, two weights under one name

### [02.3]-[STORE]

`crates/store/src/exchange.rs` and `crates/store/src/file.rs`:
- `exchange.rs:31` and `exchange.rs:39` are the workspace's HTTP client and bounded read, used by `crates/drivers/src/registry.rs:18`, `machine.rs:9`, `secrets.rs:9`, `fetch.rs:24`, `share/seaweedfs.rs:26`, `docker/guest.rs:17`, and `docker/access.rs:11`; ARCHITECTURE 02.2 states it, and it is a transport concern the store holds for want of a lower I/O crate
- `file.rs:17` (`written`) is the atomic writer of `crates/drivers/src/git.rs:46`, `supervisor.rs:37`, `fetch.rs:24`, `docker/context.rs:21`, and `docker/sweep.rs:22`, none of which stores state
- `file.rs:30`–`:51` hold the file form as DESIGN 22.2 states: `File::lock`, a staged file at mode 0600, `sync_all`, rename, and the folder synced

`crates/store/src/record.rs`:
- `record.rs:146`–`:201` draw loopback ports by binding IPv4 and IPv6 sockets through `rustix`, port allocation in the store, returning `io::Result` where every other operation returns `StoreError`
- `record.rs:97`–`:144` draw secrets and share credentials by `Generated` word, refusing a lacked secret where its volume exists, as DESIGN 22.5 states
- `record.rs:38` keys shares by spelling text

`crates/store/src/bucket.rs`:
- `bucket.rs:256`–`:263` write a sealed object with no condition, so a run whose lock was taken over overwrites a newer state; OpenTofu keeps lineage and serial per state (`docs/research/peers-engine.md` section 02.3) and Pulumi journals each step (section 02.4), and the store keeps neither
- `bucket.rs:257` seals to one recipient, the root key, where DESIGN 22.6 seals secret store records to each operator's key and CI's own, and age takes several recipients
- `bucket.rs:229`–`:240` retry a refused claim with no bound while the read keeps answering 404
- `bucket.rs:248` returns `Result<Option<Result<Holder, StoreError>>, StoreError>`
- `bucket.rs:103` names history objects by the second, so two writes of one unit in one second take one key, unconditionally
- `bucket.rs:112`–`:160` call Cloudflare's accounts and token verification API inside the store, and `error.rs:43`–`:52` hold five Cloudflare variants of `StoreError`
- `bucket.rs:110`, `:222`, `:229`, `:242`, `:248`, `:256`, `:265`, and `:270` are free functions over `&Store`, its `[SERVICES]` type, where methods of `Store` are one surface
- Only `checked` (`crates/cli/src/commands/plan.rs:120`), `r2`, and `unlocked` (`crates/cli/src/commands/unlock.rs:3`) have an engine caller; `locked`, `released`, `sealed`, `opened`, `listed`, and `reached` are read by `live-tests/tests/store_locks_a_unit.rs:26` alone, so no engine command takes a lock, writes a state, or reads a credential object

`crates/store/src/error.rs`:
- `error.rs:26`–`:65` hold 19 variants over files, buckets, Cloudflare, listing, age, and I/O in one error

### [02.4]-[EXECUTOR]

`crates/executor/src/lib.rs`:
- `lib.rs:14`–`:22` declare `Drivers` with one implementor, `crates/cli/src/commands/apply.rs:31`; three methods take `&self` and `contained` takes `&Self::Docker`, with two error types
- `lib.rs:26` (`applied`) takes a closure in place of the trait, and `crates/cli/src/commands/up.rs:82` calls it so, two calling forms of one stage
- `lib.rs:71`–`:87` carry the engine's copy, the timer, containers, and daemons; share steps run outside it (`crates/cli/src/commands/up.rs:193`, `crates/drivers/src/share.rs:108`), and vendor and machine changes have no stage, so the executor is not the apply path ARCHITECTURE 02.1 row [05] names
- `lib.rs:29`–`:39` drop `Change::Unchanged`, a no-op the planner hands to execution
- `lib.rs:56`–`:61` run each daemon change of a stage in turn, collecting every failure as DESIGN 19.4 states
- `lib.rs:65` names a function `guested`, a coined word
- Nothing journals a step or records an unfinished generation, which DESIGN 22.4 requires for a resume

### [02.5]-[NAMES_AND_TESTS]

- Functions across the scope take past participles as names (`resolved`, `placed`, `landed`, `kept`, `requested`, `drawn`, `shared`, `ported`, `written`, `updated`, `checked`, `locked`, `released`, `sealed`, `opened`, `listed`, `applied`, `carried`), the forced convention the naming rule refuses, where a verb states what each does
- Types take past participles too (`Built` at `crates/catalog/src/lib.rs:111`, `Placed` at `crates/resolver/src/instances.rs:24`, `Pinned` at `closure.rs:16`), and `Kept` at `crates/store/src/bucket.rs:62` names the kind of a stored object with a broad word
- `tests/src/bucket.rs:27`–`:39` restate `object`'s format strings, and `tests/src/bucket.rs:51`–`:57` assert substrings of an error's text
- `tests/src/catalog.rs:151`–`:162` restate the PostgreSQL pin's repository literals; `tests/src/catalog.rs:136`–`:148` is a real oracle, checking the hand parser against `oci-spec`

## [03]-[PEER_DESIGNS]

| [INDEX] | [PEER_DESIGN]                                                                                 | [SOURCE]                                                     | [CHANGES]                                                                  |
| :-----: | :-------------------------------------------------------------------------------------------- | :----------------------------------------------------------- | :------------------------------------------------------------------------- |
|  [01]   | Plan of steps, layers, and caches as the middle form, written as LLB, never Dockerfile text   | `peers-compute.md` 05, Railpack `core/plan/`, `buildkit/build_llb/` | `bases.rs`, `bases/recipe.rs`, and the solve driver                    |
|  [02]   | Dependencies in a layer of their own from a recipe of manifests                               | `peers-compute.md` 05, cargo-chef `src/skeleton/`            | `bases/rust.rs` stubs, which already take this form                        |
|  [03]   | Placement as feasibility then ranking, resources filtered, then tasks ordered                 | `peers-engine.md` 04.3, Nomad `scheduler`; `peers-compute.md` 02, Swarm and Uncloud `pkg/client/deploy/scheduler/` | `placement.rs`, `processes.rs`, and the placement record              |
|  [04]   | Plan applier refusing a plan made against stale state                                         | `peers-compute.md` 02, Nomad `nomad/plan_apply.go`           | `executor/src/lib.rs`, `store/src/bucket.rs`                               |
|  [05]   | Request apart from the recipe that makes it per environment, in one parameter order           | `peers-engine.md` 04.3, Radius `pkg/recipes`, Score `internal/provisioners` | `instances.rs` form order, and one path for `local`                 |
|  [06]   | One resource value with annotations, references resolved at apply into connection values      | `peers-engine.md` 04.3, Aspire `src/Aspire.Hosting/ApplicationModel`; `peers-stores.md` 01 row [40] | `catalog/src/lib.rs` member values and `Property` outputs     |
|  [07]   | Declarative databases and roles with `CONNECT` revoked from `PUBLIC`; an image catalog per major | `peers-stores.md` 01.1, CloudNativePG `databaserole_controller.go`, image catalogs | `postgres.rs` pin per major, `shares.rs` database shares       |
|  [08]   | Extension levels install, preload, create, and availability per major as data                 | `peers-stores.md` 01.1, Pigsty `roles/pgsql/`, `pgsty/pgext` `db/extension.csv` | `postgres.rs` `Extension` enum, checked against the data           |
|  [09]   | Major upgrade as a one-off job over the same volume, and a lock refusing a start after an interrupted one | `peers-stores.md` 01.1, CloudNativePG `pkg/reconciler/majorupgrade/`, pgautoupgrade `docker-entrypoint.sh` | `postgres.rs` upgrade form, absent today              |
|  [10]   | Lineage and serial per state, S3 conditional lockfile                                         | `peers-engine.md` 02.3, OpenTofu `internal/states`, `internal/backend/remote-state/s3/client.go` | `bucket.rs` state objects written under `If-Match`            |
|  [11]   | Journal entries per step in place of a whole snapshot                                         | `peers-engine.md` 02.4, Pulumi `pkg/resource/deploy/snapshot.go`, `step_executor.go` | `bucket.rs` per-unit journal, `executor/src/lib.rs` steps     |
|  [12]   | State encryption with key providers and a fallback for rotation                               | `peers-engine.md` 02.4, OpenTofu `internal/encryption`       | `bucket.rs` sealing to every recipient, rotation of the root key           |
|  [13]   | Conditional put as a typed mode per vendor                                                    | `peers-stores.md` 04.1, `object_store` conditional puts      | `bucket.rs` `claimed`, B2's 501 as a mode                                  |
|  [14]   | Pure reconcile into a plan, then an executor over it                                          | `peers-compute.md` 02, Compose v5 `pkg/compose/reconcile.go`, `executor.go` | `executor/src/lib.rs` over every change kind of one plan          |
|  [15]   | Forkless RDB save for a kept server                                                           | `peers-stores.md` 03.1, Valkey 9.2 `src/rdb.c`               | `valkey.rs` key-value settings                                             |

## [04]-[GAPS]

What the scope's DESIGN sections promise and no file holds:
- Derived placement of DESIGN 14.4: capacity per machine, stateful instances kept on their volume's machine, replica ranking, and the placement record read back, each replaced by a refusal (`placement.rs:124`, `:138`)
- Memory budget of DESIGN 07.2, 08.2, and 14.4: `max_connections`, PostgreSQL's memory settings, and Valkey's `maxmemory` from the budget placement records
- Form levels [07] to [11] of DESIGN 06.2 beyond the machine form: cluster forms, vendor forms as catalog data, backup and restore, upgrade, and each member's `scheduling` values
- Forms of RustFS and Zitadel, the one member `document::Member` names and the identity default (`lib.rs:340`)
- `serves` of a named request, DESIGN 14.2 (`instances.rs:57`)
- Old major's image kept for `pg_upgrade`, DESIGN 07.1 row [11]
- Stored things of DESIGN 22.1 rows [01], [03], [05], and [06]: unit state, history records, certificates, and host keys have no record type, only object paths
- Lineage and serial, the `account` lock held across dependent units, an unfinished generation resumed, and a CI lock's takeover, DESIGN 22.1 and 22.4
- Secret store records sealed to each operator and to CI, DESIGN 22.6
- Apply stages of share steps, vendor resources, and machines under one executor, DESIGN 17.9 and ARCHITECTURE 02.1

## [05]-[JUDGMENT]

The scope is three bases of uneven soundness:
- Catalog member files (`postgres.rs`, `seaweedfs.rs`, `traefik.rs`, the Dockerfile), the closure readers (`node.rs`, `dotnet.rs`, `python.rs`, `rust.rs`), `keep.rs`, and the store's file form encode DESIGN fact by fact and rebuild in place: their changes are a budget parameter, two string comparisons, typed paths, and names
- Resolver placement, the store's bucket form, and the executor are rewritten whole: the resolver resolves `local` and an environment on two paths and refuses every placement DESIGN 14.4 decides, the bucket form has no state model (no serial, no journal, no conditional write of state) and no engine command uses its locks, and the executor runs two of the plan's change kinds through a trait with one implementor
- `catalog/src/lib.rs` and `bases.rs` with `recipe.rs` are rewritten around one member value per file and a typed build plan, since the five member `match` functions and the Dockerfile text are the form, not a detail of it

Inferred on the crate question: the executor's 87 lines do not justify a crate as they stand, and folding them into `planner` would lose nothing; rebuilt as the one apply over every unit's changes, with a journal per step and a stale-plan check against the store's serial, it earns the boundary ARCHITECTURE 06.4 draws. The store's HTTP client, atomic writer, and port drawing leave its scope with the transport rebuild.
