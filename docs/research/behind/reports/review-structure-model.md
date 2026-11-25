BASE: `a51ae49`

I changed no file in the repository. The tree is mostly consistent with `docs/ARCHITECTURE.md` section 06, but the same job is often done differently across languages or members. Ten findings below; each ends in a change plan.

**The tree.** The 253 tracked files in scope are listed in `/private/tmp/claude-501/-Users-bardiasamiee-Developer-zirbana/886614f8-167d-45a6-86c0-14852d122e40/scratchpad/agents/review-structure-model/files-at-HEAD.txt`.
- **Matches section 06:** `types` (5 modules), `document` (5 modules), `providers` (one file per vendor), `resolver` (6 modules), `codegen` (one module per language), `xtask`, `packages/{javascript,python}`, and `tests/{src,fixtures}`.
- **Non-`.rs` files inside the six crates:** only catalog's 12 data files (8 `.pin`, `postgres.Dockerfile`, `postgres.extensions`, and the base pins under `bases/`).
- **No change (`keep`):** every file not named in a finding.
- **Change:** `catalog/src/lib.rs`, `catalog/src/*.pin`, `codegen/src/{python,typescript,refusal}.rs`, `codegen/tests/builders.rs`, `document/src/document.rs`, `types/src/refusal.rs`, `xtask/src/main.rs`, `xtask/tests/check.rs`, `tests/fixtures/{app,portfolio}/{backend/mod.rs,Zirbana.g.cs}`, `tests/fixtures/resources-*.g.cs`, and seven `Cargo.toml` descriptions.

Other agents are already changing some of these files without committing: per-base modules under `bases/`, `key_value/`, `zitadel.pin`, and removing `resources-process.*`. Rebase on their work before landing.

## Findings

**F1 (structure).** Four languages expose four different shapes for one job: writing an app's file and choosing where it goes.
- **Shapes today:** `typescript::resources::{written,path}`, `python::resources::{written,path}`, `csharp::{written,path}`, and `rust::written`, with the Rust path living in the CLI at `crates/cli/src/resources/cargo.rs`.
- **Error types differ:** `written` returns `fmt::Error` for TypeScript and Python (`typescript/resources.rs:130`, `python/resources.rs:56`) but `CodegenError` for C# and Rust. `cli/src/resources.rs` handles the two kinds with two closures (`printed` and `refused`).
- **Change:**
  - Make every `written` return `CodegenError`, which already has `Unformatted(#[from] fmt::Error)`.
  - Make `builders` and `resources` private and re-export `modules`, `path` and `written`, so every language reads `codegen::<lang>::{written, path}`.
  - Delete `printed`.
  - The Rust path stays in the CLI: it runs `cargo metadata`, which `docs/STANDARD.md` rule 07 bars from `codegen`.
- **Readers to update:** `cli/src/resources.rs`, `tests/src/resources.rs`, `xtask/src/lib.rs:70`, and `codegen/tests/builders.rs:17`.

**F2 (structure, plus a decision).** PostgreSQL's data and code sit in the crate root instead of with its member module.
- **What is misplaced:**
  - In `catalog/src/lib.rs`: `creatable` (line 251), `MAX_IDENTIFIER_LENGTH` (255), `postgres_dockerfile` (203), and the `include_str!` of `postgres.pin`.
  - At the root next to them: `postgres.{pin,Dockerfile,extensions}`, and `seaweedfs.pin`, even though seaweedfs's module is `object_storage/seaweedfs.rs`.
- **Real fault:** `Built.dockerfile` defaults to `postgres_dockerfile` (`lib.rs:187`), so any second built member would silently get PostgreSQL's Dockerfile.
- **Change:**
  - Move the three postgres files into `relational_database/`.
  - Move `seaweedfs.pin` into `object_storage/`.
  - Move `creatable`, `MAX_IDENTIFIER_LENGTH` and the pin decode into `relational_database/postgres.rs`, re-exported from `lib.rs` so their public paths don't change.
  - Make the field `#[serde(skip)] dockerfile` and have the postgres module fill it.
  - `valkey.pin` stays at the root because it belongs to a module shared by two categories. `rustfs.pin` and `traefik.pin` stay until those members have a module.
- **Readers to update:**
  - `tests/src/parts.rs:78` and `tests/src/spellings.rs:201`.
  - `live-tests/tests/postgres_image_holds_its_extensions.rs:34`, plus two doc lines in `live-tests`.
- **Decision [443], new text:** "…from `crates/catalog/src/relational_database/postgres.Dockerfile`… `postgres.extensions` beside `postgres.pin` in `relational_database`…"

**F3 (structure).** Some tests sit outside `tests/src`, against `.claude/briefs/common.md:29`.
- **Where:** `crates/codegen/tests/builders.rs` (2,471 lines), `xtask/tests/check.rs`, and the workspace's only inline `mod tests`, in `xtask/src/main.rs:27-53`.
- **False comment:** the comment on `codegen/Cargo.toml:9` says every test reads the crate from `tests`, yet the crate keeps `proptest` and `rstest` as dev-dependencies.
- **Change:**
  - Move `builders.rs` to `tests/src/builders.rs`. Its two package paths change from `CARGO_MANIFEST_DIR/../../packages` to `../packages`, and the codegen dev-dependencies go.
  - Move `execute` into the xtask library so main only calls it, then move both xtask tests to `tests/src/xtask.rs`.
  - Add the `xtask` dependency to `tests/Cargo.toml` and its row to `deny.toml`.
