# [GUIDANCE_AND_REPOSITORY]

Seven assessments of this repository's guidance, read apart on 2026-11-24 by two Opus agents, two `codex` runs, two `agy` runs, and the directing session, then held against each other and the repository at `926d78e` by one more agent. The briefs, `CLAUDE.md` sections 01 to 03, and `docs/STANDARD.md` section 05 took what bore on them in the commit that added this file. What remains is below, each row a finding for `.claude/briefs/land.md` or a plan for the memories, and a reference of the form `<report>.md:<line>` names an assessment that stayed in the session's scratch folder. The file leaves when its last row is landed.

## [01]-[REPOSITORY]

Changes of structure, organization, and tooling, ranked by what each removes against its cost, each premise marked true (T), false (F), or partly (P) with the command that showed it. Rows 8 and 10 are structural and owe proof from two named projects first, by `CLAUDE.md` section 02. Row 1 is refused in part: the owner ruled that agents edit in the checkout, so only its tools half landed (`check.sh`, one launcher form, `suite.sh` gone, `land.sh` refusing bytes changed after the gate).



| # | Change (proposers) | Premise | Command | Removes | Costs |
| :-: | :-- | :-: | :-- | :-- | :-- |
| 1 | Patches, exact-tree landing, one renderer, `suite.sh` gone, `sol.sh` takes a brief (opus-1 I8, opus-2 F1, sol-1 E.02, sol-2 C.6, agy) | T | `land.sh:9` greps `gate exit=0`, then `land.sh:13` runs `git add -A -- "$p"` on checkout files; `land-tree.sh:13` compares trees; `sol.sh:5` hard-codes `attack.md` | `land-tree.sh`, the unstaging loop, the gate race, scratch copies of tools (`scratchpad/director/land.sh` differs: `diff`) | Three scripts |
| 2 | Gate: dylint `--all-targets`, drop `--all-features`, `cargo shear`, `cargo insta test` (all) | T | `rg -n 'dylint|all-features' mise.toml`; no `[features]`; `tests/Cargo.toml:40` shear metadata; `cargo insta --version` 1.49.0, `cargo shear --version` 1.14.1 | Rows [153], [156]; agents' stricter-than-gate checks | One cleanup of new findings |
| 3 | `deny.toml` phantom wrappers, add `zirbana-live-tests`, drop `-A unused-wrapper` (opus-1 I4, opus-2 F10, agy) | T | `deny.toml:37` names `zirbana-worker-c`, `-napi`, `-py` | Row [171], a silenced check | Rows return with W3 |
| 4 | Tests out of `crates/codegen/tests`, `xtask/tests` into `tests` (opus-1 I2, opus-2 F3, agy F1, sol F.01) | T | `wc -l crates/codegen/tests/builders.rs` 2,167; `crates/cli/tests/emit.rs:44` needs `CARGO_BIN_EXE_zirbana`, so CLI tests stay (agy-1.md:1139's route is unproven) | Two locations | `xtask` wrapper row |
| 5 | `[lib] test = false` where no in-file test exists (agy-1 F9) | T | `rg 'test\s*=\s*false' crates/*/Cargo.toml`: worker alone; `rg -c '#\[(test|tokio::test|rstest)' crates/*/src`: 0 in all 12 | 11 crates' empty harnesses | One line each |
| 6 | One binary per test package (opus-1 I1) | T | `fd -e rs --max-depth 1 . live-tests/tests`: 20 | 20 links per live build | Every `binary_id` filter of 8 overrides |
| 7 | `[profile.live]` and fewer overrides (opus-2 F7, agy) | T | `.config/nextest.toml`: 7 repeat `slow-timeout`; line 32 says Colima | About 20 lines, `--ignore-default-filter` | Measure once |
| 8 | Catalog and codegen 3-line files to data and flat modules (opus-2 F4, sol F.03, agy F2) | T | `wc -l`: `cache.rs`, `stream.rs`, `object_storage.rs`, `relational_database.rs`, `python.rs`, `typescript.rs` 3 each; `cache/valkey.rs` 13 | 8 files, 6 folders | `ARCHITECTURE.md` 06.1 and the rule of conflict 25; two named projects first (`CLAUDE.md` 02) |
| 9 | One error type in `drivers` and `planner` (opus-2 F10, agy) | T | `rg 'pub (enum|struct) \w*(Error|Un\w+)'`: 5 and 6 | 9 types and conversions | `cli` readers |
| 10 | Fold `executor` (opus-1 I3, opus-2 F8, agy-2 F2) | T | `wc -l crates/executor/src/lib.rs`: 20, one function over a closure | A crate, 2 manifest rows, 1 deny row | Disputed: `planner`, which holds `Steps` (opus-1), or `drivers` (agy-2); Omicron's split is the proof owed (opus-2.md:871) |
| 11 | Pins beside members (opus-1 I7, sol-2 F.3, agy-1 F8) | P | 6 `.pin` files in 3 crates (`git ls-files '*.pin'`); opus-1.md:919 "rustfs.pin ... a pin ahead of its reader" is F: `crates/catalog/src/lib.rs:87` reads it | Two places for one member | `include_str!` paths |
| 12 | Pass uploads through `Wanted`; `Stream { retention }`; `Field` variants (sol-1 F.05, agy-2 F9) | T | Rows [197], [189], [192] | A product that cannot start its members | Two consumer-set rebuilds |
| 13 | `Queue`'s `Stated` to `unwrap_or_skip` (agy-1 F4, agy-2 F3) | T | Row [190]; `crates/document/src/app.rs:153` | A silent `null` | Refusal rows; agy-2's "derive the `Tagged` impls" is refused by row [113] ("serde's derived unit variant also reads `{"<word>": null}`") |
| 14 | Settings carry unused plugins (agy-1 F10, agy-2 F10) | T | `rg '@rasm' .claude/settings.json`: `blender`, `rhino`, `uxp`, `cpp`, `swift`, `media`, `msbuild` enabled, their skills in this agent's context | Context per agent | One line each |
| 15 | `EFFECTS` of `metrics.rs` drifted (agy-1 F6) | T | `tests/src/metrics.rs:122` lists `assert_cmd`, `object_store`, named by no `Cargo.toml`, and omits `hyper-rustls`, `tracing-subscriber` | Dead names | Derive the list |
| 16 | Dead `plist` bans; Dockerfiles shared (agy-2 F6, F8) | T | `rg -c plist clippy.toml`: 7, `Cargo.lock`: 0; `diff` of the two `apt.Dockerfile`: `sudo` and a sudoers line | 7 rows, 2 files | Image rebuild |
| 17 | `[lints.cargo] unused_dependencies` "omitted" (agy-2 F6) | F | `Cargo.toml:328` has `[workspace.lints.cargo]`, `default = deny`; whether `default` holds the lint is Unverified | – | – |
| 18 | TypeScript strictness (agy-1 F7, agy-2 F7) | T | Both `tsconfig.json` lack `exactOptionalPropertyTypes`; row [156] | Silent errors in consumers | Generator change |
| 19 | Newest-only check, `hk` config (opus-1 I6, opus-2 F5, F6) | T | `fd -H 'renovate|dependabot'`: none; `hk --version` 2.13.0 with no config | Hand upkeep of `versions.md` | A GitHub app; nightly bumps grouped with Rasm |
| 20 | Section 08 to its own file; rows a golden fixes leave (opus-2 F9, opus-1 I9) | T | `wc -c docs/DESIGN.md` 1,241,645; 536 decisions; 10,017 source lines | Most of what an agent reads | Every "row [N]" reference |
| 21 | `docs/research` kinds split, `behind/` out (opus-1 I10, agy-1 F10) | P | 70 files, `behind/` 17 (not 21 or 12) | Routing indirection | Paths in `CLAUDE.md` |
| 22 | Metrics apart from invariants (sol-2 F.4); stale Colima (agy-2 F8) | T, P | `metrics.rs` holds both; `rg -l -i colima`: 10 files, some about the owner's own Colima | Expected failures | Gate step |
| 23 | Whole-company slices, Docker transport (sol-1 F.10, F.07) | Unverified | Design-level | – | A design task each |

## [02]-[MEMORIES]

What each assessment said of each memory of the project (o1, o2 the Opus agents; s1, s2 `codex`; a1, a2 `agy`), and the verdict to keep. Codes: R remove, RM remove after moving each line no research file holds, M move, Mg merge into the directing memory, K keep, T trim, W rewrite. The owner approves a new memory before it is written.



| File | o1 | o2 | s1 | s2 | a1 | a2 | Keep | Reason |
| :-- | :-: | :-: | :-: | :-: | :-: | :-: | :-: | :-- |
| `MEMORY.md` | W | W | W | W | W | W | W | Index of what remains |
| `postgres-19-server` | R | RM | RM | R | R | Mg | RM | Its line 59 names `postgres-19.md` as its source |
| `postgres-19-extensions-and-tools` | R | RM | RM | R | R | Mg | RM | Into `postgres-19.md`, `parts.md` |
| `postgres-queues-and-pgmq` | R | RM | RM | R | R | R | RM | Into `queue-store.md` |
| `docker-rootful-and-rootless` | R | RM | RM | R | R | R | RM | Into `docker-access.md` |
| `docker-ssh-colima-lima` | R | RM | M | R | R | R | RM | "session group" is in no research file (`rg -l -i 'session group' docs/research`: none), so R loses it |
| `docker-build-without-session` | R | RM | R | RM | R | R | RM | The owner's "not tried or argued again" goes into `build-input.md`'s head (opus-1.md:858) |
| `container-readiness-probes` | R | RM | RM | R | R | R | RM | "false yes" is in no research file (`rg -l -i 'false yes'`: none) |
| `rust-handrolling-smells` | R | M | R | RM | R | R | R | `rust:coding` references hold its members (`rg NEVec`, `MapPreventDuplicates`, ... in the skill) |
| `rust-crate-picks` | M | M | T | M | M | M | M | Refusals into `deny.toml` bans (`rg plist deny.toml`: none), know-before-calling into section 03 cells |
| `rust-serde-decode-paths` | M | M | K | M | M | Mg | M | Section 03 cells of `serde_path_to_error`, `serde_with` |
| `rust-schemars-from-types` | M | M | K | M | M | Mg | M | `declaring-forms.md` |
| `rust-refusals-as-data` | R | R | R | R | R | R | R | Rule [04]; "every refusal of one pass returned together" joins it (opus-2.md:761) |
| `rust-workspace-and-lints` | M | M | T | T | M | M | M | Lint quirks beside section 01's dylint row; the rest restates `CLAUDE.md` 03 |
| `generated-typescript-python-forms` | M | M | T | M | M | Mg | M | `declaring-forms.md` |
| `test-faults-that-pass` | T | M | T | M | M | M | M | Fault classes into `tests.md`, `ahead.md`; the instance list stays with its audit as an oracle of audits (sol-2.md:1256) |
| `test-ahead-of-code` | R | R | M | R | R | R | R | Every line is in the kept `ahead.md` |
| `agent-checks-and-audits` | Mg | Mg | Mg | Mg | Mg | Mg | Mg | Keep "two researchers first, one on the mechanism and one on the consumer" |
| `compression-is-not-reduction` | R | Mg | K | Mg | Mg | R | Mg | Keep only the directing mistake (opus-2.md:767) |
| `rebuild-passes-what-they-buy` | T | Mg | K | T | Mg | Mg | Mg | Keep two findings (opus-1.md:870); its "3,075 lines" is now 10,017 (`cat crates/*/src/**/*.rs xtask/src/**/*.rs | wc -l`) |
| `what-depth-means` | K | Mg | K | Mg | Mg | R | K, trimmed | Owner steering in the owner's words is a leaf topic |
| `product-ambition` | R | R | R | R | T | R | R | `CLAUDE.md` 02 and `docs/BRIEF.md` [69] to [72] state each item |
| `directing-lessons` | K | K | K | K | W | T | K, the one directing memory | Remove "CHANGED SINCE GATE": `rg 'CHANGED SINCE GATE' .claude/` finds nothing |
| `vendor-plans-and-access` | K | M | K | K | K | K | M | One line in `CLAUDE.md` 02 and `common.md`; `shape-whole.md:24`, `:295`, `:856` still raise GitHub Free (`rg -n 'GitHub Free'`) |

New and true, each needing the owner's approval by the global rule: `codex` refuses fault-introduction wording (`sol/report-13.md`); sub-agents receive `CLAUDE.md` and the memory index (this agent's context holds both); `git apply --3way` conflicts only when two patches insert at one point (tried).

