# [AUDIT]

Faults two outside readers reported in code the rebuild has not reached, each checked against the code by a third reader. Each line names its file and line when read, the fault with the input that triggers it, its fix, and the read or run that showed it. Claims the check refuted, work a later slice owes, and faults `docs/PLAN.md` already lists are left out.

## [02]-[PACKAGES]

Faults in the hand-written files of `packages`:

### [02.1]-[KERNEL_TS]

`packages/javascript/zirbana/src/kernel.ts`:
- packages/javascript/zirbana/src/kernel.ts:24 — `keyed` matches by `===`, which compares primitives by value, so the word `secret()` returns (generated `secret` returns the literal `"secret"`) loses identity: with two `secret()` settings, an env reading one of them prints `"secret"`, and with one declared secret, every inline `secret()` in an env prints that setting's key; at run time with no type checker, a text equal to a settings key also passes as that reference (DESIGN 03.3 says each step refuses at the writer's call a value no builder returned); fix: have the generated `secret` return a fresh carrier per call that prints as `"secret"` (an object whose `toJSON` returns the word), and have `named` match objects alone so a text stays as passed; checked: probe of `app('x', node('.', {env: {X: s.a}}), {settings: {a: secret(), b: secret()}})` printed `{"X":"secret"}`, the inline case printed `{"X":"only"}`, and the text `'v'` printed as key `v`.
- packages/javascript/zirbana/src/kernel.ts:68 — `among` returns any value no kind, row, or word matched, so `place('container:x')` prints `{"thing":"container:x"}` with no builder behind it, and `place({entry: [...]})` prints the plain row, against DESIGN 03.3's "each step refuses at the writer's call a value no builder of its kind returned"; fix: have the generator pass `among` the union's plain members (`Form` words, tagged records such as `{queue}` of `serves`), and have `among` throw `refused` for any other value; checked: probe of the generated `place` printed both values unrefused.
- packages/javascript/zirbana/src/kernel.ts:77 — `some` destructures `[first, ...rest]`, so an empty list passed at run time becomes `[each(undefined)]`: `environment('e', {apps: []})` throws "was given undefined", and `instance(postgres, 'p', {serves: []})` prints `"serves":[null]`, where DESIGN 03.3 says the engine refuses an empty list at its field's path; fix: `return items.map(each)` with the tuple type kept on the signature; checked: probe printed both results.
- packages/javascript/zirbana/src/kernel.ts:19 — `attach` spreads each row, so a `null`, number, or boolean process row becomes `{}`, a valid process that runs its base's entry, and a text row becomes `{"0":…}`; fix: have `attach` throw `refused(builder, 'processes', 'a process row', row)` for a non-object row before spreading; checked: probe of `app('x', node('.'), {processes: {web: null}})` printed `{"web":{}}`.
- packages/javascript/zirbana/src/kernel.ts:30 — a wildcard step reads an array as an object, so `needs: [postgres()]` passed at run time becomes the map `{"0": …}` instead of reaching the document as a list the engine refuses, where Python's `at` leaves a non-`Mapping` as it is (_kernel.py:58); fix: return `held` for `Array.isArray(held)` in the guard at kernel.ts:29; checked: `Object.fromEntries(Object.entries(["x","y"]))` printed `{"0":"x","1":"y"}`.
- packages/javascript/zirbana/src/kernel.ts:24 — `named` filters every entry of `keys` for each leaf it resolves, a linear search per value that CLAUDE.md ("looks keyed data up by key, never a repeated pass or linear search") refuses; fix: build one `Map` from each value to its keys once per `keyed` call (`Map.groupBy(Object.entries(keys ?? {}), ([, kept]) => kept)`) and read it per leaf; checked: read of kernel.ts:22-34.
- packages/javascript/zirbana/src/kernel.ts:39 — `refused` calls `JSON.stringify`, which throws its own `TypeError` for a BigInt or a cyclic value, so the builder's message naming builder and field is lost; fix: describe the value with `inspect` from `node:util`, which also names a function, in place of the `typeof value === 'function'` branch; checked: probe of `thing(10n, …)` threw "Do not know how to serialize a BigInt".
- packages/javascript/zirbana/src/kernel.ts:3 — `export const { version } = manifest` makes the emitted `dist/kernel.d.ts` declare `export declare const { version }: { name: string; version: string; description: string; … }`, publishing the whole manifest's type; fix: `export const version: string = manifest.version`; checked: read of dist/kernel.d.ts:1-5.
- packages/javascript/zirbana/src/kernel.ts:1 — the file has no section divider and mixes `[CONSTANTS]` (`reference`, `called`), `[TYPES]` (`Kind` at :36), and `[OPERATIONS]`, against CLAUDE.md [05]; fix: `[TYPES]`, `[CONSTANTS]`, and `[OPERATIONS]` dividers, with `Kind` moved under `[TYPES]`; checked: read of the whole file.

