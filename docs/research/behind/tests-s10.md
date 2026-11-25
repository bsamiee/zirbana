Waiting for the baseline test run in the check folder to finish.
Waiting for the fault-injection run in the check folder to finish.
Waiting for the production-bug probes in the check folder to finish.
Waiting for the extra probes and per-test sensitivity checks in the check folder to finish.
Waiting for the final sensitivity checks and cleanup to complete.
BASE: `6b9786e`

## 1. Target Files

- [tests/src/resources.rs](tests/src/resources.rs): `change` — 13 kept, 12 changed, 0 deleted, 19 added (cases/tests).
- [tests/fixtures/app/resources.ts](tests/fixtures/app/resources.ts): `keep` — empty-app golden matches [DESIGN.md:1524,1575,1727](docs/DESIGN.md#L1524); runtime execution added in `resources.rs`.
- [tests/fixtures/portfolio/resources.ts](tests/fixtures/portfolio/resources.ts): `keep` — matches current `catalog` (caveat: contradicts [DESIGN.md:1564,1772](docs/DESIGN.md#L1564) on `Stream` `RETENTION` and request form; update when S2/S8 lands `Property::Retention`).
- [tests/fixtures/portfolio/server.ts](tests/fixtures/portfolio/server.ts): `change` — add `Stream<"valkey">`, negative store-literal assertions, and `Process` type checks.
- [tests/fixtures/resources-process.ts](tests/fixtures/resources-process.ts): `keep` — process + plain-setting golden matches [DESIGN.md:1524,1528,1764](docs/DESIGN.md#L1524).
- [tests/fixtures/tsconfig.json](tests/fixtures/tsconfig.json): `change` — add `noUnusedLocals`, `noUncheckedIndexedAccess`, `noPropertyAccessFromIndexSignature`, `types: []`.

## 2. Test Table

All breaks below were **observed** in `SCRATCH/agents/tests-8ac6833/check` (`cargo nextest run -p zirbana-tests -E 'test(/^resources::/)'`); golden-only breaks are marked `[golden]` (predicted where marked `[pred]`).

| Test                                                   | Behavior & Spec                                                                                               | Expected Source                          | Break Turning It Red                                                                                           | Verdict           |
| :----------------------------------------------------- | :------------------------------------------------------------------------------------------------------------ | :--------------------------------------- | :------------------------------------------------------------------------------------------------------------- | :---------------- |
| `portfolio_file_types_...`                             | Full `written(&app)` output ([DESIGN.md:1524,1528,1607,1727,1731-1733](docs/DESIGN.md#L1524))                 | Golden (inputs via `catalog::interface`) | [resources.rs:73](crates/codegen/src/typescript/resources.rs#L73) `"true"` -> `"false"` -> RED                 | `change` (F5)     |
| `process_of_another_app_...`                           | Process + plain setting, no `sealed`/fixture ([DESIGN.md:1764](docs/DESIGN.md#L1764) `[533]`)                 | Golden, spec literals                    | [resources.rs:108](crates/codegen/src/typescript/resources.rs#L108) `"Process"` -> `"App"` -> RED              | `keep`            |
| `app_without_needs_or_settings_...`                    | Empty app emits no env read ([DESIGN.md:1524,1727](docs/DESIGN.md#L1524))                                     | Golden, spec literals                    | [resources.rs:171](crates/codegen/src/typescript/resources.rs#L171) `({})` -> `({} as Resources)` -> RED       | `keep`            |
| `file_fails_once_...::one_unset`                       | Refuses missing setting ([DESIGN.md:1528](docs/DESIGN.md#L1528) `[297]`)                                      | Hand-derived text                        | **None in `crates/`** (`written()` break -> GREEN); `[golden, pred]` drop `refused.push`                       | `change` (F1)     |
| `file_fails_once_...::each_unset_or_malformed`         | Accumulates unset host, bad port `"03000"`, unset setting (`[297]`)                                           | Hand-derived text                        | **None in `crates/`**; `[golden, pred]` throw on first error                                                   | `change` (F1)     |
| `file_fails_once_...::port_past_its_range`             | Refuses port `"65536"` (`[297]`)                                                                              | Spec limit `65535`                       | **None in `crates/`**; `[golden, pred]` `<= 65536`                                                             | `change` (F1)     |
| `file_reads_a_port_as_a_number_...`                    | Reads `"65535"` as JS `number`, unsealed (`[297]`, `[533]`)                                                   | Spec literals                            | **None in `crates/`**; `[golden, pred]` return string in `port()`                                              | `change` (F1)     |
| `printed_record_hides_each_secret_...`                 | `JSON.stringify` hides secrets; 3 fields read plain ([DESIGN.md:1731](docs/DESIGN.md#L1731) `[500]`)          | Hand-derived JSON                        | **None in `crates/`**; `[golden, pred]` `toJSON` return `field.value` (misses `util.inspect`/spread)           | `change` (F1)     |
| `queue_whose_store_is_another_member_is_refused`       | Refuses wrong `STORE` word ([DESIGN.md:1607](docs/DESIGN.md#L1607) `[376]`)                                   | Hand-derived substring                   | **None in `crates/`**; `[golden, pred]` skip `word` check (blind `.contains()`)                                | `change` (F1)     |
| `file_sits_in_...::no_config`                          | No `tsconfig*.json` -> `<app>/zirbana/resources.ts` ([DESIGN.md:1575](docs/DESIGN.md#L1575) `[344]`)          | Spec literal                             | [resources.rs:285](crates/codegen/src/typescript/resources.rs#L285) wrong suffix -> RED                        | `change` (F2)     |
| `file_sits_in_...::config_without_root`                | `tsconfig.json` without `rootDir` -> `<app>` (`[344]`)                                                        | Spec literal                             | [resources.rs:285](crates/codegen/src/typescript/resources.rs#L285) wrong suffix -> RED                        | `keep`            |
| `file_sits_in_...::own_root_in_comments_...`           | JSONC comments & trailing comma `rootDir` ([phase-06-plan.md:402](docs/research/phase-06-plan.md#L402))       | Spec literal                             | [resources.rs:235](crates/codegen/src/typescript/resources.rs#L235) strict `ParseOptions` -> RED               | `keep`            |
| `file_sits_in_...::extended_root_at_the_base_folder`   | `${configDir}/src` in base resolves to app folder (`[344]`)                                                   | Spec literal                             | [resources.rs:239](crates/codegen/src/typescript/resources.rs#L239) drop `strip_prefix("${configDir}")` -> RED | `keep`            |
| `file_sits_in_...::extended_without_its_extension`     | Relative `extends` appends `.json` ([phase-06-plan.md:402](docs/research/phase-06-plan.md#L402))              | Spec literal                             | [resources.rs:251-254](crates/codegen/src/typescript/resources.rs#L251-L254) drop `.json` fallback -> RED      | `change` (F2)     |
| `file_sits_in_...::own_root_over_the_extended`         | Child `rootDir` beats extended (`[344]`)                                                                      | Spec literal                             | [resources.rs:238](crates/codegen/src/typescript/resources.rs#L238) gate `root` on empty `extends` -> RED      | `keep`            |
| `file_sits_in_...::last_extended_over_the_first`       | Later `extends` entry wins (`[344]`)                                                                          | Spec literal                             | [resources.rs:241](crates/codegen/src/typescript/resources.rs#L241) drop `.rev()` -> RED                       | `keep`            |
| `file_sits_in_...::build_config_inside_the_app_config` | Reads `tsconfig.build.json` ([phase-06-plan.md:407](docs/research/phase-06-plan.md#L407))                     | Spec literal                             | [resources.rs:267](crates/codegen/src/typescript/resources.rs#L267) match `== "tsconfig.json"` alone -> RED    | `keep`            |
| `file_sits_in_...::root_above_the_app`                 | `rootDir: "../.."` keeps `<app>` (`[344]`)                                                                    | Spec literal                             | [resources.rs:276](crates/codegen/src/typescript/resources.rs#L276) drop `depth(root) >= depth(folder)` -> RED | `keep`            |
| `roots_where_neither_holds_the_other_...`              | Disjoint `src` & `lib` -> `Roots` ([phase-06-plan.md:407](docs/research/phase-06-plan.md#L407))               | Spec refusal                             | [resources.rs:283](crates/codegen/src/typescript/resources.rs#L283) drop `!place.starts_with(root)` -> RED     | `change` (F2, F5) |
| `root_a_base_states_from_its_own_folder_...`           | Base `rootDir: "src"` -> `/repo/src` refused (`[344]`)                                                        | Spec refusal                             | [resources.rs:283](crates/codegen/src/typescript/resources.rs#L283) drop check -> RED (never hits `:277-280`)  | `change` (F2, F5) |
| `extends_into_a_package_...::scoped_package`           | Scoped package `extends` -> `Package` ([phase-06-plan.md:402](docs/research/phase-06-plan.md#L402))           | Spec refusal                             | [resources.rs:246](crates/codegen/src/typescript/resources.rs#L246) `Ok(None)` -> RED                          | `keep`            |
| `extends_into_a_package_...::bare_file_name`           | Bare package `extends` -> `Package` ([phase-06-plan.md:402](docs/research/phase-06-plan.md#L402))             | Spec refusal                             | [resources.rs:246](crates/codegen/src/typescript/resources.rs#L246) `Ok(None)` -> RED                          | `keep`            |
| `extends_naming_no_file_...`                           | Missing `./absent` -> `Unread` at `absent.json` ([phase-06-plan.md:402](docs/research/phase-06-plan.md#L402)) | Spec refusal                             | [resources.rs:251-254](crates/codegen/src/typescript/resources.rs#L251-L254) drop `.json` fallback -> RED      | `change` (F2, F5) |
| `config_that_is_no_object_...`                         | Malformed `rootDir: 3` -> `Config` ([phase-06-plan.md:402](docs/research/phase-06-plan.md#L402))              | Spec refusal                             | [resources.rs:235](crates/codegen/src/typescript/resources.rs#L235) swallow parse error -> RED                 | `keep`            |
| `configs_extending_each_other_...`                     | Mutual `extends` -> `Circular` ([phase-06-plan.md:402](docs/research/phase-06-plan.md#L402))                  | Spec refusal                             | [resources.rs:258](crates/codegen/src/typescript/resources.rs#L258) disable `seen` check -> RED                | `keep`            |

## 3. Ranked Findings

### F1 — `fault` — [tests/src/resources.rs:68-173](tests/src/resources.rs#L68-L173)
All 6 Node runtime tests execute committed fixture files rather than `written(&app)` (breaking [crates/codegen/src/typescript/resources.rs:119](crates/codegen/src/typescript/resources.rs#L119) left all 6 GREEN: `rc=0, 0 failed`), `ran()` ignores `output.status` and conflates returns with throws, and 7 golden breaks survive both Node tests and `tsc` (`G1` `enumerable: false`, `G2` plain data + `toJSON`-only leaking to `util.inspect`/`Error`, `G3a` port `"0"`, `G3b` rejecting ports `< 1024`, `G4a`/`G4b` dropping `value !== undefined &&` in `port()`/`word()`, `G7` caching across calls — all observed `node=GREEN tsc=GREEN`), leaving [SHAPE.md:450-451](docs/SHAPE.md#L450-L451), [DESIGN.md:1528](docs/DESIGN.md#L1528) (`[297]`), [DESIGN.md:1607](docs/DESIGN.md#L1607) (`[376]`), [DESIGN.md:1731](docs/DESIGN.md#L1731) (`[500]`), and [accessors-typescript.md:164,282](docs/research/accessors-typescript.md#L164) unguarded.

Change `ran` to execute `written(&app)` from a `tempfile::TempDir`, assert `output.status.success()`, and return a tagged verdict:

```rust
#[derive(serde::Deserialize)]
#[serde(tag = "outcome", rename_all = "lowercase")]
enum Run { Ok { json: String, inspect: String, cause: String, extra: String }, Threw { message: String } }

fn ran(source: &str, variables: &[(&str, &str)], extra: &str) -> Result<Run, Box<dyn core::error::Error>> {
    const SCRIPT: &str = r#"
import { inspect } from "node:util";
import { pathToFileURL } from "node:url";
const [file, extra] = process.argv.slice(1);
const mod = await import(pathToFileURL(file).href);
try {
    const found = mod.resources();
    const cause = inspect(Object.assign(new Error("boom", { cause: found }), { found }), { depth: null });
    process.stdout.write(JSON.stringify({ outcome: "ok", json: JSON.stringify(found), inspect: inspect(found, { depth: null }), cause, extra: String(new Function("found", "fixtures", "resources", `return ${extra}`)(found, mod.fixtures, mod.resources)) }));
} catch (error) { process.stdout.write(JSON.stringify({ outcome: "threw", message: error.message })); }
"#;
    let dir = tempfile::tempdir()?;
    let file = dir.path().join("resources.ts");
    fs_err::write(&file, source)?;
    let inherited = std::env::vars_os().filter(|(name, _)| !name.as_encoded_bytes().starts_with(b"ZIRBANA_"));
    let output = Command::new("node").env_clear().envs(inherited).envs(variables.iter().copied()).args(["--input-type=module", "--eval", SCRIPT]).arg(&file).arg(extra).output()?;
    assert!(output.status.success(), "node failed ({}): {}", output.status, String::from_utf8_lossy(&output.stderr));
    Ok(serde_json::from_slice(&output.stdout)?)
}
```

Update the 6 tests and add 1 empty-app runtime test:
- `file_fails_once_...`: add `#[case::port_unset]`, `#[case::port_zero]`, `#[case::port_empty]`, asserting `Run::Threw { message }` equals `want`.
- `file_reads_a_port_as_a_number_...`: parameterize `#[values("1", "65535")]` and check `extra` mutating `process.env.ZIRBANA_LOG_LEVEL = "debug"; resources().logLevel` returns `"debug"`.
- `printed_record_hides_...`: assert none of `["cp","dp","ep","fs","jp","ms","sp","sk_test","up"]` appears in `inspect` or `cause`, assert `{ ...found.files }.secretAccessKey === "fs"` and `structuredClone(found.db).password === "dp"`, read all 11 secret fields, and assert `fixtures.db.postgres.extensions[0] === "vector"`.
- `queue_whose_store_...`: supply the other 40 vars so both wrong store (`"valkey"`) and unset `ZIRBANA_JOBS_STORE` assert exact `Run::Threw { message }` (catching duplicate unset errors).
- Empty `App`: `ran(&written(&empty), &[], "JSON.stringify(fixtures)")` asserts `Run::Ok { json: "{}", extra: "{}", .. }`.

### F2 — `fault` — [tests/src/resources.rs:173-258](tests/src/resources.rs#L173-L258)
Ten production breaks in `path()` ([crates/codegen/src/typescript/resources.rs:234-286](crates/codegen/src/typescript/resources.rs#L234-L286)) survive all 25 tests (`rc=0`, all observed): dropping deepest-root selection (`:276` `.max_by_key(...)` -> `.last()`, `P9`), deleting the `!root.starts_with(folder)` guard (`:277-280`, `P10`), dropping `is_absolute()` (`:245`, `P3`), joining nested `extends` against `folder` instead of `within` (`:248`, `P4`), checking only `extends.last()` (`:241`, `P5`), `with_extension` clobbering dotted names (`:252`, `P6a`), retrying `.json` on `.json` paths or non-`NotFound` errors (`:251`, `P6b`/`P6c`), dropping `.json` filter on `tsconfig*` (`:267`, `P7`), dropping `BTreeSet` sorting (`:269`, masked by `placed()`'s `BTreeMap`, `P8`), and `${configDir}\src` (`:239`, `P11`); `CodegenError::Above` (`:237`) has no test ([DESIGN.md:1575](docs/DESIGN.md#L1575) `[344]`, [phase-06-plan.md:402,407](docs/research/phase-06-plan.md#L402)).

Change `placed` to preserve input order for `names`:

```rust
fn placed_at(folder: &str, files: &[(&str, &str)]) -> Result<PathBuf, CodegenError> {
    let names = files.iter().filter_map(|(file, _)| (Path::new(file).parent() == Some(Path::new(folder))).then(|| Path::new(file).file_name()?.to_str()).flatten());
    path(Path::new(folder), names, |file| files.iter().find(|(path, _)| Path::new(path) == file).map(|(_, text)| (*text).to_owned()).ok_or_else(|| io::ErrorKind::NotFound.into()))
}
```

Add `file_sits_in_...` rows:
- `#[case::nested_deepest_root(&[("/repo/apps/portfolio/tsconfig.json", r#"{"compilerOptions":{"rootDir":"src"}}"#), ("/repo/apps/portfolio/tsconfig.build.json", r#"{"compilerOptions":{"rootDir":"src/app"}}"#)], "/repo/apps/portfolio/src/app")]` (`P9`)
- `#[case::ignores_tsbuildinfo(&[("/repo/apps/portfolio/tsconfig.tsbuildinfo", "not json")], "/repo/apps/portfolio")]` (`P7`)
- `#[case::dotted_extended_without_json(&[("/repo/apps/portfolio/tsconfig.json", r#"{"extends":"./tsconfig.base"}"#), ("/repo/apps/portfolio/tsconfig.base.json", r#"{"compilerOptions":{"rootDir":"lib"}}"#)], "/repo/apps/portfolio/lib")]` (`P6a`)
- `#[case::absolute_extends(&[("/repo/apps/portfolio/tsconfig.json", r#"{"extends":"/repo/tsconfig.base.json"}"#), ("/repo/tsconfig.base.json", r#"{"compilerOptions":{"rootDir":"${configDir}/src"}}"#)], "/repo/apps/portfolio/src")]` (`P3`)
- `#[case::nested_relative_extends_from_base_dir(&[("/repo/apps/portfolio/tsconfig.json", r#"{"extends":"../../cfg/mid.json"}"#), ("/repo/cfg/mid.json", r#"{"extends":"./base.json"}"#), ("/repo/cfg/base.json", r#"{"compilerOptions":{"rootDir":"${configDir}/src"}}"#)], "/repo/apps/portfolio/src")]` (`P4`)
- `#[case::earlier_extends_when_last_has_no_root(&[("/repo/apps/portfolio/tsconfig.json", r#"{"extends":["./src.json","./empty.json"]}"#), ("/repo/apps/portfolio/src.json", r#"{"compilerOptions":{"rootDir":"src"}}"#), ("/repo/apps/portfolio/empty.json", "{}")], "/repo/apps/portfolio/src")]` (`P5`)
- `#[case::backslash_after_config_dir(&[("/repo/apps/portfolio/tsconfig.json", r#"{"compilerOptions":{"rootDir":"${configDir}\\src"}}"#)], "/repo/apps/portfolio/src")]` (`P11`)

Add refusal cases: `Roots` table with reverse-ordered `[tsconfig.lib.json, tsconfig.build.json]` (`P8`), sibling `rootDir: "../other"`, and deeper `rootDir: "../../other/a/b"` (`P10`); `Unread` table with `./absent.json` -> `absent.json` (`P6b`), `PermissionDenied` on `./base` -> `base` (`P6c`), and unreadable top-level `tsconfig.json`; `Above` with `rootDir: "../../../../out"`.

### F3 — `fault` — [tests/src/resources.rs:20-64](tests/src/resources.rs#L20-L64)
Two breaks in `written()` survive the suite (`rc=0`, observed): mutating empty-open-object `[] => "{}"` at [crates/codegen/src/typescript/resources.rs:161](crates/codegen/src/typescript/resources.rs#L161) (`P1`) and unconditionally emitting `TEXT`/`PORT` helpers at `:174` (`P2`), unguarding `noUnusedLocals` (`:137`) and [DESIGN.md:1731](docs/DESIGN.md#L1731) (`[500]`).

Add a test for a secret-setting-only `App` (`needs: []`, `settings: [setting("stripeKey", "ZIRBANA_STRIPE_KEY", true)]`) asserting `written(&app)` contains `sealed({}, { stripeKey: text("ZIRBANA_STRIPE_KEY") })`, omits `const port =` and `const word =`, and passes `ran()` hiding the secret in `inspect`/`json` while reading plain `"sk"`.

### F4 — `tooling` — [tests/fixtures/tsconfig.json:1-12](tests/fixtures/tsconfig.json#L1-L12), [tests/fixtures/portfolio/server.ts:1-17](tests/fixtures/portfolio/server.ts#L1-L17)
Gate `[08]` (`pnpm exec tsc --build tests/fixtures`) misses unused helper locals (`G5a`), dropped return annotations under `isolatedDeclarations` (`G5b`), and widened `Stream<string>` (`G6`) — all observed `tsc=GREEN` — against [DESIGN.md:1607,1727,1764](docs/DESIGN.md#L1607) (`[376]`, `[496]`, `[533]`) and [accessors-typescript.md:149](docs/research/accessors-typescript.md#L149).

1. Add to `compilerOptions` in [tests/fixtures/tsconfig.json](tests/fixtures/tsconfig.json) (observed exit 0 across all fixtures):
```json
    "noUnusedLocals": true,
    "noUncheckedIndexedAccess": true,
    "noPropertyAccessFromIndexSignature": true,
    "types": []
```
2. In [tests/fixtures/portfolio/server.ts](tests/fixtures/portfolio/server.ts), import `resources as processResources` from `../resources-process.ts`, assert `const streamStore: "valkey" = events.store;`, and add:
```typescript
// @ts-expect-error: `jobs` resolved to `postgres`, not `valkey`
const wrongQueueStore: "valkey" = jobs.store;
// @ts-expect-error: `events` resolved to `valkey`, not `postgres`
const wrongStreamStore: "postgres" = events.store;
// @ts-expect-error: a process gives host and port alone
processResources().api.url;
```
3. Check `isolatedDeclarations` on the 3 `resources.ts` goldens (`tsc --declaration --emitDeclarationOnly --isolatedDeclarations --outDir <tmp> ...`, observed exit 0) in [mise.toml](mise.toml) gate `[08]` (keeping `zirbana-tests` independent of `node_modules` in `.claude/tools/check.sh`).

### F5 — `structure` — [tests/src/resources.rs:23-26, 219-258](tests/src/resources.rs#L23-L26)
`portfolio_file_types_...` builds `variables` from `zirbana_catalog::interface(category).properties` (tautological coupling; hid missing `RETENTION` on `Stream`), five `path()` refusal tests repeat identical `placed` + `assert_matches!` bodies instead of `#[rstest]` tables, and port bounds / nested `rootDir` chains lack `proptest!`.

Replace `interface(category).properties` at `:24` with explicit spec property slices ([DESIGN.md:203-213,1564](docs/DESIGN.md#L203-L213)), merge the `Roots` and `Unread` refusals into two `#[rstest]` tables, and add a `proptest!` over valid/invalid port strings and nested `rootDir` chains. ([.config/nextest.toml](.config/nextest.toml) needs no change; `.ts` goldens over `insta` `.snap` stay so gate `[08]` type-checks them directly.)

## 4. Faults of Production Code

1. [crates/codegen/src/typescript/resources.rs:258-262](crates/codegen/src/typescript/resources.rs#L258-L262) — `seen.push(base.clone())` is never popped after `rooted(...)` returns, so an acyclic diamond `extends` (`tsconfig.json -> ["./a.json","./b.json"]`, both -> `"./common.json"` with no `rootDir` in `b.json`/`common.json`) fails `Err(CodegenError::Circular { config: "/repo/apps/portfolio/common.json" })` (observed: `probe_diamond_extends_real`, `probe_diamond_extends_no_rootdir` FAILED). Fix: `seen.pop()` after `rooted(...)`.
2. [crates/codegen/src/typescript/resources.rs:231-286](crates/codegen/src/typescript/resources.rs#L231-L286) — `folder` is never normalized while every `root` is normalized via `normalize_lexically()`, so `path(Path::new("/repo/x/../apps/portfolio"), ...)` with `rootDir: "./src"` fails `Err(CodegenError::Roots { root: "/repo/apps/portfolio/src", place: "/repo/x/../apps/portfolio" })` (observed: `probe_unnormalized_folder_with_dotdot` FAILED). Fix: normalize `folder` at entry.
3. [crates/codegen/src/typescript/resources.rs:170,186](crates/codegen/src/typescript/resources.rs#L170) — `if every.is_empty()` checks fields rather than `records.is_empty() && settings.is_empty()`, so an `App` with a zero-variable `Need` (e.g., `Category::ReverseProxy`) emits `export interface Resources { readonly proxy: ReverseProxy; }` beside `export const resources = (): Resources => ({});`, failing TS2741 (observed: `probe_need_with_no_variables` FAILED); literal-only `every` likewise emits unused `env`/`read`/`refused`.
4. [crates/codegen/src/typescript/resources.rs:235](crates/codegen/src/typescript/resources.rs#L235) — `parse_to_serde_value::<Config>("", ...)` rejects an empty `tsconfig.json` with `CodegenError::Config` (`invalid type: unit value, expected struct Config`, observed: `probe_empty_tsconfig` FAILED), while `pnpm exec tsc --showConfig -p empty.json` exits 0 (`{"compilerOptions":{}}`). Fix: parse `Option<Config>` and `.unwrap_or_default()`.
5. [crates/catalog/src/lib.rs:67-83,117,123](crates/catalog/src/lib.rs#L67-L83) — `Property` lacks `Retention` and `interface(Category::Stream)` returns `[Store, Url, Name]`, contradicting [DESIGN.md:212,1564,1701,1772](docs/DESIGN.md#L1564) (`[333]`, `[470]`, `[541]`).

---

- **Changes**: Read-only review; changed no repository file.
- **Breaks before and after**: Read-only review; 23 production/golden breaks and 7 probes ran in `SCRATCH/agents/tests-8ac6833/check` (deleted on exit) with all results in sections 2–4.
- **Decisions / Open rows amended**: None written.
- **Spec contradictions**: [docs/DESIGN.md:212,1564,1701,1772](docs/DESIGN.md#L1564) (`[333]`, `[470]`, `[541]`) vs [crates/catalog/src/lib.rs:67-83,117,123](crates/catalog/src/lib.rs#L67-L83) and [tests/fixtures/portfolio/resources.ts:58-62,115](tests/fixtures/portfolio/resources.ts#L58-L62); [docs/DESIGN.md:1575](docs/DESIGN.md#L1575) (`[344]`) and [docs/SHAPE.md:454](docs/SHAPE.md#L454) (single `tsconfig.json`) vs [crates/codegen/src/typescript/resources.rs:265-272](crates/codegen/src/typescript/resources.rs#L265-L272) (every `tsconfig*.json` per [phase-06-plan.md:407](docs/research/phase-06-plan.md#L407); [STANDARD.md:218](docs/STANDARD.md#L218) row `[119]` now tracks editor watching); [docs/DESIGN.md:1607](docs/DESIGN.md#L1607) (`[376]`) worker-binding golden check awaits `@zirbana/worker` (track W3).
- **Unverified**: Bun 1.4.5 and Deno 2.9.8 execution of the goldens (`node` alone was run) — settled by running `bun -e` and `deno eval --allow-env='ZIRBANA_*'` over [tests/fixtures/portfolio/resources.ts](tests/fixtures/portfolio/resources.ts) and [tests/fixtures/resources-process.ts](tests/fixtures/resources-process.ts).

