BASE: `06bd633418b97f57b088099321c4b7f306de256e`

## 1. Results

The original suite passed **178/178 tests in 2.88 seconds**. All 178 individually named test cases subsequently failed under at least one mutation.

The audit uncovered **12 genuine surviving faults and one overspecified test**. Each surviving fault was reproduced against the original suite and killed by a verified regression test.

| Production file | Killed  | Survived | Unviable | Timed out |
| :-------------- | :------ | :------- | :------- | :-------- |
| `decisions.rs`  | 78      | 7        | 7        | 0         |
| `memory.rs`     | 40      | 6        | 4        | 0         |
| **Total**       | **118** | **13**   | **11**   | **0**     |

The raw totals include two contract-equivalent controls: one killed incorrectly and one survived correctly. Excluding them leaves 117 killed faults and 12 survivors.

Cargo Mutants 27.1.0 initially produced 32 kills and 21 unviable mutations in 61 seconds. Retrying the unviable mutations with capped lints recovered ten additional kills. The remaining eleven were genuine compilation failures involving incompatible types, missing `Default` implementations, constant evaluation, or invalid let-chain syntax.

### Evidence

- [Complete mutation ledger](../mutation-worker-2/mutants.tsv)
- [All 178 test cases, behaviors, oracles, and killing mutants](../mutation-worker-2/test-matrix.tsv)
- [Original survivor replays](../mutation-worker-2/replay-original.tsv)
- [Regression test replays](../mutation-worker-2/replay-proposed.tsv)
- [Paste-ready memory tests and replacement](../mutation-worker-2/proposed-memory.rs)
- [Paste-ready message tests](../mutation-worker-2/proposed-messages.rs)

## 2. Ranked findings

Every genuine survivor below passed the original 178 tests twice. Its proposed regression test passed against BASE and failed against the mutant.

| Finding            | BASE location     | Mutation                                                             | Decision     | Regression test                                                 |
| :----------------- | :---------------- | :------------------------------------------------------------------- | :----------- | :-------------------------------------------------------------- |
| **F1 fault — N20** | `memory.rs:133`   | Normalize numeric IDs of 10 or greater before completion             | [115], [129] | `completion_matches_the_later_issued_id_as_text`                |
| **F2 fault — M63** | `memory.rs:95`    | Insert `queued.headers.clear()` on timeout                           | [115]        | `timeout_redelivery_keeps_original_headers_and_enqueue_instant` |
| **F2 fault — M64** | `memory.rs:95`    | Insert `queued.enqueued = now` on timeout                            | [115]        | Same                                                            |
| **F3 fault — M40** | `memory.rs:70`    | Replace a waiting message's headers on duplicate send                | [131], [301] | `keyed_delayed_send_cannot_replace_original_headers`            |
| **F4 fault — N13** | `decisions.rs:54` | Default an omitted individual `attempts` field to four               | [96], [535]  | `each_omitted_retry_field_gets_its_own_default`                 |
| **F4 fault — N14** | `decisions.rs:57` | Default an omitted individual `cap` field to four minutes            | [96], [535]  | Same                                                            |
| **F5 fault — M44** | `memory.rs:88`    | Replace checked due-time `.is_ok_and(...)` with `.map_or(true, ...)` | [128]        | `delay_past_last_timestamp_remains_hidden`                      |
| **F6 fault — M22** | `decisions.rs:45` | Add `#[serde(alias = "other")]` to `Memory`                          | [101], [535] | `opening_requires_a_known_source`                               |
| **F6 fault — N12** | `decisions.rs:28` | Default an absent source to `Memory`                                 | [535]        | Same                                                            |
| **F7 fault — N15** | `decisions.rs:30` | Accept zero timeout                                                  | [102], [119] | `opening_rejects_zero_time_at_its_field`                        |
| **F7 fault — N16** | `decisions.rs:56` | Accept zero retry cap                                                | [102], [119] | Same                                                            |
| **F7 fault — N17** | `decisions.rs:72` | Accept zero shutdown grace                                           | [102], [119] | `shutdown_rejects_zero_grace_at_its_field`                      |

