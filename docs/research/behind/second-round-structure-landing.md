BASE: `01a8f6b` — target `bc34837` (parent `c45b8f5`).

**Verdict: fix.** The two ownership moves and the removed dependency edge stand. The exact-wrapper enforcement now at BASE is stronger than the proposed grants in `bc34837`. The remaining fixes concern complete-input decoding, a lost census test, and the distinction between the present and intended crate graph.

## 1. Findings

### F1 — fault · omitted-caveat

`crates/cli/src/commands/emit.rs:62–71`

The source-location reader does not verify that it consumed the complete generated `written.json` document, contrary to its comment that a file which spells no list of sites names no line.

The landing report is right that `read` is unsuitable here because its contract is an object, whereas the source map's root is a list. But that does not justify retaining a partial-input decoder.

At the pinned releases:

- `serde_path_to_error` 0.1.20, `src/de.rs:10–24`, delegates to the requested type's deserializer and returns immediately.
- `serde_json` 1.0.154, `src/de.rs:143–152`, provides `end` to verify that no non-whitespace input remains.
- `types/src/tagged.rs:107–108` already uses the correct parse-then-end sequence.

Change the existing closure body, leaving its missing-map fallback and list shape unchanged:

```rust
let mut json = serde_json::Deserializer::from_slice(&placed);
let sites = serde_path_to_error::deserialize::<
    _,
    Vec<(Vec<Value>, PathBuf, NonZero<u32>)>,
>(&mut json)
.map_err(serde_path_to_error::Error::into_inner)?;
json.end()?;
Ok(sites)
```

Test the reader with a valid source map and a corrupt map. The latter must produce a refusal without an associated source location.

This needs no second general-purpose decoder. The restriction at `clippy.toml:166` bans the convenience function, not the deserializer's constructor or its `end` method.

The omission predates `bc34837` and remains at BASE. It is not a regression introduced by moving `read`.

### F2 — fault · tame-landing

`tests/src/metrics.rs:90–94,136–151,347`

The combined landing removed the only dedicated assertion that an unparsable Rust source fails the census, without replacing it with one at the walking interface.

`git show bc34837 -- tests/src/metrics.rs` deletes `unparsable_file_is_refused_in_place_of_counted`. The test for a malformed ignore file covers a different failure. The surviving census on well-formed workspace source cannot distinguish an implementation that silently drops files it cannot parse.

The original structural report's statement that no test was deleted applies to its own patch, not the combined commit.

Replace the deleted test at the walk boundary, where it also asserts the filename attached to the parser error:

```rust
#[test]
fn walk_refuses_a_rust_file_it_cannot_parse() -> Result<(), MetricsError> {
    let root = tempfile::tempdir()?;
    let path = root.path().join("broken.rs");
    fs_err::write(&path, "struct {")?;
    assert_matches!(
        walked(root.path(), Counts::default(), counted),
        Err(MetricsError::Parse { path: found, source })
            if found == path && source.span().start().line == 1
    );
    Ok(())
}
```

This protects the census's handling of the parse result rather than testing `syn` by itself. The proposed test has not been run.

### F3 — structure · self-contradiction

`docs/ARCHITECTURE.md:461,479–507`, `deny.toml:14–17,34–44`

The document describes planned edges as compiler-enforced present edges, although BASE's actual manifest graph deliberately has fewer edges than the diagram.

I enumerated the Cargo manifests from both pinned Git trees, including normal, build, development, and target-specific dependencies. At `bc34837`, the following wrappers had no matching manifest edge:

| Dependency  | Prospective consumers |
| :---------- | :-------------------- |
| `types`     | `codegen`, `executor` |
| `catalog`   | `cli`                 |
| `providers` | `cli`, `resolver`     |
| `store`     | `cli`, `drivers`      |
| `codegen`   | `cli`, `tests`        |
| `worker`    | `tests`, `live-tests` |
| `xtask`     | `xtask`               |

Neither test package actually named the worker in its manifest. The landing's table was a set of prospective permissions, not the exact current graph.

At `01a8f6b`, every wrapper row agrees with its direct manifest readers, and separate resolved-graph tests express worker and xtask isolation. The earlier reason for suppressing `unused-wrapper` warnings no longer holds.

