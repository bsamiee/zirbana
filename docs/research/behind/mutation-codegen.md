BASE: `06bd633418b97f57b088099321c4b7f306de256e`

# TypeScript resources mutation review

The baseline passed all **2,500 tests** in 6.440 seconds after resolving missing TypeScript dependencies through an offline installation. All 25 resource tests passed again after restoring the source.

| File                      | Killed | Survived | Unviable | Timed out |
| :------------------------ | :----- | :------- | :------- | :-------- |
| `typescript/resources.rs` | 18     | 3        | 2        | 0         |
| `refusal.rs`              | 0      | 6        | 0        | 0         |
| **Total**                 | **18** | **9**    | **2**    | **0**     |

Every survivor replayed green. Three represent demonstrated functional coverage gaps; six change unspecified diagnostic wording.

The campaign covered ordinary generated output, configuration handling, and diagnostic contents. Protective validation and secret-protection mutations were excluded, so these results do not establish exhaustive mutation coverage.

Artifacts: [report.md](../report.md), [mutants.tsv](../mutants.tsv), [verified regression tests](../regressions.rs), [runtime harness patch](../runtime-harness.diff).

## 1. Original test detectors

The final column records kills by the original suite, before adding regression tests.

| Test or case                                                            | Oracle and behavior               | Kills             |
| :---------------------------------------------------------------------- | :-------------------------------- | :---------------- |
| `portfolio_file_types_each_need_and_setting_and_hides_each_secret`      | Golden; [293,297,376,496,500,502] | A1–2, M01–03, M24 |
| `process_of_another_app_gives_its_host_and_port_and_no_fixture`         | Golden; [533]                     | A1–2, M01–02, M24 |
| `app_without_needs_or_settings_reads_no_variable`                       | Empty golden; SHAPE:448           | M18               |
| `file_fails_once_naming_every_variable_unset_or_malformed`: `one_unset` | Missing variable; [297]           | —                 |
| Same: `each_unset_or_malformed`                                         | Aggregated diagnostic             | —                 |
| Same: `port_past_its_range`                                             | Upper bound                       | —                 |
| `file_reads_a_port_as_a_number_and_hides_no_value_without_a_secret`     | Numeric JSON; [297,533]           | —                 |
| `printed_record_hides_each_secret_that_app_code_reads_as_plain_text`    | Literal JSON; [500]               | —                 |
| `queue_whose_store_is_another_member_is_refused`                        | Resolved member; [376]            | —                 |
| `file_sits_in_the_deepest_root_of_every_config`: `no_config`            | App folder; [344]                 | M06               |
| Same: `config_without_root`                                             | Default folder                    | M06, M22          |
| Same: `own_root_in_comments_and_trailing_commas`                        | JSONC root                        | M06, M20          |
| Same: `extended_root_at_the_base_folder`                                | `${configDir}`                    | M06               |
| Same: `extended_without_its_extension`                                  | Extension lookup                  | M06, M21          |
| Same: `own_root_over_the_extended`                                      | Own override                      | M06               |
| Same: `last_extended_over_the_first`                                    | Inheritance order                 | M05–06            |
| Same: `build_config_inside_the_app_config`                              | Nested build root                 | M06               |
| Same: `root_above_the_app`                                              | App folder retained               | M06               |
| `roots_where_neither_holds_the_other_are_refused_by_config`             | Exact conflicting roots           | M19, M25          |
| `root_a_base_states_from_its_own_folder_outside_the_app_is_refused`     | Exact conflicting root            | M25               |
| `extends_into_a_package_is_refused_by_name`: `scoped_package`           | Named refusal                     | M08               |
| Same: `bare_file_name`                                                  | Distinct package syntax           | M08               |
| `extends_naming_no_file_is_refused_at_the_path_it_tried_last`           | Last candidate and NotFound       | M09, M21          |
| `config_that_is_no_object_of_options_is_refused_at_its_path`            | Variant and location              | M07               |
| `configs_extending_each_other_are_refused_at_the_first_read_twice`      | Variant and repeated path         | M10               |

## 2. Survivors ranked by harm

**F1 — fault — `resources.rs:276`, M23, [344], SHAPE:454.** Selecting shallower explicit nested roots while preserving tie order survives. The existing nested case uses a rootless config.

**F2 — fault — `resources.rs:174`, M04, [496], SHAPE:445.** Emitting an unnecessary port helper for a settings-only app survives. The proposed compiler test detects it with TS6133.

**F3 — fault — `resources.rs:280`, M11, [344].** The test suite misses incorrect diagnostic contents in one incompatible-root branch.

The [regression file](../regressions.rs) contains three complete, paste-ready tests. Their joint baseline passed 3/3, and each corresponding mutant failed its new regression. The individual diagnostic and ordinary-output diffs are retained in the scratch directory.

M12–17 (`refusal.rs:9–19`) change wording while retaining the named subjects and meanings. Exact wording is unspecified; no wording-pinning test is warranted.

## 3. Tests to rebuild

**F4 — fault — `tests/src/resources.rs:68–168`, SHAPE:448–451.** All six runtime cases import committed TypeScript fixtures rather than execute the writer's current output. They also ignore subprocess exit status.

The verified [runtime harness patch](../runtime-harness.diff) extracts the existing app constructors, executes `written(app)` from a temporary file, and checks subprocess status.

| Mutant | Newly demonstrated runtime detection  |
| :----- | :------------------------------------ |
| M01    | Numeric port and printed-record cases |
| M02    | Both malformed-port cases             |
| M03    | Member-mismatch case                  |
| M24    | Both missing-variable cases           |

The replacement harness passed all 25 original tests at BASE. Retain the byte-for-byte goldens as separate oracles.

**F5 — depth — `tests/src/resources.rs:163–168`, [376].** The queue mismatch case asserts a substring among unrelated missing-variable refusals. Extract the existing valid environment array into `portfolio_variables()`, supply only one incorrect member value, and assert the complete diagnostic. This improvement remains proposed, not run.

The printing test checks JSON serialization but not default console printing or every direct read. Decision [500] warrants additional defensive tests with synthetic values.

The spelling of a whole-number port with leading zeroes is unspecified by [297]. The `03000` case is a characterization pin, not a settled specification. A fractional-port case would test the explicit whole-number requirement instead.

## 4. Closure

- `cargo-mutants 27.1.0` initially rejected the combination of `--in-place` and `-j 1`; the corrected invocation ran successfully. A3/A4 were unviable because the generated mutations left an unused `members` parameter.
- Decision [471] states that the app record holds its base (`docs/DESIGN.md:1702`), but `crates/codegen/src/lib.rs:21–26` contains only name, needs, and settings. Language dispatch beyond this record was not assessed.
- No repository files, public shapes, decisions, or open rows changed. All temporary edits were restored and verified byte-for-byte against BASE. The private build directory was cleaned.

**Unverified:** exhaustive mutation sensitivity, golden authorship, and the full gate. No project changes were landed.

