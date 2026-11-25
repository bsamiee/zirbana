# [MUTATION_STORE]

The first run of `.claude/briefs/mutation.md`, by `codex` on 2026-11-24 at `1bea4d8`, over `tests/src/store.rs` and the two files of `crates/store`: 64 mutants written by hand, since `cargo mutants` is not installed, 47 killed and 16 surviving. Its report follows as returned, then the tests it proposes and ran. A finding for `.claude/briefs/land.md`, and the file leaves when its last finding is landed.

BASE: `1bea4d8` — `trial-mutation-store`

## 1. Results

The baseline passed all **2,233 tests** in 13.54 seconds, including 56 store cases. The target files matched the named commit byte-for-byte.

`cargo mutants --version` reported no such command. Manual mutation testing used:

```sh
cargo nextest run -p zirbana-tests -p zirbana-store \
  -E 'test(/^store::/)'
```

| File | Killed | Survived | Unviable | Timed out |
|---|---:|---:|---:|---:|
| `record.rs` | 44 | 4 | 1 | 0 |
| `file.rs` | 3 | 12 | 0 | 0 |
| **Total** | **47** | **16** | **1** | **0** |

Every survivor survived a separate replay. The raw kill rate was **74.6%** of viable mutants, including equivalent and unspecified variants. It is not an exhaustive mutation score.

Nine proposed regression tests passed against BASE. Their mutation runs confirmed the findings below.

Evidence and complete, paste-ready tests:

- [Mutation ledger](mutants.tsv of the run, kept in its scratch folder)
- [Proposed Rust tests](proposed-tests.rs of the run, kept in its scratch folder)
- [Proposal verification results](proposal-verification.tsv of the run, kept in its scratch folder)
- [Individual mutant diffs and logs](mutant-logs of the run, kept in its scratch folder)

## 2. Existing tests

Each parameterized case is listed in its declared order. The mutation ledger identifies exact runner names.

| Test | Behavior and oracle | Mutants killed by case |
|---|---|---|
| `a_backend_s_record_and_its_lock_sit_in_store_of_the_engine_s_folder` | Literal paths, decision 455 | User scope and hyphenated backend: F01–03 each |
| `a_golden_record_reads_as_its_value` | Handwritten JSON and independently constructed values, 455 | Full: R01–06, R46; unstarted: R01–04, R46 |
| `a_record_printed_shows_no_secret_of_an_instance_or_a_share` | Fixture text absent, STANDARD ledger 48 | R44, wrong reason |
| `the_full_record_is_written_as_the_full_golden_record` | Independent JSON golden, 455 | R01–07 |
| `each_form_of_empty_reads_back_as_written` | Equality to original record, 455 | No instance: R35; secrets alone: R07, R36–37; port/no share: R07, R37; no structure: R07, R39, R45; no share secret: R07, R38 |
| `a_field_the_engine_would_drop_on_its_next_write_is_refused_at_its_path` | Literal diagnostic path, `record.rs:86` | See §2.1 |
| `an_instance_the_record_lacks_takes_a_secret_of_each_word_its_member_names_in_its_form` | Explicit slots and prescribed format, 286 | Password: R17, R40; admin/KEK: R16–18, R40 |
| `an_instance_the_record_holds_keeps_its_secrets_ports_and_shares_while_its_volume_holds_its_data` | Original record unchanged, 286, 360 | R13–15 |
| `an_instance_held_and_one_lacked_keep_and_draw_in_one_command` | Original value and newly required slots, 286 | R10, R13–14, R17, R40 |
| `an_instance_no_command_wants_stays_in_the_record_with_its_volume` | Original record unchanged, 456, 362 | R13 |
| `a_held_instance_takes_each_secret_its_part_now_reads_and_keeps_every_other` | Original values and prescribed new key format, 286 | R13–14, R16, R18, R40 |
| `a_held_instance_lacking_a_secret_while_its_volume_holds_data_is_lost` | Exact typed loss, 456 | R09, R11 |
| `a_volume_of_another_backend_s_part_of_the_same_name_holds_no_password_of_this_one` | Exact desired instance and format, 456 | R10, R17, R40 |
| `a_record_lost_while_its_volume_holds_the_password_is_refused_naming_each_instance_and_volume` | Literal loss set, 456 | One: R11; two: R11–12; beside new instance: R10–11 |
| `a_record_holding_other_instances_but_not_this_one_is_lost_alike` | Exact typed loss, 456 | R11 |
| `what_the_store_draws_for_a_part_is_what_its_containers_read` | Catalog consumer accepts required slots | PostgreSQL, cache, stream: R40 each; SeaweedFS: R18, R40 |
| `drawn_secrets_hold_digits_and_letters_of_both_cases` | Length and character classes, 286 | R17, R40; class distribution not independently demonstrated |
| `no_kept_port_before_a_first_start_leaves_nothing_to_replace` | Empty port maps unchanged, 360 | R41 |
| `a_kept_port_another_process_holds_leaves_the_record_and_is_named_replaced` | Asymmetric literal ports and complete record, 332, 360, 459 | Free: R19; unrelated port: R19, R41; server, pooler, cache: R19–23 each; two: R19–24 |
| `the_hash_is_sha_256_over_the_form_and_each_file_by_name_and_bytes_in_name_order` | Independently calculated SHA-256, 363, 462 | R25–26, R28–31, R33–34 |
| `files_given_in_another_order_hash_alike` | Order invariance, 363 | R27 |
| `any_change_of_the_form_or_the_folder_changes_the_hash` | Change relation, 363, 462 | Form: R25; rename: R29, R33; bytes: R28, R33; removal: R33; empty addition: R32–33; bytes moved: R28; name-to-content: R31 |
| `every_record_reads_back_as_written` | Equality to generated input, 455 | R07, R35–39, R45 |
| `drawn_keeps_what_is_held_draws_what_is_lacked_and_refuses_what_is_lost` | Set-difference model and value conservation, 286, 456 | R09–18, R40 |