The exact mutation diffs and execution logs are preserved in `manual-logs/`.

### F8 fault — `tests/memory.rs:284–288`

The invalid-completion cases assume the allocator issues `1` first. They do not establish that `0`, `01`, and `+1` are actually the intended invalid identities.

O01 changed only:

```diff
- let id = self.issued.to_string();
+ let id = (self.issued - 1).to_string();
```

The suite failed `id_never_issued` because `0` was legitimately issued. Neither [115] nor [129] fixes an ID's initial numeric value.

M65 started allocation at ten and passed everything, leaving the supposed alternate-spelling cases disconnected from the actual issued ID. N20 demonstrated the resulting detection gap.

Replace the hardcoded IDs with distinct text derived from the issued ID, and exercise alternate spellings of a later-issued ID. The replacement passed with O01 and failed with both canonicalization mutations.

### F9 decision — `decisions.rs:36–45`, `DESIGN.md:1332,1673`

A direct contract probe accepted:

```json
{"source":{"store":"memory","extra":true}}
```

Decision [101] requires unknown-field refusal. Decision [442] explicitly permits positional records and externally tagged null unit variants, but does not explicitly permit unknown fields beside an internally tagged unit variant.

Serde 1.0.229's `InternallyTaggedUnitVisitor`, in `src/private/de.rs:2990–2994`, discards every map entry.

If the current behavior is intended, amend [442]:

> A fieldless internally tagged `Source` variant also ignores keys beside its tag, as serde derives it; every other unknown field is refused.

Otherwise retain the existing refusal requirement and rebuild the source decoder accordingly. This is a confirmed specification discrepancy, not a surviving mutation.

## 3. Test sensitivity

The linked case matrix enumerates every parameterized case and every observed killing mutation. The following table identifies the tested behavior, source of its expected value, and representative relevant kills by test family.

### `decisions.rs`

| Test family                                                                            | Oracle                                   | Mutants            |
| :------------------------------------------------------------------------------------- | :--------------------------------------- | :----------------- |
| `retry_delay_doubles_from_one_second_up_to_its_cap`                                    | [94], calculated delays                  | A02–A06            |
| `retry_delay_starts_at_one_second_doubles_and_never_falls_or_passes_its_cap`           | [94], doubling relation                  | A02–A06            |
| `lease_renews_every_fifteen_seconds_until_its_timeout`                                 | [97], independent step walk              | M07                |
| `cron_slot_is_the_nearest_named_minute_of_the_utc_calendar_each_way`                   | [98], independent calendar walk          | M11, M12           |
| `outcome_and_attempt_decide_what_follows`                                              | [94–96], explicit outcomes               | M01–M05            |
| `lease_renews_at_half_its_length_and_never_at_or_after_timeout`                        | [97], boundary offsets                   | M07–M09            |
| `lease_with_no_timeout_renews_every_fifteen_seconds_from_its_start`                    | [97], [309], literal offsets             | M10                |
| `lease_renews_last_at_the_largest_multiple_of_fifteen_seconds_before_its_timeout`      | [97], [309], maximum-duration arithmetic | M07, M08, M10      |
| `cron_slot_of_an_instant_is_read_in_utc`                                               | [98], Gregorian calendar instants        | M11, M12           |
| `cron_slot_past_the_instants_a_timestamp_holds_is_none`                                | [98], timestamp range                    | A18, A25, A27      |
| `cron_expression_of_other_than_five_fields_is_refused_with_its_text_and_count`         | [98], literal counts                     | A32, M14           |
| `invalid_or_slotless_cron_expression_is_refused_with_its_text_and_cause`               | [98], croner refusal classes             | A32, M13           |
| `shutdown_hands_out_nothing_until_its_grace_ends_then_cancels_what_runs_and_ends_last` | [116–117], exact result sequence         | A13, A15, A16, M38 |

### `memory.rs`

