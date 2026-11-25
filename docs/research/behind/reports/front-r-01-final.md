The gate's refusal is fixed, and `own.patch` is rebuilt on a fresh export of HEAD. HEAD moved to 96683ff (the Phase 07 image rebuild) while I worked, so the patch is stacked on that commit, not 8c58eaf. It applies cleanly to a fresh export of 96683ff: 82 files, +2407/−2321. I sent main its one line.

**Checks:** all exited 0 in the final tree:
- `cargo metadata --locked`, `cargo xtask check`, fmt and clippy over the workspace
- the dylint command you gave, `cargo doc`, `cargo deny check -D warnings`, and both `cargo shear` runs
- nextest over every package but live-tests: 2789 passed
- `pnpm exec tsc --build tests/fixtures` and pytest: 15 passed
- all 12 breaks in `breaks.tsv` are red

**What changed since the refused patch:**
- **The duplicate body:** `Thing` no longer has its own `Deserialize` impl. `Place.thing` decodes through `#[serde_as(deserialize_as = "ExternallyTagged<Thing>")]`, the form `tagged.rs` already uses for a tagged shape.
- **`tagged.rs`:** the `Tagged` trait gains a default `items` method, which refuses a list unless a type overrides it. That lets `On` (one machine, a list of machines, or a vendor form) decode through `Tagged` too. Its hand-written `Placing` visitor is gone, and with it the duplicate `expecting` body the lint flagged.
- **Other lint-library findings, which the earlier patch also had and only surfaced once the first error was cleared:**
  - Every catch-all match arm now names its variants: `Target` in `answered`, `Source` in `given`, and the union-member match in the TypeScript builders, which now matches on the uncalled builders.
  - Conversions that dropped a `Refusal` are gone. In document `broken`, one `naming` closure splits routes into names and refusals, and the refusals are reported. In the resolver's `processes.rs`, other environments' refused names now go through `split_named` instead of being dropped.
  - Helpers with a single reader are folded into it: `outside`, `twice` and `routed`. `slots::broken` now takes its fields directly.
  - In the tests, single-reader constants and helpers are folded the same way (`COM`, `ORG`, `cloudflare`, `PRODUCTION`, `FLEET`, `ROOT`), and the `backend` test helper builds its document by joining fields.
- **shear:** deleting `doppler.rs` and `github.rs` left `serde_with` unused in `crates/providers/Cargo.toml`. I removed it and resolved `Cargo.lock` in the export. `rebuild.sh` now runs `cargo metadata --offline` before `cargo xtask write`.
- **Metrics:** `tests/src/snapshots/metrics.snap` is re-accepted in the patch. The main growth is document at +145 lines and codegen at +43.

One slip: my cargo, npm and uv runs in my check folders stayed in the foreground, but the harness moved the last check run (the final pytest) to the background after 180s. I waited for it to exit before going on, and no shell is left waiting. I also copied `own.patch` to the scratchpad root by mistake. It was identical to mine and I removed it. No reference to that path turned up, but if another agent kept a file there, it was overwritten.

Files are in `/private/tmp/claude-501/-Users-bardiasamiee-Developer-zirbana/886614f8-167d-45a6-86c0-14852d122e40/scratchpad/agents/front-r-01/`:
- `own.patch`
- `breaks.tsv`