The absolute SHA-256 golden was reproduced independently using Python's `hashlib` and eight-byte big-endian length fields.

### 2.1 Decoding refusal cases

| Case | Killed |
|---|---|
| Unknown record field | R01, R08b |
| Unknown instance field | R01–04, R08b |
| Unknown share field | R01–05, R08b |
| Repeated instance | R02–04, R08b |
| Repeated instance secret | R01, R08b |
| Repeated port | R01–02, R08b |
| Repeated share | R01–03, R05, R08b, R45 |
| Repeated share secret | R01–04, R08b |
| Unknown secret word | R01–02, R08b |
| Trailing text | R01, wrong reason |

R08b changed the diagnostic path while retaining the refusal. The first nine cases detected that change.

## 3. Findings ranked by consequence

### F1 — `fault` — `crates/store/src/file.rs:44–58`

**The target suite never calls `updated`.** Consequently, major faults in its transaction behavior survived.

| Mutant | Change and consequence | Verified replacement test |
|---|---|---|
| F10 | Write prior state instead of new state | File transaction |
| F07 | Return busy rather than wait for the lock | Concurrent update |
| F12 | Use `persist_noclobber` rather than `persist`, preventing replacement | File transaction |
| F08 | Incorrect missing-file branch | File transaction |
| F11 | Return the old rather than the committed state | File transaction |
| F09 | Identify the folder rather than the unread record | Corrupt record |
| F06 | Create a surplus nested directory | File transaction |

**Spec:** `DESIGN.md:1597,1686`, decisions 366 and 455.

The complete implementations in `proposed-tests.rs` are:

- `file_transaction_persists_returns_and_replaces_exactly_the_next_record`
- `concurrent_update_waits_then_reads_the_first_committed_record`
- `corrupt_record_reports_its_own_file_without_overwriting_it`

All passed at BASE and each named mutant subsequently failed its corresponding test with exit 100. The transaction test also checks the permission mode and inode change.

These gaps belong to the specified packages. `live-tests/tests/store_keeps_a_record.rs` already tests several of these filesystem behaviors; the mutation run did not establish whether those tests detect the mutants.

The proposed concurrent test uses a bounded observation after the first command acquires its lock. Its result remains scheduling-sensitive. Retain the independent process-level case until that limitation is resolved.

### F2 — `fault` — `crates/store/src/file.rs:20–23`

F13 truncated the diagnostic to its first lost instance. The existing tests check typed `Lost` values but never render `StoreError::Lost`.

**Spec:** `DESIGN.md:1687`, decision 456.

