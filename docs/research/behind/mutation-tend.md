BASE: `01a8f6b4653521859ce67096aafbcf5ba8dea128`

# Mutation audit of tend and supervisor

**One actual defect, fourteen reproducible surviving mutations.** Of the 303 existing target test cases, 302 killed at least one mutant. The remaining test constructs the refusal it asserts without calling the planner.

Twelve proposed regression cases passed on BASE and collectively killed all fourteen survivors. A separate regression exposed a defect in BASE itself.

## 1. Results

| Planner file            | Killed  | Survived | Unviable | Timed out |
| :---------------------- | :------ | :------- | :------- | :-------- |
| `tend.rs`               | 36      | 7        | 21       | 0         |
| `supervisor.rs`         | 41      | 5        | 27       | 0         |
| `supervisor/launchd.rs` | 24      | 1        | 15       | 0         |
| `supervisor/systemd.rs` | 28      | 1        | 19       | 0         |
| **Total**               | **129** | **14**   | **82**   | **0**     |

The audit tested 225 distinct mutation candidates across 240 runs, including survivor replays and one repeated edit. The executable mutation score was **90.2%**.

### Evidence

| Artifact                                                                                                                                                                   | Contents                                                            |
| :------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | :------------------------------------------------------------------ |
| [Full test table](/private/tmp/claude-501/-Users-bardiasamiee-Developer-zirbana/886614f8-167d-45a6-86c0-14852d122e40/scratchpad/agents/mutation-tend/tests.tsv)            | Every registered test case, behavior, oracle and killing mutant IDs |
| [Test families](/private/tmp/claude-501/-Users-bardiasamiee-Developer-zirbana/886614f8-167d-45a6-86c0-14852d122e40/scratchpad/agents/mutation-tend/test-families.md)       | Grouped index of the full table                                     |
| [Mutation ledger](/private/tmp/claude-501/-Users-bardiasamiee-Developer-zirbana/886614f8-167d-45a6-86c0-14852d122e40/scratchpad/agents/mutation-tend/mutants.tsv)          | Every attempt, source location, result and failing test             |
| [Regression proofs](/private/tmp/claude-501/-Users-bardiasamiee-Developer-zirbana/886614f8-167d-45a6-86c0-14852d122e40/scratchpad/agents/mutation-tend/proposal-kills.tsv) | The proposed cases that killed each survivor                        |

### Commands

`cargo nextest run -p zirbana-tests -p zirbana-planner`

- Before mutation: 2,297 passed, exit 0, 3.702 seconds.
- After restoration: 2,297 passed, exit 0, 13.390 seconds.

Cargo-mutants 27.1.0 ran with:

```sh
cargo mutants --in-place --test-tool nextest \
  --package zirbana-planner \
  --test-package zirbana-tests \
  --test-package zirbana-planner \
  --file 'crates/planner/src/{tend.rs,supervisor.rs,supervisor/*.rs}' \
  --baseline skip --caught --unviable \
  -- -E 'test(tend::) | test(supervisor::)'
```

The automatic run exited 0 after five minutes, with 50 killed and 78 unviable candidates. Of the latter, 63 failed only denied warnings and 15 failed Rust type checking. Narrower, compilable mutations supplemented the automatic run.

The filter prevented the metrics snapshot from registering changes to source size as behavioral kills.

## 2. Actual defect

**F1 `fault` — `crates/planner/src/tend.rs:138–139`, DESIGN [241], [252], [230].**

The sweep compares an engine copy's path against raw supervisor file bytes. When XML escapes a character in the path, the sweep incorrectly considers the copy unreferenced.

The following generated timer exposed the fault on unchanged BASE:

```rust
#[test]
fn own_copy_named_by_rendered_timer_with_xml_escaped_home_stays()
    -> io::Result<()>
{
    let home = std::path::Path::new("/Users/a&b");
    let version = "1.5.0";
    let jobs = zirbana_planner::supervisor::timer(
        Os::Macos,
        zirbana_document::Scope::User,
        home,
        version,
    )?;
    let held = Held {
        copies: BTreeMap::from([(
            version.to_owned(),
            home.join(".zirbana/engine/1.5.0/zirbana"),
        )]),
        jobs,
        ..Held::default()
    };
    assert_eq!(trimmed(Os::Macos, &held), Trim::default());
    Ok(())
}
```