- **Check:** `cargo nextest run -p zirbana-tests` lists the same test names under `builders::` and `xtask::`.

**F4 (structure).** The golden files of an app's file are named two ways.
- TypeScript and Python use `resources.ts` and `resources.py`.
- C# uses `Zirbana.g.cs`.
- Rust uses `backend/mod.rs`, an extra folder holding a `mod.rs`, which section 06.4 bans.
- **Change:** use `resources.cs` and `resources.rs` in `app/` and `portfolio/` (deleting both `backend/` folders), and rename `resources-*.g.cs` to `resources-*.cs`. `#[path]` accepts any filename, and the golden's only module, `fixtures`, is inline.
- **Reader to update:** `tests/src/resources.rs` (the cases at 374-377 and 655-657, and the `#[path]` at 693).

**F5 (structure).** Vendor builder identities are written in other crates' files, against `docs/ARCHITECTURE.md` section 06.4 rule [03] and `docs/BRIEF.md` decision [67].
- **Where:** seven `x-zirbana` builders in `document/src/account.rs:44-97`, and `Form` in `types/src/refusal.rs:305-310`.
- **Effect:** `b2` and `r2` are each stated twice, so adding a vendor means editing three crates.
- **Change:** each provider file states a `pub const` builder record, and both slots extend from it. This needs a trial first: see Unverified.

**F6 (structure).** `types::Form` holds vendors (Backblaze, Cloudflare). It is renamed `Vendor` on import (`resolver/src/parts.rs:81`) and fully qualified at `resolver/src/lib.rs:65-67` and `resolver/src/secrets.rs:52-53`.
- **Change:** rename it `types::Vendor` with `#[schemars(rename = "Form")]`, which keeps the generated names unchanged.
- The same clash affects `catalog::Member` versus `document::Member` (`resolver/src/lib.rs:53-61`). Folding those two changes what a writer may state, so it needs a decision.

**F7 (structure).** Error types don't follow the one-error-per-crate rule.
- `catalog` has two: `MajorError` (`lib.rs:221`) and `ClosureError`. Merge them into `CatalogError`; the only outside reader is `live-tests/tests/bases_build_an_app.rs:22,41`.
- `codegen`'s error type `CodegenError` lives in a file named `refusal.rs`, a name `types` uses for document refusals. Rename it `error.rs`.

**F8 (reduction).** `document/src/document.rs` (97 lines) is a module named for its crate.
- Section 06.4 says `lib.rs` holds only docs, `mod` lines and re-exports. The `lib.rs` of `catalog`, `codegen`, `resolver` and `types` all hold items anyway.
- **Change:** fold `document.rs` into `lib.rs`.
- **Section 06.4 bullet, new text:** "`lib.rs` holds crate docs, module declarations, re-exports, and the crate's root shapes".

**F9 (reduction).** Each `description` in an unpublished `Cargo.toml` repeats the first `//!` line of its `lib.rs`, and two have already drifted (`document`, `store`).
- The catalog and providers lines describe the file layout rather than what the crate holds.
- **Change:** remove `description` from the manifests of `types`, `document`, `catalog`, `providers`, `resolver`, `codegen` and `xtask`.

**F10 (tooling).** The fixtures are type-checked two ways.
- TypeScript runs as a gate line (`tsc --build tests/fixtures`).
- Python runs `ty` inside a pytest test (`test_fixtures.py:111`).
- **Change:** run `ty` as a gate line, configured through `[tool.ty.src]`, and delete that test.

## Kept after comparison

- **Category folders that hold one 3-line file:** section 06.1 and decision [66] set this layout, and the new, uncommitted `key_value/` shows it growing. The earlier audit's proposal to flatten them (`docs/research/behind/structure.md`, F3) contradicts section 06.1.
- **The three names for one language family:** `codegen::typescript`, `packages/javascript` and the `node` base each name something different: the language written, the registry folder, and the runtime. Making them one word would name two of those wrongly.
- **TypeScript's `generated/zirbana/`:** it mirrors the `./*` subpath exports.
- **`description/read.rs`:** it reads private items of its parent module.

## Consumer sets for the landing agent

1. `codegen`, `cli`, `xtask`, `tests`: F1, F3, F7 (codegen part).
2. `catalog`, `tests`, `live-tests`: F2, F7 (catalog part).
3. `tests/fixtures` and `tests/src/resources.rs`: F4.
4. `types`, `document`, `providers`, `resolver`, `codegen`: F5, F6, F8.
5. Manifests and `pyproject.toml`: F9, F10.

No row of `docs/STANDARD.md` section 08 closes. Breaks: none, since this was a review.

**Spec lines the code contradicts:**
- `docs/ARCHITECTURE.md:533` (the `lib.rs` bullet): F8.
- `docs/ARCHITECTURE.md:519,535`: F5 and F7.
- `.claude/briefs/common.md:29`: F3.

**Unverified:**
- Clippy's `cargo_common_metadata` skips manifests with `publish = false`, so removing `description` is lint-safe. Settled by `cargo clippy --workspace` after F9.
- Schemars `extend` accepts a `const` path. Settled by `cargo xtask check` after F5.
- ty 0.0.109 reads `[tool.ty.src] include`. Settled by `uv run ty check --error-on-warning` after F10.