Add the verified `lost_diagnostic_names_every_instance_and_volume` test. It constructs two losses with distinct instance and volume names and requires all four names to appear without pinning incidental wording.

BASE passed; F13 failed.

### F3 — `fault` — `crates/store/src/record.rs:102–114`

The existing suite does not distinguish drawing nothing from drawing and discarding an unused value.

R47 consumed an unused random value on refusal. R48 consumed one for each requested entry, including ones already held. Both survived both runs.

**Source:** `record.rs:102`; decision 286, `DESIGN.md:1517`.

Add the verified `refusal_does_not_consume_randomness` and `kept_values_do_not_consume_randomness` tests. Each compares the supplied generator with an independently initialized generator of the same seed after the operation.

Both pass at BASE and fail on their respective mutants. This establishes observable generator use, not entropy quality or the operating-system random source used by callers.

### F4 — `fault` — `tests/src/store.rs:242–246`

The trailing-text test accepts an unrelated error at the root path.

R42 changed the underlying error's classification while preserving its path. The test passed twice.

Pinned `serde_json-1.0.154/src/error.rs:54–80` independently establishes that trailing characters are a syntax error.

Replace the trailing-text row with:

```rust
#[test]
fn trailing_text_refuses_a_valid_prefix_as_syntax() -> Result<(), Failure> {
    let prefix = br#"{"instances":{}}"#;
    assert!(decoded(prefix)?.instances.is_empty());

    assert_matches!(
        decoded(br#"{"instances":{}} {"instances":{}}"#),
        Err(error)
            if error.path().to_string() == "."
                && error.inner().is_syntax()
    );

    Ok(())
}
```

Verified green at BASE and red under R42.

### F5 — `fault` — `tests/src/store.rs:203–208`

The Debug test requires `portfolio` to appear. R44 substituted a harmless, fully redacted record summary, yet the test failed.

This is a specificity failure, not a successful detection of secret exposure. The original fixture also exercises only a subset of generated secret categories.

Replace it with the verified `debug_omits_every_fixture_secret`, which checks the full, unstarted and cache-share fixtures and does not constrain incidental Debug layout.

The replacement passed both BASE and R44. The source of the original expectation is the explicit redaction contract and `secrecy-0.10.3/src/lib.rs:141–145`.

### F6 — `fault` — `tests/src/store.rs:421–429`

The case `bytes_moved_between_two_files` does not test its intended framing ambiguity: the second filename still separates the two contents.

It survived R31, which omitted length framing, and failed only when file contents were omitted.

Replace this case with `file_content_boundaries_distinguish_two_pieces` in the proposed tests. The new case uses two synthetic folder representations to distinguish the file-content boundaries. It passed BASE and failed R31.

The absolute hash golden and name-to-content case already detect missing framing. This is therefore a repair to a misleading partition, not an entirely missing global detector.

## 4. Remaining survivors

| Mutant | Change | Finding |
|---|---|---|
| F14 | Changed the file durability barrier | Ordinary read-back cannot establish crash durability |
| F15 | Changed the directory durability barrier | Requires an ordered-I/O or crash-recovery oracle |
| F04 | Changed loss diagnostic wording | Equivalent under decision 456; required names remain |
| F05 | Changed unread diagnostic wording | Exact wording unspecified |
| R43 | Omitted absent optional structure rather than emitting `null` | Absence spelling unspecified |

`tempfile-3.27.0/src/file/mod.rs:738–741` explicitly states that persistence does not synchronize file contents or the containing directory. F14 and F15 therefore merit a durability trial, but neither a normal read-back test nor an assertion against source text would establish that property.

Decision 462, `DESIGN.md:1693`, specifies the retained hash for a development database share, not how an absent optional hash must be represented. Do not add a golden that arbitrarily settles R43.

## 5. Other test-quality findings

- The catalog compatibility cases detect missing required entries, but `machine(...).is_some()` does not establish the values of emitted container variables. The catalog additionally has a KeyValue/Valkey form at `crates/catalog/src/lib.rs:156` that this table does not exercise.
- The deterministic empty-form examples overlap with the round-trip property, but each guarantees a separate boundary. Retain them.
- The hash ordering relation survived reverse sorting, while the independent absolute digest killed it. Both tests serve distinct purposes.
- The character-class test proved its length assertion detects faults; the mutation runs did not independently establish sensitivity to each character-class condition.