| Test family                                                                               | Oracle                                | Mutants       |
| :---------------------------------------------------------------------------------------- | :------------------------------------ | :------------ |
| `work_holds_the_id_its_send_returned_and_the_instant_it_was_sent`                         | [115], original enqueue time          | M45           |
| `delayed_message_is_hidden_until_its_delay_has_passed`                                    | [128], boundary times                 | M43           |
| `keyed_send_returns_the_message_that_waits_out_its_delay_and_leaves_its_delay_as_it_was`  | [128], [301], hand trace              | M39, M42      |
| `keyed_send_returns_the_message_its_handler_holds_and_changes_none_of_it`                 | [131], original payload/headers       | M39, M41      |
| `keyed_send_returns_the_message_that_waits_for_its_retry`                                 | [131], hand trace                     | M39           |
| `key_is_free_again_once_its_message_finishes_and_every_other_key_still_names_its_message` | [131], distinct keys                  | M53, M54      |
| `sends_of_one_key_share_one_message_and_every_other_send_is_its_own`                      | [301], equality relation              | M30, M39      |
| `headers_a_send_carries_reach_its_work_and_its_dead_envelope`                             | [115], [303], literal maps            | M58           |
| `payload_reaches_its_work_its_retry_and_its_dead_envelope_as_the_text_its_send_held`      | [114], input lexemes                  | M29           |
| `work_stays_held_while_a_handler_with_no_timeout_runs`                                    | [309], hand trace                     | M23           |
| `timeout_cancels_work_and_its_lease_lapses_one_lease_after_its_last_renewal`              | [97], [128], calculated offsets       | M07, M46, M47 |
| `work_due_later_holds_back_neither_due_work_nor_its_timeout`                              | §10, [128], hand trace                | M48, M66      |
| `timeout_seen_late_ends_the_lease_one_lease_after_its_last_renewal`                       | [97], calculated lapse                | M46           |
| `late_handler_changes_nothing_the_next_reader_holds`                                      | [129], fenced completion              | M50           |
| `complete_before_any_read_changes_nothing`                                                | [129], hand trace                     | M50           |
| `complete_naming_no_read_of_a_held_message_changes_nothing`                               | [115], [129], partially overspecified | M50, M52      |
| `holder_whose_lease_lapsed_completes_with_no_poll_between`                                | [130], hand trace                     | N18           |
| `lapsed_handler_with_no_second_reader_still_completes`                                    | [130], hand trace                     | M51           |
| `read_past_its_attempts_hands_the_work_to_no_handler_kills_it_and_hands_out_the_next_due` | [390], delivery count                 | M49, M57      |
| `completed_work_is_removed_and_never_cancelled_handed_out_or_dead`                        | [95], hand trace                      | M01           |
| `work_retried_after_a_delay_returns_once_that_delay_from_its_complete_has_passed`         | [128], calculated delay               | M55           |
| `retried_work_keeps_its_id_and_the_instant_it_was_sent`                                   | [115], original envelope              | M45           |
| `thrown_work_waits_one_second_then_two_never_past_its_cap`                                | [94], calculated delays               | A02, A03      |
| `thrown_work_is_handed_out_on_each_attempt_and_dies_on_its_last`                          | [94–96], literal attempts             | M04, M49, M57 |
| `failed_work_goes_to_the_dead_place_on_its_first_attempt_and_stays_readable`              | [95], [303], hand trace               | M02, M58      |
| `dead_place_keeps_each_dead_envelope_as_it_was_sent`                                      | [115], original envelopes             | M56, M59      |
| `shutdown_with_nothing_running_ends_poll_at_once_and_for_good`                            | [116–117], hand trace                 | A13, A51      |
| `timeout_cancels_running_work_inside_a_shutdown_grace`                                    | [97], [128], timing                   | M62           |
| `shutdown_hands_out_nothing_while_work_runs_in_its_grace_then_cancels_it_and_ends`        | [116–117], hand trace                 | M38, M61      |
| `work_completed_in_its_grace_ends_poll_before_the_grace_does`                             | [117], hand trace                     | A49, A51      |
| `shutdown_cancels_every_running_piece_before_it_ends`                                     | [117], both running IDs               | M61           |
| `shutdown_asked_again_moves_neither_its_grace_nor_its_end`                                | [116–117], original grace             | M60           |

### `messages.rs`