The test failed with exit 100:

```text
left:  Trim { copies: {"1.5.0"}, rotated: {}, removed: {} }
right: Trim { copies: {}, rotated: {}, removed: {} }
```

The copy is named by the timer and must stay. The comparison must account for the supervisor's serialized executable path rather than looking for its unescaped filesystem representation.

This is a confirmed planner defect, not a claim that a live deletion occurred.

[Failing regression](/private/tmp/claude-501/-Users-bardiasamiee-Developer-zirbana/886614f8-167d-45a6-86c0-14852d122e40/scratchpad/agents/mutation-tend/escaped-copy-regression.rs)

## 3. Survivors ranked by harm

Every survivor passed the original suite twice and failed under its proposed regression. The linked source files contain the complete, tested regression code:

- [Tend regression additions](/private/tmp/claude-501/-Users-bardiasamiee-Developer-zirbana/886614f8-167d-45a6-86c0-14852d122e40/scratchpad/agents/mutation-tend/tend-proposed.rs)
- [Supervisor regression additions and replacement](/private/tmp/claude-501/-Users-bardiasamiee-Developer-zirbana/886614f8-167d-45a6-86c0-14852d122e40/scratchpad/agents/mutation-tend/supervisor-proposed.rs)

| Finding                                          | Surviving mutation                                                                                                                            | Regression and specification                                                                                                  |
| :----------------------------------------------- | :-------------------------------------------------------------------------------------------------------------------------------------------- | :---------------------------------------------------------------------------------------------------------------------------- |
| **F2 `fault`** `tend.rs:65`                      | H008 makes reading a valid deadline file conditional on the presence of a deadline label. A container can be removed prematurely.             | `valid_file_governs_even_when_label_is_missing`. DESIGN [487], [432].                                                         |
| **F3 `fault`** `tend.rs:89`                      | J011 returns the first container with every renewal row's name and deadline. Traffic readings can become associated with the wrong container. | `renewal_carries_the_same_container_as_its_name_and_deadline`. DESIGN [228].                                                  |
| **F4 `fault`** `supervisor.rs:153`               | H016 changes `Ok(located)` to `Ok(located.into_iter().take(1).collect())`. Successfully located daemons beyond the first disappear.           | `all_found_programs_are_returned`. DESIGN [232], [441].                                                                       |
| **F5 `fault`** `supervisor.rs:236`               | H021 changes `loaded.keys()` to `loaded.keys().take(1)`. Additional orphan jobs remain loaded.                                                | `every_listed_orphan_is_removed`. DESIGN [431].                                                                               |
| **F6 `fault`** `tend.rs:23`                      | H001, H002 and H003 independently change the expiry, session and probe listing filters. No target test calls `listed`.                        | `sweep_lists_all_three_independent_label_filters`. DESIGN [223], [229], [252].                                                |
| **F7 `fault`** `supervisor.rs:102,327`           | J018 and J019 replace rejection of non-UTF-8 paths with lossy conversion. Rendered paths can identify something other than the supplied path. | `non_utf8_home_refuses_rendered_files_and_timer`. STANDARD section 03, row [47].                                              |
| **F8 `fault`** `launchd.rs:100`, `systemd.rs:87` | J020 and J021 interpret a zero log limit as the positive minimum. Logs rotate where no limit is stated.                                       | `zero_log_limit_states_no_limit`. DESIGN [485].                                                                               |
| **F9 `fault`** `tend.rs:66,88`                   | H005 compares deadlines in whole seconds. J001 discards fractional seconds when returning the label deadline.                                 | `deadline_before_now_in_the_same_second_is_past`, `renewal_keeps_fractional_deadline_from_label`. DESIGN [226], [228], [252]. |
| **F10 `fault`** `supervisor.rs:148`              | H015 substitutes the daemon ID for the missing program's name. Existing refusal fixtures give both identical names.                           | `actual_refusal_names_distinct_daemon_program_and_host`. DESIGN [419].                                                        |