## 6. Close

All original target files were restored byte-for-byte against BASE. The restored store suite passed all 56 cases in 0.220 seconds with the fixed property seed and failure persistence disabled.

No production, manifest, specification or public shape changed. The proposed tests were exercised only in the private copy. No held patch or design decision amendment is required.

The first diagnostic-path mutant was unviable because of `let_underscore_drop`; the corrected mutant compiled and was killed. No compilation failure was counted as a successful detection.

**Unverified:**

- Direct sensitivity to every parser safeguard and credential redaction or randomness mechanism. This campaign did not exercise security-weakening mutations.
- Filesystem live coverage, outside the specified packages: `cargo nextest run -p zirbana-live-tests --ignore-default-filter -E 'binary_id(zirbana-live-tests::store_keeps_a_record)'`.
- Crash durability. No existing crash oracle in the specified packages settles it.
- Full lint and gate acceptance of the proposed tests. They compiled and ran, but no project change was made.
- Post-exit build-folder removal. The direct removal command was rejected by the execution harness; the directing `sol.sh` wrapper explicitly performs that cleanup after this report.

## Proposed tests, as the run wrote and ran them

```rust
// Proposed additions to tests/src/store.rs (uses existing fixture helpers).
use zirbana_store::{StoreError, updated};

#[tokio::test]
async fn file_transaction_persists_returns_and_replaces_exactly_the_next_record() -> Result<(), Box<dyn std::error::Error>> {
    use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
    let folder = tempfile::Builder::new().prefix("zirbana-trial-trial-mutation-store-").tempdir()?;
    let backend = Name::try_new("tools")?;
    let [file, lock] = files(folder.path(), &backend);
    let expected = full()?;
    let next = expected.clone();
    let returned = updated(folder.path(), &backend, move |held| {
        assert!(held.instances.is_empty());
        Ok(next)
    }).await?;
    assert_eq!(plains(&returned), plains(&expected));
    assert_eq!(plains(&decoded(&fs_err::read(&file)?)?), plains(&expected));
    let first = fs_err::metadata(&file)?;
    assert_eq!(first.permissions().mode() & 0o777, 0o600);
    let next = unstarted()?;
    let want = next.clone();
    let returned = updated(folder.path(), &backend, move |held| {
        assert_eq!(plains(held), plains(&expected));
        Ok(next)
    }).await?;
    assert_eq!(plains(&returned), plains(&want));
    assert_eq!(plains(&decoded(&fs_err::read(&file)?)?), plains(&want));
    assert_ne!(first.ino(), fs_err::metadata(&file)?.ino());
    let entries = fs_err::read_dir(folder.path().join("store"))?.map(|entry| entry.map(|entry| entry.path())).collect::<Result<BTreeSet<_>, _>>()?;
    assert_eq!(entries, BTreeSet::from([file, lock]));
    Ok(())
}

#[tokio::test]
async fn corrupt_record_reports_its_own_file_without_overwriting_it() -> Result<(), Box<dyn std::error::Error>> {
    let folder = tempfile::Builder::new().prefix("zirbana-trial-trial-mutation-store-").tempdir()?;
    let backend = Name::try_new("tools")?;
    let [file, _] = files(folder.path(), &backend);
    fs_err::create_dir_all(folder.path().join("store"))?;
    let corrupt = b"{\"instances\":";
    fs_err::write(&file, corrupt)?;
    let result = updated(folder.path(), &backend, |_| panic!("change must not run for an unread record")).await;
    assert_matches!(result, Err(StoreError::Unread { file: path, source }) if path == file && source.inner().is_eof());
    assert_eq!(fs_err::read(file)?, corrupt);
    Ok(())
}

#[test]
fn lost_diagnostic_names_every_instance_and_volume() -> Result<(), Box<dyn std::error::Error>> {
    let mut lost = NEVec::new(Lost { instance: Name::try_new("postgres")?, volume: "volume-a".into() });
    lost.push(Lost { instance: Name::try_new("valkey-cache")?, volume: "volume-b".into() });
    let rendered = StoreError::Lost(lost).to_string();
    for word in ["postgres", "valkey-cache", "volume-a", "volume-b"] {
        assert!(rendered.contains(word), "missing {word}");
    }
    Ok(())
}

#[tokio::test]
async fn concurrent_update_waits_then_reads_the_first_committed_record() -> Result<(), Box<dyn std::error::Error>> {
    use std::sync::mpsc;
    use std::time::Duration;
    let folder = tempfile::Builder::new().prefix("zirbana-trial-trial-mutation-store-").tempdir()?;
    let backend = Name::try_new("tools")?;
    let (entered, entered_rx) = mpsc::channel();
    let (release, release_rx) = mpsc::channel();
    let next = full()?;
    let want = next.clone();
    let first_folder = folder.path().to_owned();
    let first_backend = backend.clone();
    let first = tokio::spawn(async move {
        updated(&first_folder, &first_backend, move |_| {
            entered.send(()).map_err(std::io::Error::other)?;
            release_rx.recv().map_err(std::io::Error::other)?;
            Ok(next)
        }).await
    });
    tokio::task::spawn_blocking(move || entered_rx.recv()).await??;
    let (started, started_rx) = mpsc::channel();
    let (finished, finished_rx) = mpsc::channel();
    let second_folder = folder.path().to_owned();
    let second = tokio::spawn(async move {
        started.send(()).map_err(std::io::Error::other)?;
        let result = updated(&second_folder, &backend, |held| Ok(held.clone())).await;
        let _ = finished.send(());
        result
    });
    let early = tokio::task::spawn_blocking(move || {
        started_rx.recv()?;
        Ok::<_, mpsc::RecvError>(finished_rx.recv_timeout(Duration::from_millis(250)).is_ok())
    }).await??;
    release.send(())?;
    first.await??;
    let second = second.await?;
    assert!(!early, "the second command returned before the first's release");
    assert_eq!(plains(&second?), plains(&want));
    Ok(())
}

#[test]
fn trailing_text_refuses_a_valid_prefix_as_syntax() -> Result<(), Failure> {
    let prefix = br#"{"instances":{}}"#;
    assert!(decoded(prefix)?.instances.is_empty());
    assert_matches!(decoded(br#"{"instances":{}} {"instances":{}}"#), Err(error) if error.path().to_string() == "." && error.inner().is_syntax());
    Ok(())
}

#[test]
fn refusal_does_not_consume_randomness() -> Result<(), Refusal> {
    use rand::Rng as _;
    let wanted = [Part { instance: Name::try_new("postgres")?, volume: "volume-a", secrets: PASSWORD }];
    let mut actual = StdRng::seed_from_u64(456);
    let mut expected = StdRng::seed_from_u64(456);
    assert_matches!(drawn(&Record::default(), &wanted, &BTreeSet::from(["volume-a".into()]), &mut actual), Err(lost) if lost.len().get() == 1);
    assert_eq!(actual.next_u64(), expected.next_u64());
    Ok(())
}

#[test]
fn kept_values_do_not_consume_randomness() -> Result<(), Failure> {
    use rand::Rng as _;
    let held = full()?;
    let wanted = [Part { instance: Name::try_new("postgres")?, volume: "volume-a", secrets: PASSWORD }];
    let mut actual = StdRng::seed_from_u64(286);
    let mut expected = StdRng::seed_from_u64(286);
    let after = drawn(&held, &wanted, &BTreeSet::from(["volume-a".into()]), &mut actual).map_err(Failure::Lost)?;
    assert_eq!(plains(&after), plains(&held));
    assert_eq!(actual.next_u64(), expected.next_u64());
    Ok(())
}

#[test]
fn file_content_boundaries_distinguish_two_pieces() {
    assert_ne!(structure_hash(FORM, [("a", b"b".as_slice()), ("b", b"".as_slice())]), structure_hash(FORM, [("a", b"".as_slice()), ("b", b"b".as_slice())]));
}

#[test]
fn debug_omits_every_fixture_secret() -> Result<(), Failure> {
    for record in [full()?, unstarted()?, shop()?] {
        let rendered = format!("{record:?}");
        for instance in record.instances.values() {
            let secrets = instance.secrets.values().chain(instance.shares.values().flat_map(|share| share.secrets.values()));
            for secret in secrets {
                assert!(!rendered.contains(secret.expose_secret()), "Debug printed a fixture secret");
            }
        }
    }
    Ok(())
}
```
