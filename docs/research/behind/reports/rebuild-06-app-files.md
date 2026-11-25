BASE: 53ba55c. own.patch was rewritten against 49637b8 and still applies on a51ae49. Every check passed on 49637b8 with the patch applied; the commands and results are at the end.

The four writers now follow one rule set, and each KNOWN item and report finding is closed with a test. The main shape changes are that a key is now refused at check if any language's file can't spell it, Python writes one record per category like the other three, and the unused process need is gone.

**What changed, by file**
- **`crates/types/src/identity.rs` (`Key`):** a key is refused at decode if any of the four files cannot spell it: `toJSON`; a Python or Rust 2024 keyword in snake case, `gen` included; Python's `str` and `field`; or a member or record C#'s `Resources` declares (`Load`, `ToString`, `CacheValues`, …). A key now stays valid when its app changes language. `heck` is a new row in `crates/types/Cargo.toml`, and `Rule::Key`'s text changed in `refusal.rs`.
- **`crates/codegen/src/lib.rs`:** `Needed` and its unused `Process` variant are gone (decision 533's writer half waits for a document request). `Need` is now `{ category, member, request, variables }`. One shared classifier replaces four copies of the property match, and the header line is shared too.
- **TypeScript and Rust writers:** a record is typed by its member's word directly (`store: "postgres"`, `store: Postgres`), with no `Store` type parameter.
- **Rust writer:** it is infallible. The `syn` spelling check, the `syn` dependency, and the raw-identifier spelling are gone. A variable that is not UTF-8 is now refused by name ("holds …, not UTF-8 text") instead of reading as unset.
- **Python writer:** one dataclass per category (`RelationalDatabase`, `Queue`, …). The trailing-underscore renaming is gone. The package is now found the way the build backend finds it:
  - `uv_build`: `module-root` is read.
  - hatchling 1.33.0: wheel and build `packages`, then its name heuristics, read from its source.
  - maturin: `python-source` and `module-name`.
  - A package is a folder holding `__init__.py`.
- **C# writer:**
  - `csharp::placed(project)` returns the file's place and namespace, or nothing for an `.fsproj`, `.vbproj`, or any non-`.csproj` path.
  - `written(app, namespace)` is infallible, so `Reserved` and `Unnamed` are gone.
  - Every platform name is written from `global::`. A dotnet trial showed the old form failing CS0120 for a key `system`; the new form builds.
- **`crates/cli/src/resources.rs`:**
  - **F2:** files are written mode 0o666 before the umask (was 0o600).
  - **F9:** requests come from one typed decode zipped with the decoded apps, so no pointer lookup, no `null` fallback, and a decode error instead of `Encode`.
  - An F# or VB app takes no file.
- **F10:** `variable` now cites decision 351.
- **Tests:**
  - **F11:** an edited file is rewritten, a new check in the existing TypeScript emit test.
  - The Rust app run now covers a variable that is not UTF-8.
  - The Python and TypeScript run tests now go through the portfolio golden.
  - The reserved-key cases moved into the `Key` tests.
  - The `spellings` property test now filters out refused keys.
  - I deleted the goldens `resources-process.{ts,py,g.cs,rs}` and `resources-reserved.py`.
  - The goldens and `server.py` were regenerated.

**Readers of the changed shapes:** `crates/cli/src/resources.rs`, `tests/src/resources.rs`, and `tests/fixtures/portfolio/server.py`. A reshape slice (front-r-02) is adding `Category::Identity` and `Mail`, so its writer arms go in after this commit.

**Breaks:** 28 rows in `SCRATCH/agents/rebuild-06-app-files/breaks.tsv`, all red after; the old ones were red before too. The old breaks on raw identifiers, the C# reserved list, and Python's underscore have no code left to break; the `Key` tests catch those cases now. I did not rerun the `cargo.rs` breaks, since neither that file nor its tests changed.

**Decisions to amend**
- **497:** "one `@dataclass(frozen=True, slots=True, kw_only=True)` per category its needs request, named for the category, and one `Resources` over them … `Fixture[R]` holding … the class `R` of its category's record."
- **296 and 499:** "one record per category its needs request."
- **376:** "the store typed as the member's word, with no type parameter."
- **500:** "a key one language's file cannot spell is refused at check for every app."
- **346:** "a project other than `.csproj` takes no file."
- **344:** "inside the package its build backend builds, as `uv_build`, hatchling, or maturin find it."

**Contradictions and caveats**
- `docs/DESIGN.md` 564 and 568 say a stream's store is `postgres`, but HEAD's catalog still says Valkey (`crates/catalog/src/lib.rs:135`), so the goldens say `valkey`.
- The maturin default module name (the project name with `-` as `_`) was not read in maturin's source, since no source is in the registry.

**Next, not reached:** the request for another app's process (533) across the document and the writers.

**Unverified:** `cargo metadata --locked` on a51ae49 itself (settled by `git apply own.patch && cargo metadata --locked` there).

**Checks** on 49637b8 with own.patch applied, every one exit 0:
- `pnpm install --frozen-lockfile --prefer-offline`, `pnpm exec tsc --build tests/fixtures`, `uv sync --directory packages/python/zirbana`
- `cargo metadata --locked`, `cargo fmt --all --check`
- `cargo clippy -p zirbana-codegen -p zirbana-cli -p zirbana-document -p zirbana-tests -p zirbana-types --all-targets`
- `cargo dylint --all --workspace --fail-on-no-libraries -- --lib --bins --tests`
- `cargo doc` over the same five packages
- `cargo nextest run` over them: 2517 passed, 1 skipped
- `cargo deny check -D warnings`, `cargo shear --deny-warnings --check-test-targets --exclude zirbana-worker`
- `cargo xtask check`
- `uv run --directory packages/python/zirbana pytest -q`: 15 passed

I ran these by hand in my own folder rather than through `check.sh`, because the checkout's copies of `identity.rs`, `refusal.rs`, `app.rs`, `apps.rs`, and `spellings.rs` held other agents' unfinished work. I changed Python goldens, which the gate checks with ty and Pyright, and TypeScript goldens, which it checks with `tsc`.