## [03]-[MISSED]

What no assessment said, against the owner's words:


- Re-entry: `docs/STANDARD.md` 05 says "A waiting file re-enters when ... a decision it rests on changes", and `docs/BRIEF.md` decisions [69] to [72] changed on 2026-11-24, so every landed consumer set of phases 00 to 06 has re-entered. No report says so, though the owner asks for "the depth/functionality we missed from earlier phases"
- The briefs need tests ("tdd properly"): `codex` accepting the mutation wording, `agy` filling an `Arguments` block, and `--3way` on parallel patches are each a trial before the guidance stands. Known answers exist: `investigate` on `structure` must find the 20-line `executor` and the six 3-line files, on `tooling` the seven `plist` bans
- "Not just taking agent finishing at its word": every rewrite asks agents for hand counts, which `tests/src/snapshots/metrics.snap` measures per crate and the gate diffs; take counts from the snapshot difference
- "Phase 00 -> current of tests": no slot sweeps tests from phase 00 forward; slot 18's phase order should drive slot 13 too
- The directing session's scratch root holds 591 entries (`ls | wc -l`) with second, differing copies of the tools; `common.md` orders agents' folders and leaves the directing session's own
- Facts moved into Rasm's skills (opus-2.md:757, agy-2.md:958) change another repository; no report costs that