[Exact mutant diffs and findings in the durable report](/private/tmp/claude-501/-Users-bardiasamiee-Developer-zirbana/886614f8-167d-45a6-86c0-14852d122e40/scratchpad/agents/mutation-tend/report.md)

## 4. Tests to rebuild or delete

### F11 `fault` — `tests/src/supervisor.rs:657`

`refusal_of_a_program_its_host_lacks_names_the_daemon_the_program_and_local` constructs its own refusal through `unfound("sync", "sync")`.

It cannot detect a fault in `located`. Replace it with this regression:

```rust
#[test]
fn actual_refusal_names_distinct_daemon_program_and_host()
    -> Result<(), Failure>
{
    let document = local(
        r#"{"id":"daemon:sync","command":["syncd"]}"#
    )?;
    let got = commands_located(&document, Os::Linux, &[])?
        .err()
        .map(Vec::from);

    assert_eq!(got, Some(vec![unfound("sync", "syncd")?]));
    assert_eq!(
        got.as_ref()
            .and_then(|refusals| refusals.first())
            .map(ToString::to_string)
            .as_deref(),
        Some("`daemon:sync` names program `syncd`, which `local` does not hold")
    );
    Ok(())
}
```

H015 survived the original test and was killed by this replacement.

### F12 `fault` — `tests/src/tend.rs:301`

The renewal test converts each result to:

```rust
(name.to_owned(), deadline.as_second())
```

This discards both the source container and the fractional timestamp. J001 and J011 demonstrate that faults in either output go undetected.

Retain the existing renewal partitions and add the two tested regressions that compare complete timestamps and associate distinct container IDs, names and deadlines.

### F13 `reduction` — `tests/src/tend.rs:216,119,236`

| Delete                     | Retain                                       | Evidence                                                                                                       |
| :------------------------- | :------------------------------------------- | :------------------------------------------------------------------------------------------------------------- |
| `created_a_year_before`    | `created_a_second_before_the_previous_sweep` | Both kill M049, M056, M057 and M058. Both exercise the same age partition; the latter tests its boundary.      |
| `label_past_and_file_past` | `of_a_container_this_sweep_removes`          | Both kill M044, M050, M052, M053, M060 and J012. Their deadline arrangement and expected sweep are equivalent. |

Neither deletion requires a replacement test. The deletions themselves have not been applied or rerun.

The plan tests' expected rendered payloads are not independently written goldens. They test the contract that `planned` returns the files produced by `files` for the selected act. Separate rendering tests provide the independent fixture comparison.

## 5. Restoration and outstanding evidence

No production source, public shape, generated file, DESIGN decision or open STANDARD row changed.

- Every target source and test file was restored byte-for-byte to BASE.
- Every survivor was replayed independently.
- The proposed regression cases passed together on BASE and killed all corresponding survivors.
- The escaped-path regression remains red on BASE.
- The private build directory was removed.

The confirmed specification contradiction is `crates/planner/src/tend.rs:138–139` against `docs/DESIGN.md:1472,1483,1461`. No specification amendment is needed.

**Unspecified cases**

- Conflicting positive log limits in two files naming one daemon.
- An unknown, manually written `zirbana.renew` word.
- Malformed Docker listings without identification or creation fields.

No tests were invented for these cases.

**Unverified:** Live removal and rotation behavior, outside the permitted packages. The corresponding trial is:

```sh
cargo nextest run -p zirbana-live-tests -P live \
  -E 'binary_id(zirbana-live-tests::tend_sweeps_this_computer)'
```

**Unverified:** The 63 warning-blocked automatic candidates under relaxed lint caps, and preservation of all existing kills after the proposed redundant-case deletions. The former can be settled by rerunning cargo-mutants with `--cap-lints true`; the latter requires applying the two deletions in a private archive and replaying the recorded mutations.

The complete [report.md](/private/tmp/claude-501/-Users-bardiasamiee-Developer-zirbana/886614f8-167d-45a6-86c0-14852d122e40/scratchpad/agents/mutation-tend/report.md) contains the findings, exact survivor diffs, specification line references and regression evidence.