BASE: `96683ff` (I started at `1c9bf2a` and moved own.patch onto `96683ff`).

S12 is cut where the coordinator asked. The engine's half of a PostgreSQL fixture and TypeScript's `fixture` work, with tests and two live cases that pass. The Python, C# and Rust clients are owed, with no stubs written. The patch is `/private/tmp/claude-501/-Users-bardiasamiee-Developer-zirbana/886614f8-167d-45a6-86c0-14852d122e40/scratchpad/agents/front-06-s12/own.patch` (30 files). I did not lay it into the checkout, because several of its files hold other agents' unfinished work.

**1. What a consumer can do now**
- **`attach` protocol** ([475]): after its hold, `zirbana session attach` answers JSON-RPC lines on its stdin.
  - `fixture {request, instance}` answers `{handle, values}`. Values are text keyed by property (`HOST` … `POOL_URL`), and each client converts them into its record ([503]).
  - `release {handle}` ends the fixture. Every line is answered before `attach` exits.
  - Refused, by `attach_answers_each_line_of_its_input_and_refuses_what_no_fixture_serves`: a line that isn't JSON, an unknown method, a request the document refuses, an instance other than `shared`/`own`, stream and queue requests (`Unfixed`), and an unknown handle.
- **Run's server** (live `fixture_gives_each_test_a_database_from_one_template_and_a_killed_run_leaves_nothing`, decisions [289], [290], [338], [363], [476], [56], [247]):
  - Two test processes share one server, `zirbana.fixture.<label>.postgres`, made under a lock. The second finds it by name and reads the superuser password from the container's variables.
  - One template `t_<16hex>` holds the request's extensions and structure, marked `IS_TEMPLATE true ALLOW_CONNECTIONS false`. Each test gets its own copy and role, and logs in directly and through PgBouncer.
  - `own` starts a separate server, and its `release` removes it. `release` of a copy drops the database.
  - Killing the run's process group leaves nothing within 20 s.
- **TypeScript** (live `typescript_test_takes_its_fixture_under_await_using_and_its_scope_releases_it`): `import { fixture } from 'zirbana/test'` under Node 26. `await using` releases at the scope's end, and the engine is found through the platform package.

**2. Capabilities, before → after**
- Absent → whole: PostgreSQL shared and own fixtures, release, a killed run cleaned up, the TypeScript client.
- Still absent:
  - cache, kv and bucket fixtures ([291]);
  - queue fixture ([570]), which waits on S9;
  - stream fixture: no decision gives it a form, and no run was made;
  - the Python, C# and Rust clients.

**3. Added, and who reads it**
- `planner::docker::Project`, read by `up` and the fixture code.
- `drivers::postgres::{Fixture, fixed, templated, numbered}`, `drivers::docker::inspected`, `EngineError::{Unfixed, Unfolded}` and the private `session::fixture` module, read by `attach`.
- `zirbana/test` and `src/platform.ts`; `engine.ts` now uses `platform.ts`.
- Shape change: `wanted`, `part`, `planned`, `network` and `name` now take the Docker project's name instead of a backend name. Every caller was updated.
- Shared-file edits:
  - `crates/cli/Cargo.toml`: added `serde_with`, and `derive_more` with `from_str`.
  - `package.json`: added `"./test"`.
  - `.config/nextest.toml`: the live case joins the `sweep` group and the long-timeout row.
  - `live.rs`: one `mod` line.
  - `home` moved into `support.rs`.

**4. Choices the decisions didn't state**
- **F1 (decision, pushback on [476]):** the default bridge has no name resolution, so PgBouncer could not reach its server by `host=<instance>` (Docker's bridge-network docs). Each server instead gets a bridge network of its own project, labelled with the run's session label and engine version so the session process removes it. Proposed text: "…on a bridge network of its project held by its label…". The decision's `<member>` becomes the instance name, since Valkey's cache and kv run separate servers.
- **F2 (owner):** the structure folder is read relative to the test process's working directory. This holds for Node and pytest. It breaks for `dotnet test`, whose working directory is the build output folder. The options are: the client sends the app's folder, or the app's file carries the folder resolved.
- **F3:** copy numbers come from a sequence `fixtures` on the server, and the creation lock is `fixture/<instance>.lock`.
- **F4:** `attach` reaches Docker at the engine's endpoint and does not start the guest, so a fresh Mac needs `up` or `apply` first.

**5. What later slices read from this**
- S9 adds the queue fixture beside `started`.
- [291]'s cache, kv and bucket shares reuse the `made`/`found` path.
- Each language's client reads this wire form.

**6. `[FRONT]` cell to append:** "…; slice S12's engine half: `session attach` answering `fixture` and `release`, a PostgreSQL copy per test from one template on the run's server or an own server, and TypeScript's `zirbana/test`, its live cases passed on 2026-11-25; owed: [291]'s cache, kv and bucket shares, [570]'s queue fixture after S9, a stream's form, and the Python, C# and Rust clients"

**Breaks** (rows in `breaks.tsv`): release accepting an unknown handle was red. An unmarked template was red, but it failed earlier than the assertion it targeted, and that failure exposed a real fault, now fixed by `Fixture::Unmade`, which keeps the roles: dropping a half-made template's role fails while a copy holds grants to it. That break was not rerun. A dispose that releases nothing was red.

**Checks on the fresh export with own.patch, all exit 0:** `cargo metadata --locked`, fmt, clippy over the workspace, dylint, doc, deny, shear, `cargo test --no-run --workspace`, nextest over cli, planner, drivers and tests (2453 passed), `pnpm exec tsc --build tests/fixtures`, pytest (15 passed), ruff. TypeScript changed.

**Owed clients:**
- **Python:** `zirbana.test.fixture`, a context manager building `R` by keyword ([497], [503], accessors-python §06). It needs the engine from the environment's scripts folder.
- **C#:** the `Zirbana` package, which enters in phase [08] (ARCH:416), with a map of `ZIRBANA_` names ([503]).
- **Rust:** crate `zirbana` ([393], [504], [505]); its place in the repository tree has no proof yet.

**Computer:** Colima, `~/.lima`, `~/.docker`, Docker contexts and launchd are as I found them. No image was pulled or removed, and no fixture object or session process is left.

Unverified:
- Linux: `cargo nextest run -P live -E 'test(/^fixture_gives_each_test_a_database::/)'` on a Linux host.
- F2's behaviour under `dotnet test`.