### [02.2]-[TEST_TS]

`packages/javascript/zirbana/src/test.ts`:
- packages/javascript/zirbana/src/test.ts:65 — `attached` keeps its promise after the attach child exits, so every later `fixture` or `release` writes to a destroyed stdin, which raises no event (the write callback alone gets `ERR_STREAM_DESTROYED`), and waits on an entry no handler settles, so the test hangs until its timeout; fix: set `attached = undefined` in the `exit` handler so the next call starts a new child; checked: probe writing to a child's stdin after `exit` showed `destroyed true`, no `error` event, and the callback error alone.
- packages/javascript/zirbana/src/test.ts:71 — `child.unref()` and `stdin.unref()` run at spawn, so when `session attach` exits before its hold line, the loop ends before `exit` fires: the rejection naming its status is never seen, and a top-level `await fixture(...)` ends with Node's status 13 ("unsettled top-level await"); fix: call both `unref`s in the first-line branch, once the hold arrives; checked: probe of the same spawn pattern on `sh -c 'exit 3'` ended with 13 in all 15 runs, and with the `unref`s moved there it printed "rejected: ended 3".
- packages/javascript/zirbana/src/test.ts:85 — `relational` reads a missing value as `''`, a port as `Number` (so `''` gives 0 and a malformed value gives `NaN`), and TLS as `=== 'true'`, so a wrong engine answer becomes a plausible record; fix: decode `values` with the readers codegen already writes for app files (port 1 to 65535, `true` or `false`, refusing a missing key), as tests/fixtures/portfolio/resources.ts:93-110 does; checked: read of test.ts:84-97 against session.rs:327, which answers a property-to-text map.
- packages/javascript/zirbana/src/test.ts:8 — `RelationalDatabase` is a hand-written copy of the record codegen writes for each app file (tests/fixtures/portfolio/resources.ts:50-60, its property names taken from the catalog), so the two drift apart; fix: have codegen write each category's record and reader into the declaring package's generated module, and have `Fixed` map each request to that record; checked: read of both files.
- packages/javascript/zirbana/src/test.ts:78 — `asked` registers the waiting entry and refs stdout before `JSON.stringify` runs, so a request that cannot be serialized (a BigInt at run time) leaves an entry that holds stdout ref'd and the process alive forever; fix: build the line first, then register, ref, and write; checked: read of test.ts:75-82.
- packages/javascript/zirbana/src/test.ts:8 — the file has no section divider over `[TYPES]` (the interfaces, `Fixed`), `[SERVICES]` (`attached`, `attach`, `asked`), and `[OPERATIONS]`; fix: those dividers in table order; checked: read of the whole file.

### [02.3]-[PLATFORM_TS]

`packages/javascript/zirbana/src/platform.ts`:
- packages/javascript/zirbana/src/platform.ts:9 — the bare `catch` turns every resolution failure (`ERR_PACKAGE_PATH_NOT_EXPORTED`, a malformed `package.json`) into `undefined`, which engine.ts:7 and test.ts:43 report as "not installed"; fix: return `undefined` only for an error whose `code` is `MODULE_NOT_FOUND`, and rethrow every other (`module.findPackageJSON` throws `ERR_MODULE_NOT_FOUND` for a missing package too, so it removes nothing); checked: read, and a probe of `findPackageJSON` on a missing package.
- packages/javascript/zirbana/src/platform.ts:4 — the file has no `[CONSTANTS]` or `[OPERATIONS]` divider; fix: add both; checked: read.

### [02.4]-[ENGINE_TS]