The archived cargo-deny 0.21 source, `bans.rs:274–276`, correctly shows that an empty wrapper list does not allow a crate with zero dependents. The [official wrapper documentation](https://embarkstudios.github.io/cargo-deny/checks/bans/cfg.html#wrappers) confirms that the exception concerns direct dependencies.

The discrepancy is now in the documentation, not a reason to reinstate the stale exemptions.

Replace the opening of section 06.3:

> Which crates may use which in the intended engine. A crate boundary exists where this direction must hold. Cargo builds the declared dependencies; the gate checks their direct edges against deny.toml and the resolved graph against the direction tests. An intended edge not yet in a manifest is not a grant: its wrapper enters when the edge does.

Replace its final bullet:

> No worker crate uses an engine crate or the reverse. The tests package may use both; live-tests may use worker and drivers together for trials against a real store.

The executor, codegen, and CLI bullets should be understood as intended phase shapes, not evidence that those edges already exist.

`1dd4670` correctly removed the drivers-to-resolver diagram edge and closed open row 171.

### F4 — fault · omitted-caveat

`crates/types/src/tagged.rs:101–108`, `crates/document/src/document.rs:64,79–80`

The decoder's error documentation describes a missing key as a root-path error even though a required key missing from a nested object is reported at that object's location.

`serde_path_to_error` 0.1.20, `src/de.rs:394–402,1521–1533`, propagates the active map chain, and `src/lib.rs:163–170` retains the first triggered path. A missing field has no key in the input to attach a path segment to, but the containing object can have a path.

Existing document tests at lines 170–171 exercise root omissions, not the enclosing path of a nested omission.

Replace the error descriptions with:

> The path of the first refused value, or of its containing object for a missing required field; trailing input is refused after the object.

The helper enforces the root shape. It is not a recursive object-shape validator. This distinction preserves intentional array fields and the worker's independently specified wire form under decision 442.

Nested engine records whose schema is object-only still need their typed field adapters. No extra decoder or wire type follows from this finding.

## 2. What stands

### 2.1. Os and crate directions

`crates/types/src/refusal.rs:260–265` and `lib.rs:15` hold and export the shared OS value. Resolver, planner, drivers, CLI and their tests use that type without a resolver re-export.

Moving it to planner would reverse resolver's dependency direction. Keeping it in resolver requires the very dependency removed by this landing.

The supported systems in BRIEF decision 5 are macOS and Linux. This is not a new consumer-visible choice.

The cited [uv platform module](https://github.com/astral-sh/uv/blob/e3e7c1eacb98/crates/uv-platform-tags/src/platform.rs) actually defines its OS enum in the platform crate, outside resolution.

### 2.2. Observation

At BASE, `drivers/src/supervisor.rs:46,69` receives `Daemon<K, Scope>` and examines the scope independently of the resolver's chosen keep parameter.

A separate projection or copying a collection of scopes into the driver would add an adapter at every caller. The generic borrow already removes the type dependency.

### 2.3. One object decoder

`types/src/tagged.rs:75–88,105–108` turns the JSON map into Serde's map-access deserializer while retaining the field tracker.

The pinned serde 1.0.229 `src/core/de/value.rs:1624–1653` forwards struct decoding through map access, not sequence access. The ordinary path-tracking decoder alone does not both require an object and consume all input.

The borrowed lifetime accommodates the session's borrowed representation.

The source moves establish one decoder for the document, store, guest listing, deadline, session, and manifest readers. The store's `Instance` and `Share` conversions preserve their ordered named maps and duplicate detection.

The [Restate workspace manifest](https://github.com/restatedev/restate/blob/d0c6ad2046cd/Cargo.toml) supplies a precedent for a common encoding crate, but does not itself prove this parser contract. Nor does [uv-fs](https://github.com/astral-sh/uv/blob/e3e7c1eacb98/crates/uv-fs/src/lib.rs), which is a precedent for shared filesystem facilities rather than complete JSON parsing.

### 2.4. Executor

At present, executor owns a pure callback runner (`executor/src/lib.rs:13–19`). Folding it into planner would not immediately import a driver or store.

The reason to retain the boundary is its expressly planned execution responsibility, not that the current runner already links I/O.

[Omicron's execution manifest](https://github.com/oxidecomputer/omicron/blob/0d3e93096828/nexus/reconfigurator/execution/Cargo.toml) demonstrates the eventual distinction with its database and client dependencies. A temporary merge would undo that planned boundary and move its callers twice.

### 2.5. Company coverage

The relocation introduces no declaration field, app vocabulary, extra server, limit, or restore point.

A marketplace's developer-machine plan still resolves the same document before the observer takes its host state. A device fleet's growth to many Linux machines does not require the developer's local OS to become a declared app parameter.

Tenant SaaS, AI product, ledger, media, analytics, mobile, shop and developer-platform coverage likewise acquires no new consumer file from these internal moves.

This does not prove remote per-machine selection, vendor forms, or the independent store failure domains in queue-model section 05. The landing neither implements nor changes those contracts.

## 3. Independent trials at BASE

The private copy is an archive of BASE, not the live project checkout. Installed cargo-deny was `0.22.1`.

| Command                                                    | Exit | Result                         |
| :--------------------------------------------------------- | :--- | :----------------------------- |
| `git merge-base --is-ancestor bc34837 01a8f6b`             | 0    | Target is an ancestor of BASE  |
| `cargo metadata --no-deps --offline --format-version 1`    | 0    | 15 workspace members           |
| `cargo metadata --offline --locked --format-version 1`     | 0    | 285 resolved nodes             |
| `cargo fmt --all --check`                                  | 0    | No format differences          |
| `cargo deny --offline --locked check -D warnings bans`     | 0    | `bans ok`                      |
| Same bans check against a separate, stricter configuration | 2    | `error[banned]`, `bans FAILED` |
| Original unchanged configuration, checked again            | 0    | `bans ok`                      |

Independent traversal of the resolved normal/build edges produced these closure sizes, including each root:

| Pure crate | Reachable packages | Reaches into stated effects set |
| :--------- | :----------------- | :------------------------------ |
| Catalog    | 77                 | 0                               |
| Codegen    | 56                 | 0                               |
| Document   | 80                 | 0                               |
| Planner    | 91                 | 0                               |
| Providers  | 67                 | 0                               |
| Resolver   | 81                 | 0                               |
| Types      | 66                 | 0                               |

Drivers' direct graph contains no resolver edge. This is a graph measurement, not evidence that every possible effect in Rust source is impossible.

**Archived verification:** the filed landing checks report zero exits and 2,678 tests passed, none skipped, on its replay of `33af3bb`. I inspected `checks.txt`; its command and summary agree. These are neither fresh checks at `bc34837` nor at `01a8f6b`.

## 4. Changes, breaks, decisions and limits

No repository file, generated artifact, TypeScript, or Python changed during this review.

The independent dependency-gate trial removed a required wrapper in a separate, more restrictive configuration. The gate refused the existing edge; the actual configuration remained unchanged and passed again.

The earlier landing's break ledger reports:

| Behavior                                            | Before | After  |
| :-------------------------------------------------- | :----- | :----- |
| Executor ordering and failure-stop                  | Caught | Caught |
| Object decoder complete-input and root shape        | Caught | Caught |
| Record complete-input                               | Caught | Caught |
| Resolver supervisor mapping                         | Caught | Caught |
| New record, instance, share and session shape cases | Absent | Caught |

Those are historical results. I did not reapply those production mutations or run operational engine/session/live paths. The new dependency-gate trial is recorded separately in `breaks.tsv`; it is not a substitute for them.

No DESIGN decision changes. STANDARD open row 171 is already absent at BASE, following the permission correction and subsequent exact-edge policy. The specification amendment requested is the 06.3 wording in F3.

The current contradictions are `ARCHITECTURE.md:461`, `:479`, `:483`, `:486`, `:496`, `:504–507`, and the decoder documentation sites in F4.

No images were pulled or removed. No guest or host configuration changed. The private build folder was removed, and its absence verified.

**Unverified:** package-level compilation, Clippy, Dylint, rustdoc, generated outputs and Rust test suites at BASE. The supplied private debug dependency directory was empty, and another build was active. No full gate or independent replay of the archived mutation ledger is claimed.

The outstanding non-operational checks include:

- `cargo clippy -p zirbana-types -p zirbana-store -p zirbana-drivers -p zirbana-cli -p zirbana-tests --all-targets`
- Corresponding package-scoped Dylint and rustdoc checks.
- `cargo xtask check`.

**Artifacts:** [report.md](/private/tmp/claude-501/-Users-bardiasamiee-Developer-zirbana/886614f8-167d-45a6-86c0-14852d122e40/scratchpad/agents/second-landed-bc34837/report.md) · [breaks.tsv](/private/tmp/claude-501/-Users-bardiasamiee-Developer-zirbana/886614f8-167d-45a6-86c0-14852d122e40/scratchpad/agents/second-landed-bc34837/breaks.tsv)

