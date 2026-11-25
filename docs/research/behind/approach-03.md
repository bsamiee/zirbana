BASE: ebbb403

# Approach Audit: Phase [03] — The Shapes

Scope: `docs/STANDARD.md` section 06 phase `[03]` at `ebbb403` — (1) document decode, (2) member/vendor option and slot ownership, and (3) interface description derivation (`schemars` -> `zirbana.schema.json` -> `crates/codegen/src/description.rs` -> `xtask/src/lib.rs`). Written to [report.md](file:///private/tmp/claude-501/-Users-bardiasamiee-Developer-zirbana/886614f8-167d-45a6-86c0-14852d122e40/scratchpad/agents/investigate-approach-03/report.md).

## Standing Unlanded `docs/research/behind/` Findings

Recorded earlier and not repeated here:
- `foundation.md` (`b9c39e9`): `1.2` (data-driven kernel builders, owner choice); `1.9` (`genco` control-char escaping, mitigated for schema literals at `crates/codegen/src/description.rs:222-224`). Landed by `ebbb403`: `1.1` (`[526]`), `1.3`, `1.5`. Unverified #2, #5, #6 are settled below (`F1`, `F9`, `F10`).
- `crates-and-language.md`: `C1` (`derive_more::TryUnwrap` in `codegen`). Landed: `D1`–`D3`, `R1`.
- `structure.md`: `F4` (move `document::read` to `types`), `F12` (split `crates/codegen/src/description.rs`, 767L).
- `product.md`: `F1` (`Part::Kv`), `F2` (`resolver` drops `Objects`/`Queue.retention`/`Postgres.structure`/`Process.replicas`), `F6` (`resolver` hardcodes `offered()`/`membered()`), `F8` (`App.needs` process ref).
- `guidance-and-repository.md` row 13: `Queue::Stated` silent `null` (`STANDARD.md:239` row `[190]`).
- `decisions-to-write.md:8`: already landed (`Instance.keep` is `Option<Keep>` at `crates/document/src/environment.rs:154`, checked at `crates/resolver/src/parts.rs:101`).

---

## 1. Findings (Ranked by What Each Removes or Completes)

### `F1` — `reduction`, `depth`, `decision` — Replace `Object<T>`, `Word<T>`, 44 field annotations, `providers`'s `serde_with`, and 3 hand-written `Tagged` decoders with a global `Strict<D>` `Deserializer`

- **Bears on**: `crates/types/src/{tagged.rs:61-132,keep.rs:27-46,75-83,214,239-301}`, `crates/document/src/{document.rs:47-61,83-92,account.rs:26,41-98,app.rs:45,224-307,environment.rs:33-83,138,152,221,local.rs:21-28,41,78,92,104-134,202-230}`, `crates/catalog/src/{bases.rs:17-26,relational_database/postgres.rs:56}`, `crates/providers/{Cargo.toml:11,src/github.rs:16-20}`, `crates/store/src/record.rs:87-95`; `docs/DESIGN.md:1757` (`[526]`); `docs/STANDARD.md:211` (`[113]`); `docs/research/behind/foundation.md:172` (Unverified #2).
- **What is wrong**: Enforcing object-only structs and string-only unit variants per field spreads 44 `#[serde_as]` annotations across 4 crates, pulls `serde_with` into `providers`, forces 3 manual `Tagged` decoders (`Lifetime`/`Expiring`, `Binary`/`Upload`, `Setting`/`SettingTag`) because `serde_json-1.0.154/src/de.rs:2074-2082` accepts `{"word": null}` for derived unit variants, and already leaked into `crates/store/src/record.rs:87-95` — scratch run on `ebbb403` proved `zirbana_store::record::decoded(br"[{}]")` returns `Ok(Record { instances: {} })`.
- **Peers & verification**: `biomejs/biome@caaa90bc8307:crates/biome_deserialize/src/json.rs:1-35` and `oxidecomputer/dropshot@593a32553ce7:dropshot/src/schema_util.rs:1-30` enforce wire-representation rules once at the format boundary rather than per field. Verified in a full scratch copy of `ebbb403`: `cargo clippy -p zirbana-types -p zirbana-providers -p zirbana-catalog -p zirbana-document -p xtask --all-targets -- -D warnings` exited `0`; `cargo run -p xtask -- check` exited `0` (byte-for-byte identical `zirbana.schema.json` and TS/Python); `cargo test -p zirbana-tests --lib` ran `2208 passed; 25 failed` — 1 `metrics.snap`, 1 error-prefix check (`apps::second_key_of_a_value_with_forms_is_refused_by_what_the_value_expects::case_3_one_form_of_a_setting_twice`, now `"invalid length 2, expected one tagged variant"`), and 23 uniform path shifts where map-encoded unit variants or bare-word newtype variants refuse one segment deeper (`local.docker.start.login`, `apps[0].settings.logLevel.secret`, `account.network.tailscale.tailnet`, `local.daemons[0].binary.file`), matching `[526]` (`capacity.ssh`).
- **Caveat**: `Strict<D>` adds ~190 formatted lines in `crates/types/src/tagged.rs` while deleting ~106 lines across `document` (-99L), `providers` (-6L, -1 dep), and `catalog` (-1L) plus `Expiring`/`Upload`/`SettingTag` and `DeserializeAs` bounds on `Keep` and `Daemon` (~+90 net LOC in exchange for eliminating forgotten `Object`/`Word` bugs globally, including `store::Record` with `structure.md` `F4`).
- **Change**:
  1. Replace `Object<T>` and `Word<T>` (`crates/types/src/tagged.rs:61-132`) with `pub struct Strict<D>(pub D);`:
     ```rust
     fn deserialize_struct<V>(self, _name: &'static str, _fields: &'static [&'static str], visitor: V) -> Result<V::Value, D::Error>
     where V: Visitor<'de> { self.0.deserialize_map(StrictVisitor(visitor)) }

     fn deserialize_enum<V>(self, _name: &'static str, _variants: &'static [&'static str], visitor: V) -> Result<V::Value, D::Error>
     where V: Visitor<'de> { self.0.deserialize_any(StrictEnumVisitor(visitor)) }
     ```
     `StrictVisitor` forwards primitives and re-wraps `visit_some`, `visit_newtype_struct`, `visit_seq`, `visit_map`. `StrictEnumVisitor::visit_str`/`visit_borrowed_str`/`visit_string` delegates to `v.into_deserializer()`; `visit_map` decodes via `StrictMapEnum(&mut map)` and rejects any trailing key via `map.next_key::<IgnoredAny>()?.map_or(Ok(value), |_| Err(A::Error::invalid_length(2, &"one tagged variant")))`. `StrictMapEnum::unit_variant` returns `Err(A::Error::invalid_type(Unexpected::Map, &"a bare word"))`; payload variant hooks re-wrap in `Strict` (`struct_variant` via `deserialize_map`).
  2. In `crates/document/src/document.rs:87` (and `crates/store/src/record.rs:90`), wrap `&mut json`:
     `T::deserialize(serde_path_to_error::Deserializer::new(Strict(&mut json), &mut track))?`
  3. Delete all `Object<...>`/`Word<...>` annotations and `DeserializeAs` bounds across `types`, `document`, `catalog`, `providers`; remove `serde_with.workspace = true` from `crates/providers/Cargo.toml:11`.
  4. Derive `Deserialize` on `Lifetime` (`keep.rs:236`, `#[serde(rename_all = "lowercase", deny_unknown_fields)]`, deleting `Expiring`/`Tagged`/`Deserialize`), `Binary` (`local.rs:200`, `#[serde(rename_all = "lowercase")]`, deleting `Upload`/`Tagged`), and `Setting` (`app.rs:172`, `#[serde(rename_all = "lowercase")]` + `#[serde(rename = "setting")] Plain(String)`, deleting `SettingTag`/`Tagged`).
  5. Replace `#[serde(untagged)]` on `Attempts` (`keep.rs:75-83`, which buffers through `Content` bypassing `Strict`) with a 12-line `Visitor` handling `"unlimited"` and `NonZero<u32>`.
  6. Update the 23 variant-path expectations in `tests/src/{apps,environments,local,vendors}.rs` and `apps.rs:545`.

### `F2` — `fault`, `structure` — Move `Objects` and `Queue` from `crates/document` to `crates/catalog`

- **Bears on**: `crates/document/src/{app.rs:125-169,lib.rs:11}`, `crates/catalog/src/{object_storage.rs:1-3,lib.rs:22-23}`; `docs/DESIGN.md:1357,1695,1762` (`[126]`, `[464]`, `[531]`).
- **What is wrong**: `Objects` and `Queue` sit in `document` above `catalog` and `providers` while `crates/catalog/src/object_storage.rs` is a 3-line stub, blocking `seaweedfs` and `providers::{cloudflare,backblaze}` from taking `Objects` as typed input or owning decision `[531]`'s R2-unsupported field rules, contradicting `[126]` ("option types stay in their owner's file").
- **Peers**: `astral-sh/uv@e3e7c1eacb98:crates/uv-settings/Cargo.toml:53-64` and `biomejs/biome@caaa90bc8307:crates/biome_rule_options/src/lib.rs` place domain option structs in leaf domain crates below root config.
- **Structural cost**: Moves 2 structs + 1 helper (`Objects` -> `catalog/src/object_storage.rs`, `Queue` + `Stated` -> `catalog/src/queue.rs`); re-exporting `pub use zirbana_catalog::{Objects, Queue};` from `document/src/lib.rs` avoids external reader churn (4 files if imported directly: `resolver/src/parts.rs`, `tests/src/{apps,catalog,placement}.rs`); zero new crate edges or build-time cost.
- **Change**: Move `Objects` (`app.rs:125-138`) to `crates/catalog/src/object_storage.rs`, move `Queue`/`Stated`/`Deserialize` (`app.rs:140-169`) to `crates/catalog/src/queue.rs` (putting future `Stream` options of row `[189]` in `crates/catalog/src/stream.rs`), re-export both in `crates/catalog/src/lib.rs:23`, and import them in `crates/document/src/app.rs:18`.

### `F3` — `structure`, `decision` — Move pure-vendor slot enums to `crates/providers` and pure-catalog slot enums to `crates/catalog`, with `Category` in `crates/types`

- **Bears on**: `crates/document/src/{account.rs:48-123,environment.rs:158-169}`, `crates/catalog/src/lib.rs:28-36`, `crates/providers/src/lib.rs:6-10`, `crates/resolver/src/lib.rs:50-62`; `docs/DESIGN.md:1357` (`[126]`); `docs/ARCHITECTURE.md:516` (rule `[03]`).
- **What is wrong**: `crates/providers` holds zero functions and no `tailscale.rs`, while `document/src/account.rs:48-123` owns all 6 pure-vendor enums (`Repository`, `Zone`, `Network`, `Secrets`, `Bucket`, `Form`) and duplicates `catalog::Member` (`account.rs:119`) and `Part` (`environment.rs:160`, missing `Kv` per `product.md` `F1`), forcing `resolver/src/lib.rs:51-62` to hardcode `offered()`/`membered()` (`product.md` `F6`) so every new vendor or member edits three crates against rule `[03]`.
- **Peers**: `oxidecomputer/omicron@0d3e93096828:nexus/types/src/lib.rs` and `astral-sh/uv@e3e7c1eacb98:crates/uv-settings/Cargo.toml:53-64` place shared discriminant enums in the leaf types crate so domain crates own closed dispatch enums and capability queries.
- **Structural cost**: Moves `Category` (6 fieldless variants) to `crates/types/src/identity.rs` (4 reader crates); moves `Repository`, `Zone` (`Zone::id`), `Network` (plus `providers/src/tailscale.rs`), `Secrets`, `Bucket` (`Bucket::form`), `Form` (`Form::category`) to `crates/providers/src/lib.rs` (5 external reader files: `document/src/{account,environment,lib}.rs`, `resolver/src/{lib,parts,processes}.rs`, `tests/src/{placement,vendors}.rs`); moves `Part` and override `Member` (`Member::served`) to `crates/catalog/src/lib.rs` (4 reader files); `Capacity` stays in `document` (joins `Ssh` + `hetzner::Server`). Zero new edges from `providers`/`catalog` (both already use `types`; `resolver` adds `providers` per `product.md` `F6`); negligible compile impact.
- **Change**: Move `Category` to `zirbana-types`, move the 6 vendor enums + methods to `zirbana-providers` (adding `derive_more.workspace = true` to `crates/providers/Cargo.toml`), move `Part` and override `Member` to `zirbana-catalog`, delete `offered()`/`membered()` from `crates/resolver/src/lib.rs:50-62`, and amend `[126]`.

### `F4` — `fault` — Fix three schema-vs-decode contradictions in `zirbana.schema.json` (`Postgres.structure`, `Queue`, `Serve::Shared`)

- **Bears on**: `crates/catalog/src/relational_database/postgres.rs:28,44` (`zirbana.schema.json:1691-1701`), `crates/document/src/app.rs:140-169` (`zirbana.schema.json:1762-1779`), `crates/document/src/environment.rs:178-179,195-202` (`zirbana.schema.json:1245-1266`, `packages/javascript/zirbana/src/generated/zirbana.ts:797-801,910-921`, `packages/python/zirbana/python/zirbana/_generated/__init__.py:766,854-863`).
- **What is wrong**: Three fields emit JSON Schema that contradicts `document::decoded` (each verified in scratch run `probe_schema_drift`):
  1. `Postgres.structure` (`postgres.rs:28,44`) omits `{"type": "null"}`, though `decoded()` accepts `{"postgres":{"structure":null}}` (`postgres_structure_null_accepted ... ok`).
  2. `Queue` (`app.rs:141-148`) emits neither `required` nor `minProperties: 1`, validating `{"queue":{}}`, which `Queue::deserialize` (`app.rs:163`) refuses (`queue_empty_refused ... ok`: `invalid length 0`).
  3. `Serve::Shared(#[schemars(with = "Queue")] Name)` (`environment.rs:179`) reuses `Queue` (optional `name`), so `zirbana.schema.json` and TS/Python accept `{"queue":{"retention":"3d"}}` and `{"queue":{}}` in `serves`, which `environment.rs:198` refuses (`serve_queue_without_name_refused ... ok`: `missing field 'name'`). Because definitions pass one `const uploads = queue('uploads', { retention: '7d' })` to both `needs` and `serves` (`tests/fixtures/environment-production/document.json:37`), `retention` must remain accepted on `Serve::Shared`.
- **Peers**: `oxidecomputer/dropshot@593a32553ce7:dropshot/src/schema_util.rs:25-30` and `astral-sh/uv@e3e7c1eacb98:crates/uv-dev/src/generate_json_schema.rs:16-27` derive schema from the exact deserialized constraints.
- **Change**:
  1. `postgres.rs:44`: `json_schema!({ "anyOf": [{ "type": "string" }, generator.subschema_for::<Structure>(), { "type": "null" }] })` (`description.rs:232` strips `Shape::Null`, keeping TS/Python identical).
  2. `Queue` (`app.rs:141`): attach a transform inserting `"minProperties": 1` (paired with row `[190]`'s `unwrap_or_skip`).
  3. `Serve::Shared` (`environment.rs:178-179`): define schema struct `SharedQueue { pub name: Name, pub retention: Option<Duration> }`, use `Shared(#[schemars(with = "SharedQueue")] Name)`, and update `crates/codegen/src/{typescript,python}/builders.rs` so the positional-argument overload of a `worded` builder (`queue(name, options?)`) types that positional field as required in its return type (`{ readonly queue: { readonly name: string; readonly retention?: Duration } }`).

### `F5` — `depth`, `reduction` — Typed `schemars::transform::Transform` `Role` in `types` replacing 32 untyped `x-zirbana` JSON literals

- **Bears on**: 32 `#[schemars(extend("x-zirbana" = ...))]` attributes across `crates/{types,catalog,document,providers}/src/*.rs`, `crates/document/src/app.rs:117-122`, `crates/codegen/src/description.rs:147-171`; `docs/STANDARD.md:240` (`[191]`).
- **What is wrong**: Every `x-zirbana` annotation is raw untyped JSON with no compile-time check against `codegen`'s `Role` (`description.rs:149-162`), and row `[191]` (decision `[531]`) adds an 8th untyped extension. `schemars_derive-1.2.3/src/attr/mod.rs:34,140-157,238-242` supports `#[schemars(transform = <expr>)]` on structs, enum variants, and fields.
- **Peers & verification**: `oxidecomputer/typify@8a854e3184cf:typify-impl/src/rust_extension.rs:9-30` models custom `x-rust-type` extensions as a typed serde struct; `GREsau/schemars@4791bb735255` v1.0 provides `schemars::transform::Transform` for typed schema mutations. Verified in scratch build `schema-trial`: `#[derive(Debug, Serialize)] pub enum Role` implementing `Transform` compiles on structs (`Document`), fields (`Document.schema`), and variants (`Lifetime::Ephemeral`), passing `xtask check` (exit `0`, byte-for-byte identical `zirbana.schema.json`) and `clippy -D warnings` (exit `0`).
- **Change**: Move `Role` and `Fill` (`Serialize + Deserialize`) to `zirbana-types` (`ARCHITECTURE.md:504` already grants `codegen` access to `types`), implement `schemars::transform::Transform` for `Role`, replace all 32 `extend("x-zirbana" = ...)` literals with `#[schemars(transform = Role::...)]`, add `zirbana-types.workspace = true` to `crates/codegen/Cargo.toml`, and delete duplicate `Role`/`Fill` from `description.rs:147-171`. Row `[191]` / `[531]` then adds one compiler-checked variant.

### `F6` — `reduction` — Inline `JsonSchema` on the 7 `#[nutype]` string types to delete 15 `#[schemars(with = ...)]` overrides

- **Bears on**: `crates/types/src/{identity.rs:19,38,44,57,76,161,keep.rs:201}`, `crates/document/src/{app.rs:37,42,47,71,79,131,144,document.rs:44,environment.rs:104,239,242,280}`, `crates/catalog/src/bases.rs:45,65,87`.
- **What is wrong**: Because `nutype-0.8.0/Cargo.toml:49` supports only `schemars08`, `Name`, `Domain`, `Host`, `Origin`, `Key`, `HttpPath`, and `Reference` lack `JsonSchema`, forcing 15 `#[schemars(with = "String" | "Option<String>" | "BTreeMap<String, ...>")]` field overrides even though `Duration`/`Days`/`Size`/`Http`/`Id`/`ZoneId` implement `JsonSchema` once on the type and `schemars-1.2.3/src/json_schema_impls/maps.rs:52,107` emits identical `"additionalProperties"` when the key schema is inline `"string"`.
- **Peers & verification**: `rust-lang/cargo@df742db36461:crates/cargo-util-schemas/Cargo.toml:12` and `astral-sh/uv@e3e7c1eacb98:crates/uv-settings/Cargo.toml:55-63` implement `JsonSchema` once per validated newtype. Verified in `schema-trial`: a 9-line `string_schema!` macro on all 7 types with all 15 overrides deleted passed `xtask check` (exit `0`, byte-for-byte identical `zirbana.schema.json`) and `clippy -D warnings` (exit `0`).
- **Change**: Add `string_schema!` (`inline_schema() -> true`, `schema_name() -> Cow::Borrowed("string")`, `json_schema(g) -> String::json_schema(g)`) for the 6 `types` newtypes and `Reference`, and delete all 15 field overrides (keeping `with = "Option<Vec<Origin>>"` only where `NEVec` lacks `JsonSchema`).

### `F7` — `cost`, `tooling` — Gate `schemars` behind an optional `schema` feature enabled only by `xtask`

- **Bears on**: `crates/{types,providers,catalog,document}/Cargo.toml`, `xtask/Cargo.toml:15`, `mise.toml`, `docs/STANDARD.md:219` (`[156]`).
- **What is wrong**: Only `xtask/src/lib.rs:70` and `xtask/tests/check.rs:60` call `schemars::schema_for!`, yet unconditional `schemars` dependencies pull 6 otherwise-unused crates (`schemars`, `schemars_derive`, `serde_derive_internals`, `dyn-clone`, `ref-cast`, `ref-cast-impl`, verified via `cargo tree -p zirbana --edges normal -i ...`) and expand ~50 `JsonSchema` derives into every `zirbana` CLI and test build.
- **Peers**: `astral-sh/uv@e3e7c1eacb98:crates/uv-settings/Cargo.toml:45,53-64`, `astral-sh/ruff@96c09ab6e37c:crates/ruff_workspace/Cargo.toml:49,67-74`, `biomejs/biome@caaa90bc8307:crates/biome_configuration/Cargo.toml:49,90`, and `rust-lang/cargo@df742db36461:crates/cargo-util-schemas/Cargo.toml:12,36` all gate `schemars` behind an optional feature enabled only by schema tooling.
- **Caveat**: Requires `#[cfg_attr(feature = "schema", ...)]` on schema derives/attributes and retains `--all-features` on workspace checks in `mise.toml` (amending row `[156]`).
- **Change**: Make `schemars = { workspace = true, optional = true }` in `crates/{types,providers,catalog,document}/Cargo.toml` under `[features] schema = [...]` propagating to `zirbana-types/schema`, and set `zirbana-document = { workspace = true, features = ["schema"] }` in `xtask/Cargo.toml`.

### `F8` — `reduction`, `depth` — Parse `Description` once in `codegen` and remove `core::ptr::eq`

- **Bears on**: `xtask/src/lib.rs:70-76`, `crates/codegen/src/{lib.rs:4-8,description.rs:4,471,487,682-683,706-711,typescript/builders.rs:18-20,python/builders.rs:60-64}`.
- **What is wrong**: `xtask/src/lib.rs:70-76` passes `&Value` to each language generator and `description::read` deserializes `description` twice (`description.rs:682-683`), decoding and validating `zirbana.schema.json` 4 times today (6 once C# lands), while `description.rs:708` matches `Role::Key` maps across passes by memory address (`ptr::eq(*other, *map)`).
- **Peers**: `oxidecomputer/progenitor@976ae6262522:progenitor-impl/src/lib.rs:90,393-420` builds one finalized `TypeSpace` for all emitters; `pulumi/pulumi@783a0060186b:pkg/codegen/schema/schema.go` binds `PackageSpec` once for every language generator.
- **Change**: Export `Description` and `Description::read(&Value)` from `zirbana_codegen`, pass `&Description<'_>` to `typescript::builders::modules` and `python::builders::modules`, parse once in `xtask/src/lib.rs:71`, and key `served`/`near` (`description.rs:655-711`) by `(&'description str, &'description str)` (`(shape, field)`), deleting `use core::ptr;` and `ptr::eq`.

### `F9` — `refused` — `musli = "=0.2.1"` (`features = ["json"]`)

- **Bears on**: `docs/research/behind/foundation.md:175` (Unverified #5).
- **Refusal fact**: Scratch probe `alt-decoders` (`musli 0.2.1`, `features = ["json"]`) refuses arrays for structs and `{"login": null}` for fieldless enums, but (1) fails to decode mixed-enum unit variant `"ephemeral"` (requires `{"ephemeral": {}}`), (2) silently accepts unknown fields (`{"docker":{"oops":1}}` -> `Ok`), (3) emits no field path (`"Expected a digit, but found '\"'"`), and (4) lacks `name_all = "lowercase"`.

### `F10` — `refused` — `facet = "=0.50.0-rc.7"` + `facet-json` + `facet-json-schema`

- **Bears on**: `docs/research/behind/foundation.md:176` (Unverified #6).
- **Refusal fact**: Scratch probe `alt-decoders` (`facet 0.50.0-rc.7`) keeps paths (`failed to parse "bad" as u16 at docker.cpus`), refuses arrays for structs and `{"login": null}`, and compiles `adt_const_params`, but still (1) accepts `{"docker": null}` as `Docker::default()`, (2) accepts `{"login": {}}` and `{"ephemeral": {}}` for unit variants, (3) overwrites duplicate map keys (`{"a":1,"a":2}` -> `{"a":2}`), (4) fails to compile `#![feature(default_field_values)]` (`E0229`/`E0658`), and (5) `facet-json-schema-0.50.0-rc.7/src/lib.rs:38,204` has a closed `JsonSchema` struct with no `x-zirbana`, no `$defs`/`$ref`, and no `minItems`.

### `F11` — `refused` — Multi-error JSON AST deserializer (`biome_deserialize` pattern)

- **Bears on**: `crates/document/src/document.rs:64-105`.
- **Refusal fact**: `biomejs/biome@caaa90bc8307:crates/biome_deserialize/src/json.rs:1-35` parses CSTs for hand-edited `biome.json`. Zirbana's `document.json` is machine-emitted by typed TS/Python/C# definitions (`[26]`), whose type checkers already report all static errors in one pass, and `document::decoded` already collects every cross-field refusal in `NEVec<Refusal>`.

### `F12` — `refused` — Replace `#[serde(try_from = "Span")]` or remove the 6 remaining `Tagged` impls

- **Bears on**: `crates/types/src/{measure.rs:18,48,tagged.rs:12-58}`.
- **Refusal fact**: `jiff 1.0.3` touches only `timestamp.rs` and `util/b.rs` (`span.rs` unchanged), and `tests/src/apps.rs:342-350` asserts canonical jiff formatting from `Days::try_from(Span)`. After `F1`, the 6 remaining `Tagged` impls (`Source`, `Request`, `Serve`, `Target`, `Ready`, `Structure`) represent genuinely non-standard unions where `#[serde(untagged)]` buffers into `Content` (`serde_derive-1.0.229/src/de/enum_.rs`) and loses exact field paths.

---

## 2. Findings Grouped by Consumer Set

- **Group A — Strict decoding (`types`, `document`, `catalog`, `providers`, `store`, `tests`)**: `F1` (pairs with `structure.md` `F4`).
- **Group B — Option & slot ownership (`types`, `catalog`, `providers`, `document`, `resolver`, `tests`)**: `F2` + `F3` (pairs with `product.md` `F1`, `F6`).
- **Group C — Description derivation & schema parity (`types`, `catalog`, `document`, `providers`, `codegen`, `xtask`, `zirbana.schema.json`, generated TS/Python)**: `F4` + `F5` + `F6` + `F8` (pairs with row `[191]` / `[531]` and `structure.md` `F12`).
- **Group D — Build-graph feature gate (`crates/{types,providers,catalog,document}/Cargo.toml`, `xtask/Cargo.toml`, `mise.toml`)**: `F7` (pairs with row `[156]`).
- **Group E — Refusals (no code change)**: `F9`–`F12`.

---

## Closing Summary

- **What changed and why**: Read-only audit at `ebbb403`; no repository file changed. Alternatives tried and rejected: `musli` JSON (breaks mixed-enum bare words, accepts unknown fields, drops paths, lacks lowercase rename), `facet` + `facet-json` + `facet-json-schema` (accepts `null` structs, `{}` unit variants, and duplicate map keys; fails on `default_field_values`; lacks `x-zirbana`, `$defs`, and `minItems`), a `biome_deserialize`-style AST deserializer (unneeded for machine-emitted JSON), and deriving the remaining custom wire unions (`Source`, `Request`, `Serve`, `Target`, `Ready`, `Structure`) where `#[serde(untagged)]` drops field paths.
- **Breaks before and after**: None (read-only audit).
- **Decisions amended and `docs/STANDARD.md` section 08 rows closed or changed**:
  - `docs/DESIGN.md:1357` (`[126]`, amended by `F2`, `F3`):
    `| [126] | A slot taking a vendor's values is a closed enum in crate providers, and one taking a catalog's values or options sits in crate catalog, each tagged per decision [101] over Category in crate types; only Capacity (joining document::Ssh and hetzner::Server) sits in crate document | Preserves closed-enum path tracking and duplicate-tag checks while honoring ARCHITECTURE.md rule [03] |`
  - `docs/DESIGN.md:1757` (`[526]`, amended by `F1`):
    `| [526] | Every enum decodes through serde's derive under Strict<D>, which refuses arrays for named-field structs and map-encoded unit variants globally; a refused form or word sits at the variant's own path (capacity.ssh, local.docker.start.login), one segment past its field | Removes Object/Word wrappers and manual unit-variant Tagged decoders with uniform path depth |`
  - `docs/STANDARD.md:211` (`[113]`, updated by `F1`):
    `| [113] | Rasm's single_reader lint names document::read under --all-targets, where a test harness supplies main (the manual unit-variant tagged decoders closed by Strict<D>) | Rasm for the lint |`
  - `docs/STANDARD.md:219` (`[156]`, updated if `F7` lands): drop "`--all-features` dropped, since no crate declares a feature" once `schema` exists.
  - `docs/STANDARD.md:240` (`[191]`, enabled by `F5`): `Role` in `zirbana-types` owns decision `[531]`'s supported-forms extension.
  - `docs/research/behind/foundation.md:172,175,176`: Unverified #2, #5, #6 settled (`F1`, `F9`, `F10`).
- **Spec lines contradicted at `ebbb403`**:
  - `docs/DESIGN.md:1357` (`[126]`) contradicted by `crates/document/src/app.rs:128,143` (`Objects`/`Queue` in `document`).
  - `docs/ARCHITECTURE.md:516` (rule `[03]`) contradicted by `crates/document/src/account.rs:50-123` and `crates/resolver/src/lib.rs:51-62`.
  - `zirbana.schema.json:1691-1701`, `1762-1779`, `1245-1266` contradicted by `crates/catalog/src/relational_database/postgres.rs:28-29`, `crates/document/src/app.rs:163`, and `crates/document/src/environment.rs:198`.
- **Unverified**:
  - `Unverified:` full compile and test pass for Group B (`F2` + `F3`), settled by applying `F2` + `F3` in a scratch copy and running `cargo nextest run --workspace && cargo run -p xtask -- check`.
  - `Unverified:` release compile-time and binary-size delta of `F7`, settled by `cargo build --release -p zirbana --timings` before and after gating `schemars` in a scratch copy.
  - `Unverified:` TS and Python type-checker acceptance of `queue('uploads', { retention: '7d' })` and rejection of `queue({ retention: '3d' })` in `instance(..., { serves: [...] })` under `F4`, settled by `cargo run -p xtask -- write && pnpm --dir packages/javascript/zirbana exec tsc --noEmit && uv run --directory packages/python/zirbana ty check` in a scratch copy.