| Test family                                                                         | Oracle                         | Mutants                |
| :---------------------------------------------------------------------------------- | :----------------------------- | :--------------------- |
| `handler_answer_decodes_from_its_golden_message`                                    | [114], golden forms            | M18, M19, M21          |
| `send_decodes_into_its_payload_key_delay_and_headers`                               | [114–115], literals            | M29–M31                |
| `delay_of_a_retry_or_a_send_reads_a_document_time_or_null`                          | [102], [119], unit conversions | A33, N01               |
| `delay_of_a_retry_or_a_send_outside_a_time_above_zero_is_refused_at_its_field`      | [102], [119], invalid values   | M15, M16               |
| `handler_answer_outside_its_forms_is_refused_at_its_path`                           | [101], [114], invalid shapes   | M17, M20, N02–N06, O03 |
| `send_outside_its_form_is_refused_at_its_field`                                     | [101], invalid keys and paths  | M27, M28, N08–N11, O02 |
| `worker_opens_from_its_message_with_the_defaults_of_what_it_leaves_out`             | [96], [535], default literals  | M04, M05, M23          |
| `shutdown_asked_decodes_into_its_grace`                                             | [321], [535], grace literals   | M06                    |
| `opening_outside_its_form_is_refused_at_its_field`                                  | [101], [535], unknown fields   | M24, M25               |
| `shutdown_asked_with_a_field_it_lacks_is_refused_at_that_field`                     | [101], unknown field           | M26                    |
| `work_writes_its_payload_as_sent_beside_no_header_and_an_instant_to_the_nanosecond` | [114–115], exact wire values   | M36, M37               |
| `poll_result_encodes_as_its_golden_message`                                         | [114–116], golden forms        | M33–M35, N07           |

The duplicate-field tests genuinely detected acceptance, not merely alternate errors. O02 decoded the duplicate key as `"b"` and O03 decoded the duplicate retry delay as 20 seconds. Both tests failed.

## 4. Verified replacements and additions

The two Rust files contain the complete test code, ready to paste into the existing test modules using their existing imports and helpers.

- [Message additions](../mutation-worker-2/proposed-messages.rs) cover all omitted retry-field combinations, the required closed source, and zero-time refusals at each field.
- [Memory additions and replacement](../mutation-worker-2/proposed-memory.rs) cover original headers on deduplication, metadata on timeout redelivery, overflowing due times, and exact issued-ID matching.

For example, the overflow test that kills M44 is:

```rust
#[test]
fn delay_past_last_timestamp_remains_hidden() -> Result<(), Box<dyn Error>> {
    let mut queue = Memory::new(decoded(BARE)?);
    let now = Timestamp::MAX.checked_sub(Duration::from_secs(1))?;
    let id = queue.send(decoded(r#"{"payload":{},"delay":"2s"}"#)?, now);
    assert_eq!(seen(queue.poll(now))?, None);
    assert_eq!(seen(queue.poll(Timestamp::MAX))?, None);
    Ok(())
}
```

The new tests passed 191/191 with the original suite retained. Replacing rather than duplicating the overspecified ID test produced **188/188 passing tests under the original compiler flags**.

No other test warrants deletion. Late completion with and without a preceding poll exercises distinct stored states. The example-based renewal, cron, and backoff boundaries complement their generated-input tests rather than merely repeating them.

## 5. Closure

- Finding F4 of the older `dangling-2.md` report is largely superseded. `Open` and `Shutdown` exist, and [96] explicitly defers decoding `dead` until W3.
- Backwards-moving timestamps and repeated completion of the same attempt while already awaiting retry remain unspecified. No tests were written to fix either behavior.
- No production files, project tests, generated files, or decisions were changed. No `STANDARD.md` section 08 row closes.
- The only corrected test-oracle error during the audit was the unknown-store refusal path: it is `source.store`, not `source`. The further replay confirmed the corrected assertion.
- Every mutant was undone. The production and test files were verified byte-for-byte against BASE. The restored suite passed 178/178 in 1.07 seconds, and the private build folder was removed.

**Unverified:** eventual binding enforcement of the single-JSON-value contract and behavior of the PostgreSQL and Valkey stores. These lie outside the tested crate.