`packages/javascript/zirbana/src/engine.ts`:
- packages/javascript/zirbana/src/engine.ts:10 — `spawnSync` leaves the engine a separate child, so a SIGTERM sent to the launcher alone (by npx's forwarding, a supervisor, or a CI cancel) kills Node by default and orphans a running `zirbana up` with the terminal still inherited; fix: `process.execve(binary, [binary, ...process.argv.slice(2)])`, which replaces the launcher with the engine so every signal and the exit status are the engine's own; checked: probe of the same `spawnSync` pattern showed `sleep` reparented to pid 1 after `kill -TERM` of the launcher, and `process.execve` on Node 26.13.1 replaced the process and returned the child's status 7.
- packages/javascript/zirbana/src/engine.ts:5 — the entry point's statements sit under no `[COMPOSITION]` divider; fix: add it; checked: read.

### [02.5]-[DEFINITION_TS]

`packages/javascript/zirbana/src/definition.ts`:
- packages/javascript/zirbana/src/definition.ts:33 — `JSON.stringify` prints `NaN` and `±Infinity` as `null`, and the engine reads `null` in an `Option` field as absent (serde_json-1.0.154 de.rs:1677-1681 `visit_none`; `Process.cpus` and `port` are plain `Option` at crates/document/src/app.rs:372-376), so `cpus: NaN` silently becomes "no limit", where the Python runner refuses with `allow_nan=False`; fix: give both `JSON.stringify` calls a replacer that throws a `TypeError` naming the key for a non-finite number, which the existing `catch` reports; checked: `JSON.stringify({a: NaN, b: Infinity})` printed `{"a":null,"b":null}`.
- packages/javascript/zirbana/src/definition.ts:16 — `placed` accepts a frame at line `0`, and `emit` then drops the whole `written.json` map; this is recorded in docs/PLAN.md 03.14; fix: the `find` accepts a line above `0` only; checked: read.
- packages/javascript/zirbana/src/definition.ts:6 — the file has no `[CONSTANTS]` (`own`), `[OPERATIONS]` (`placed`, `failed`), or `[COMPOSITION]` divider; fix: add those three; checked: read.

### [02.6]-[ZIRBANA_TSCONFIG_JSON]

`packages/javascript/zirbana/tsconfig.json`:
- packages/javascript/zirbana/tsconfig.json:16 — the package's own sources are checked without `noUncheckedIndexedAccess` and `noUnusedLocals`, which tests/fixtures/tsconfig.json:10-11 applies to consumer definitions; fix: add both options; checked: read of both files.

### [02.7]-[ZIRBANA_PACKAGE_JSON]

`packages/javascript/zirbana/package.json`:
- packages/javascript/zirbana/package.json:6 — the manifest states no `engines`, where BRIEF 09 and ARCHITECTURE 07 say a manifest states the runtime its package is built for (Node 26); the `engines` exemption at ARCHITECTURE 04.3 covers `@zirbana/worker` alone; fix: `"engines": { "node": ">=26" }`; checked: read of package.json and docs/ARCHITECTURE.md:352 and 634.

### [02.8]-[TESTS_TEST_FIXTURES_PY]

`packages/python/zirbana/tests/test_fixtures.py`:
- packages/python/zirbana/tests/test_fixtures.py:23 — `_defined` reads `document.json` and `written.json` before anything checks the status, so a failing runner raises `FileNotFoundError` and its stderr never shows; fix: `assert run.returncode == 0, run.stderr` before the reads; checked: read.
- packages/python/zirbana/tests/test_fixtures.py:166 — each refused case passes on any error on line 2 whose rule is not `unresolved-*`, so an unrelated diagnostic (for example a different `invalid-argument-type`) satisfies it; fix: have each `REFUSED` entry state the rule ty names for it, and compare the set of `(line, rule)` pairs; checked: read of :140-167.
- packages/python/zirbana/tests/test_fixtures.py:164 — the refusal test parses ty's concise text by splitting on `:`, where ty writes structured output; fix: `--output-format gitlab`, then read `location.path`, `location.positions.begin.line`, and `check_name` with `json.loads`; checked: `ty check --output-format gitlab` on a probe file printed those fields.
- packages/python/zirbana/tests/test_fixtures.py:12 — the module has no section divider, and the constant `REFUSED` sits at :140 between test functions, where CLAUDE.md [05] puts constants under `[CONSTANTS]` ahead of operations; fix: `[CONSTANTS]` holding `ROOT` through `REFUSED`, then `[OPERATIONS]` for the helpers and tests; checked: read.

### [02.9]-[ZIRBANA_PYPROJECT_TOML]

`packages/python/zirbana/pyproject.toml`:
- packages/python/zirbana/pyproject.toml:1 — no table has a divider, where CLAUDE.md [05] names configuration sections by their tool, as Cargo.toml:1-36 and deny.toml do; fix: `[BUILD]`, `[PROJECT]`, `[MATURIN]`, `[UV]`, `[PYTEST]`, and `[RUFF]` dividers; checked: rg for dividers across the repository's TOML files.

### [02.10]-[ZIRBANA_KERNEL_PY]

`packages/python/zirbana/python/zirbana/_kernel.py`:
- packages/python/zirbana/python/zirbana/_kernel.py:48 — `named` matches by `is`, and the generated `secret()` returns the interned literal `"secret"` (_generated/__init__.py:971-973), so two `secret()` settings make an env print `"secret"`, and one declared secret captures every inline `secret()`; a text equal to a key also passes as that reference; fix: have the generated `secret` return a fresh `str` subclass instance per call, so `is` holds per call and `json` still prints `"secret"`, and have `named` match records alone; checked: probe printed `{'env': {'X': 'secret'}}`, `{'env': {'X': 'only'}}`, and `{'env': {'X': 'a'}}`.
- packages/python/zirbana/python/zirbana/_kernel.py:139 — `among` returns any value it did not match, so `place({"entry": ["x"]})` accepts a row no `app` returned and `among("container:x", …)` accepts identity text, where DESIGN 03.3 says a row no `app` returned is refused at run time in Python; fix: as in kernel.ts, the generator passes the union's plain members and `among` raises `_refused` for anything else, a `Mapping` that is not a `Row` included; checked: probe of the generated `place` accepted the plain dict.
- packages/python/zirbana/python/zirbana/_kernel.py:21 — `Row` copies a `_Written` record into a plain `dict` subclass with no `site`, so a refusal names no line of a process row; this is recorded in docs/PLAN.md 03.14; fix: `Row` keeps the row's `site`; checked: probe showed `hasattr(Row(w, "ref"), "site")` is `False`.
- packages/python/zirbana/python/zirbana/_kernel.py:33 — the site is the first frame outside the package whatever its file, so a builder called from `exec` of a string or from `python -c` records `('<string>', n)` in `written.json`, where the contract is a file of the writer's source and the TypeScript kernel skips frames naming no path (DESIGN 03.4); fix: take the first frame whose `co_filename` is an absolute path, `next(…, None)` when there is none, and have `placed` skip a record with no site; checked: probe printed `('<string>', 2)` for an exec'd builder.
- packages/python/zirbana/python/zirbana/_kernel.py:86 — `stated` recurses without bound, so a cyclic definition (`tools["apps"] = [tools]`) ends in a `RecursionError` traceback from `_kernel.py` with status 1, instead of the runner's "declares a backend JSON cannot hold" (definition.py:29-30); fix: have `stated` carry the ids of the containers on its path and raise `ValueError` on a repeat, which the runner's existing `except` reports; checked: probe run of `python -m zirbana.definition` on that file.
- packages/python/zirbana/python/zirbana/_kernel.py:48 — `named` builds a list over every key for each leaf, a linear search per value; fix: one dict from `id(value)` to its keys, built once per `keyed` call; checked: read of :45-69.
- packages/python/zirbana/python/zirbana/_kernel.py:9 — `__all__` opens the module ahead of every declaration, and no section divider exists, where CLAUDE.md [05] puts `__all__` under `[EXPORTS]` closing the module; fix: `[CONSTANTS]`, `[MODELS]`, and `[OPERATIONS]` dividers, with `__all__` moved under `[EXPORTS]` at the end; checked: read.

### [02.11]-[ZIRBANA_DEFINITION_PY]

`packages/python/zirbana/python/zirbana/definition.py`:
- packages/python/zirbana/python/zirbana/definition.py:13 — `sys.argv[1]` is read unguarded, so a run naming no file raises `IndexError`; this is recorded in docs/PLAN.md 03.14; fix: exit with a sentence naming the missing definition, as definition.ts:30 does; checked: probe run without an argument ended in `IndexError: list index out of range`.
- packages/python/zirbana/python/zirbana/definition.py:9 — the entry point sits under no `[COMPOSITION]` divider; fix: add it; checked: read.

## [03]-[CLI]

Faults in `crates/cli`:

### [03.1]-[CLI_CARGO_TOML]

`crates/cli/Cargo.toml`:
- crates/cli/Cargo.toml:27 — `itertools.workspace = true` sits between `derive_more` and `fs-err` in a group that is otherwise alphabetical, which breaks the rule that each dependency group keeps one order; fix: move the row between `hyper` and `jiff`; checked: read lines 23-48.
- crates/cli/Cargo.toml:33 — `nonempty-collections` turns on `serde`, but no type the crate declares serializes or decodes an `NEVec`: `document`, `types`, `store`, and `planner` each declare the feature in their own rows, against STANDARD.md:166 ("Member rows add a feature their member alone reads"); fix: `nonempty-collections.workspace = true`; checked: `rg nonempty crates/*/Cargo.toml` and the crate's serde derives (session.rs:58-89 holds no `NEVec`).

### [03.2]-[TESTS]

`crates/cli/tests`:
- crates/cli/tests/emit.rs:598 — `emit.rs` holds one bare `// --- [RESOURCES]` subsection with no section, and `exec.rs`, `plan.rs`, `session.rs`, and `tend.rs` hold none, against CLAUDE.md [05]-[FILE_ORGANIZATION], which every file of `crates/cli/src` now meets. The same rule covers helpers and constants placed between or above tests (tests/tend.rs:18-30, tests/emit.rs:598 onward); fix: in the slice [05] rebuild, divide each test file by the table's sections; checked: `rg -c -- '// --- \['` over `crates/cli`.

### [03.3]-[COMMANDS_APPLY_RS]

`crates/cli/src/commands/apply.rs`:
- crates/cli/src/commands/apply.rs:69 — Whether `zirbana.lima` is booted out depends on the new document's `start`, not on the agent's live state, which gives two failures. (1) A definition that drops `start: 'login'` in the same apply that edits the guest leaves the loaded `KeepAlive` agent running `limactl start` while `limactl stop`/`edit` run, the race DESIGN.md:2971-2972 orders against. (2) `up` and `exec` reach `guested` through up.rs:81, which boots the agent out and plans no daemons, so nothing loads it again, against DESIGN.md:2971 ("the daemons' plan loads it again"); fix: boot out when `supervisor::observed_status` of `zirbana.lima` is not `Unloaded`, and have `up`/`exec` carry the agent's planned change (`changes` of plan.rs:140) after the guest step; checked: read apply.rs:57-74, executor/src/lib.rs:20-26, planner/src/docker/guest.rs:139-156.
- crates/cli/src/commands/apply.rs:86 — On a Mac, `guested` starts, edits, or restarts the guest (and boots out its agent) before `printed("the plan")` at line 98, so `guest: <act>` prints after it has run, against DESIGN.md:4771 ("`apply` prints its plan, then carries it out"); fix: print the plan's `guest` and `restarted` rows before `zirbana_executor::guested`, and the container and daemon rows once Docker answers; checked: read apply.rs:57-101.

### [03.4]-[COMMANDS_EMIT_RS]

`crates/cli/src/commands/emit.rs`:
- crates/cli/src/commands/emit.rs:31 — `Written::refused` finds a refused subject's record by its `id` text over the whole document, and `Node::found` walks `BTreeMap` keys, so `environments` comes before `local`. A `container:web` refused under `local` that shares its name with a valid container of a named environment is reported at the environment's line; fix: pass `refused` the path prefix of the scope being resolved (`["local"]` from `resolved`, `["environments", <index>]` from `placed`), and have `holders` search only under it; checked: read emit.rs:28-92 (Neon also ran it and saw `backend.ts:4` reported for line 5).
- crates/cli/src/commands/emit.rs:58 — The document is parsed three times: `decoded` (line 130), again into `resources::Written` by resources.rs:32 to recover each request's raw form, and again into `Node` on each refusal. Lines 58, 122-123, and resources.rs:32 each hand-write `serde_path_to_error::deserialize` over `serde_json::Deserializer`, the body of `zirbana_types::read` (types/src/tagged.rs:318), and lines 58 and resources.rs:32 skip its `json.end()`. This breaks CLAUDE.md's "walks and parses its input once" rule; fix: decode once, keeping each `needs` entry's document form beside its typed `Request` (or writing that form back from the typed value), and call `zirbana_types::read` for `written.json`; checked: read emit.rs:58,119-145, resources.rs:31-35.

### [03.5]-[COMMANDS_EXEC_RS]

`crates/cli/src/commands/exec.rs`:
- crates/cli/src/commands/exec.rs:64 — A receiver (`queue()` or `receive(...)`) with two PostgreSQL requests and `database: "db2"` gets `Home::There` on `db1` and `Home::Here` on `db2` from resolver/src/shares.rs:141-147. `homed` takes the first owned database whose work is `There`, so `ZIRBANA_<KEY>_URL` names `db1`, against DESIGN.md:819 ("A queue's `URL` names its home for its receiver"); fix: let `homed` know whether the request receives: a receiver takes the database holding the work `Here`, and only a named-queue sender takes its own `There` database before the home's sender role; checked: read exec.rs:55-73,108-122, resolver/src/shares.rs:117-150.
- crates/cli/src/commands/exec.rs:66 — `homed` searches `databases` linearly twice for each queue request, and line 126 searches `outputs` linearly for each variable, against CLAUDE.md's "looks keyed data up by key"; fix: key the databases' work by `(name, home)` once and collect `outputs` into a map by `Property`; checked: read exec.rs:55-73,125-126.

### [03.6]-[COMMANDS_PLAN_RS]

`crates/cli/src/commands/plan.rs`:
- crates/cli/src/commands/plan.rs:56 — On Linux, `answers` is whether the socket file exists. A stale `/var/run/docker.sock` (dockerd ended uncleanly) makes `accessed` return `DriverError::Stopped`, and `plan` fails with exit 69 where DESIGN.md:4734 prints `containers: planned once Docker answers`. On a Mac, a guest Lima lists as running while its Docker still starts (the boot-time install of DESIGN.md:2940) fails `steps` the same way; fix: let `docker(host)`'s outcome decide `answers`, mapping `Stopped`, and a refused connect to the guest's socket, to `containers: None`; checked: read plan.rs:55-69,99-108, drivers/src/docker/access.rs:22-48.
- crates/cli/src/commands/plan.rs:128 — Each container's deadline record, an independent read, goes through `try_collect`, which returns the first failure and drops the rest, against CLAUDE.md's "independent operations combine and accumulate every error"; fix: collect every outcome within the bound and return the failures as one `NEVec<DriverError>`; checked: read plan.rs:125-138.
- crates/cli/src/commands/plan.rs:142 — `PlanError::Refused` from `zirbana_planner::supervisor::planned` reaches `?` as `EngineError::Plan`, so a daemon refusal prints with no `written at <file>:<line>`, unlike `located` at line 54; fix: map `PlanError::Refused(refusals)` from both `planned` calls through `written.refused`; checked: read plan.rs:51-55,140-155.
- crates/cli/src/commands/plan.rs:79 — `named` decides by matching the text `"local"`, and main.rs:62,77 repeat it, where `zirbana_types::reserved(Kind::Environment)` (types/src/identity.rs:305) states it and planner/src/variables.rs:87 reads it; fix: compare against `const { reserved(Kind::Environment).unwrap() }` and default the argument from it; checked: read plan.rs:78-88.

### [03.7]-[COMMANDS_SESSION_RS]

`crates/cli/src/commands/session.rs`:
- crates/cli/src/commands/session.rs:355 — `attach` reads its stdin with `BufReader::lines()` and no limit, while `serve` frames the same protocol with a 1 MiB `LinesCodec` (line 99-102, DESIGN.md:3700,3708). An unterminated line grows memory without bound, and an oversized one gets a parse answer where `serve` gives `OversizedRequest`; fix: `FramedRead::new(tokio::io::stdin(), codec())`, mapping `MaxLineLengthExceeded` to `ErrorCode::OversizedRequest` as `served` does at line 172; checked: read session.rs:99-102,163-178,355-366.
- crates/cli/src/commands/session.rs:322 — The same `params` bytes are decoded twice, as `Fixture` and as `Formed`, to get the typed request and its raw form; fix: one record `{ request: Box<RawValue>, instance }` under `deny_unknown_fields`, then `read::<ExternallyTagged<Request>>` of `request.get()`; checked: read session.rs:71-89,321-325.

### [03.8]-[SESSION_FIXTURE_RS]

`crates/cli/src/commands/session/fixture.rs`:
- crates/cli/src/commands/session/fixture.rs:74 — Each `attach` counts handles from 1 (session.rs:317), and every test process of a run shares one label, so two test processes asking their first `instance: 'own'` fixture both name project `fixture.<label>.1`. The second finds the first's server (`found`, line 77) and gets a copy on it, and either one's release removes the server under the other (lines 155-160), against DESIGN.md:3816 and SHAPE.md:837; fix: name an own project by something unique within the label, e.g. `fixture.<label>.<attach pid>.<handle>`, with DESIGN.md:3816 stating it; checked: read session.rs:303-326, fixture.rs:74-79,151-160.
- crates/cli/src/commands/session/fixture.rs:79 — `found` takes any existing pair of containers as the server without checking their state, so a server stopped by a Docker or guest restart is handed out and every `templated` call fails for the rest of the run. A `made` interrupted after the network or one container was created leaves `found` at `None`, and `made` plans against empty observed slices (line 101), so each later fixture of the run fails on Docker's 409 for the name; fix: `found` requires both containers running, and `made` plans against the project's observed containers, networks, and volumes (`observed` of `drivers::docker`), so the planner starts or replaces what is there; checked: read fixture.rs:77-110, drivers/src/docker.rs (no 409 handling).
- crates/cli/src/commands/session/fixture.rs:158 — `released` removes the PgBouncer container, the server, and the network one after another with `?`, so a failed PgBouncer removal leaves the server running, against CLAUDE.md's accumulation of independent errors; fix: remove both containers, keeping every failure, then the network once both are gone, returning one `NEVec<DriverError>`; checked: read fixture.rs:151-164.
- crates/cli/src/commands/session/fixture.rs:111 — `instance: 'own'` takes the global `fixture/<instance>.lock` too, so own servers across every run start one after another through image pull, start, and template, where the lock guards only the find-or-make of a shared name (DESIGN.md:3810); fix: take the lock for `Instance::Shared` alone, once own names are unique (entry above); checked: read fixture.rs:111-124.
- crates/cli/src/commands/session/fixture.rs:72 — The template hash takes the request's JSON text exactly as the client sent it, so one request spelled with other spacing or key order makes a second template, against STANDARD.md:102 ("Hashed bytes are RFC 8785 bytes from `serde_jcs`"); fix: hash the request's `serde_jcs` bytes in place of `form.as_bytes()`; checked: read fixture.rs:72-73, session.rs:322-325.
- crates/cli/src/commands/session/fixture.rs:117 — `file.file().lock()` takes std's lock past `fs_err`, losing the path in its error, where fs-err 3.3.2 `File::lock` (file.rs:185-189) adds it and STANDARD.md:128 names "std's `File::lock` through `fs-err`"; fix: `file.lock()?`; checked: read fs-err-3.3.2/src/file.rs:185-205.
- crates/cli/src/commands/session/fixture.rs:79 — `"-pgbouncer"` is spelled by hand at lines 79 and 158, where `part` of planner/src/docker.rs:197 names each unit's container `<instance>-<unit.name>` from `zirbana_catalog::machine` (catalog/src/postgres.rs:185); fix: take each unit's container name from the formed machine's `units` through planner `name`, and keep them in `Held`; checked: read planner/src/docker.rs:187-205.

### [03.9]-[COMMANDS_TEND_RS]

`crates/cli/src/commands/tend.rs`:
- crates/cli/src/commands/tend.rs:41 — `[trimming.await, sweeping.await]` runs two independent sweeps one after the other, so a slow trim delays Docker's expiry; fix: `futures::future::join(trimming, sweeping)`, keeping the accumulation; checked: read tend.rs:17-44.

### [03.10]-[COMMANDS_UP_RS]

`crates/cli/src/commands/up.rs`:
- crates/cli/src/commands/up.rs:171 — `up` installs its `INT` and `TERM` handlers before it awaits `started`, which replaces the default end. A Ctrl-C during the guest's start, image pulls, or migrations is ignored until startup finishes, and then `up` exits 0 at once; fix: select `started(...)` against both signals, so a signal during startup drops the future and its session connection; checked: read up.rs:169-180.
- crates/cli/src/commands/up.rs:114 — On Linux nothing serializes two `up`/`exec` of one backend between `observed` and `applied`. The store's lock covers only the record's write (DESIGN.md:3920), so both plan the same network and container creates, and one fails on Docker's 409 (drivers handle none). On a Mac the guest lock `_lock` (line 81) happens to hold across `started`; fix: one lock per backend's local project, held from `observed` through the share steps on both systems; checked: read up.rs:81-145, apply.rs:57-73.
- crates/cli/src/commands/up.rs:81 — `started` passes `needs = true` to `guested` and calls `docker(host)` even when the backend has no container and no part. `up` of such a backend then starts the guest on a Mac and installs Docker on Linux (`accessed`, access.rs:22-33), where DESIGN.md:4735 starts none. It also reads `observed` and `daemon` at lines 84 and 105, and `steps` reads both again (plan.rs:112); fix: `needs = !containers.is_empty() || !instances.is_empty()`, with no Docker reached when false, and `steps` taking the observed state and gateway it was handed; checked: read up.rs:80-114, plan.rs:111-113.
- crates/cli/src/commands/up.rs:155 — Each port is formatted into a `String`, collected into a `Vec`, and joined, where `itertools` (already a dependency, main.rs:199) formats an iterator directly; fix: `.format_with(", ", ...)` over the ports; checked: read up.rs:152-157.

### [03.11]-[MAIN_RS]

`crates/cli/src/main.rs`:
- crates/cli/src/main.rs:241 — `Stranger` with an empty `held` prints "the definition holds no app `ghost`, where it holds", a cut-off sentence, for `exec` against a definition with no apps; fix: `held: Option<NEVec<Name>>`, whose `None` prints that the definition holds no app; checked: read main.rs:241-242, exec.rs:39-40 (Neon also ran it).
- crates/cli/src/main.rs:324 — `EngineError::Resources` maps every `CodegenError` to `DataErr`, so an unreadable tsconfig (`Unread`, a `PermissionDenied`) exits 65 where every other file read maps by its kind (main.rs:315,394), and `Unformatted`/`Format`, engine faults, exit 65 where DESIGN.md:4795 gives 70; fix: match `CodegenError`'s variants, `Unread` by `source.kind()`, `Unformatted` and `Format` as `Software`, the config refusals as `DataErr`; checked: read codegen/src/refusal.rs:5-39.
- crates/cli/src/main.rs:141 — One `Operation` serves `Io`, `System`, `Decode`, and `Unserved`, so pairs that are never built (`Io` with `Memory`, `Process`, `Answer`, or `Hold`) must still be matched (main.rs:320). One more mismatch: up.rs:103 reports a dropped oneshot as `Io { Lock }`; fix: give each variant its own operation type, holding only the operations it is built with; checked: read main.rs:140-206,298-327, every construction site (`rg 'Operation::'`).
- crates/cli/src/main.rs:192 — `Definitions([(&str, bool); 2])` admits the two one-file states, which line 190 prints as "both"; fix: two variants, `Undefined` and `Doubled`, each naming the two files from `LANGUAGES`; checked: read main.rs:188-192, emit.rs:99-103.

### [03.14]-[TESTS_EMIT_RS]

`crates/cli/tests/emit.rs`:
- crates/cli/tests/emit.rs:40 — `engine` keeps the caller's `ZIRBANA_LOG`, so a caller who sets it gets engine events on stderr and fails every case that asserts an empty stderr (lines 81, 132, 153, 166). tests/exec.rs:21 has the same fault (its exact `"apart\n"` at line 86), while plan, session, and tend tests remove the variable; fix: `.env_remove("ZIRBANA_LOG")` in both launchers; checked: read emit.rs:40-44, exec.rs:19-26, plan.rs:26, tend.rs:14.
- crates/cli/tests/emit.rs:46 — `#[expect(clippy::disallowed_methods)]` at lines 46 and 59 overrides the ban on `serde_json::from_slice`/`from_str` in tests, against STANDARD.md:77; fix: decode through `zirbana_types::read::<Value>` and drop both attributes; checked: read emit.rs:46-49,59-69.
- crates/cli/tests/emit.rs:751 — The Python app case asserts stdout and stderr but not the exit status; fix: assert `ran.status.code() == Some(0)` in the same tuple; checked: read emit.rs:744-752.

### [03.15]-[TESTS_EXEC_RS]

`crates/cli/tests/exec.rs`:
- crates/cli/tests/exec.rs:21 — Its launcher keeps `ZIRBANA_LOG`; this is the claim listed under `crates/cli/tests/emit.rs:40`, which holds its entry and fix.

### [03.16]-[TESTS_SESSION_RS]

`crates/cli/tests/session.rs`:
- crates/cli/tests/session.rs:161 — The case sleeps 200 ms and then checks that `attach` still runs, so its verdict rests on timing. This is not one of the session's two waits that PLAN.md 172 names; fix: write one request line (`{"jsonrpc":"2.0","id":1,"method":"open"}`) to `attach`'s stdin and read its `-32601` answer, which proves it holds and serves, then close stdin; checked: read session.rs:147-175.
- crates/cli/tests/session.rs:66 — `decoded` hand-writes `zirbana_types::read` with no `json.end()`, so a line with text after its answer decodes; fix: `zirbana_types::read(line.as_bytes()).map_err(io::Error::other)`; checked: read session.rs:66-69, types/src/tagged.rs:318-323.

### [03.17]-[TESTS_TEND_RS]

`crates/cli/tests/tend.rs`:
- crates/cli/tests/tend.rs:89 — The case forces the trim's failure by a `0o444` log and the socket's by mode `0o000`, and root passes both, so the case fails falsely under root; fix: force the trim's failure with a directory at the `.1` path, which fails the copy whatever the user; checked: read tend.rs:79-99.
