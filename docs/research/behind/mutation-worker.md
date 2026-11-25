BASE: `6b4f043150396c4a86d9152271615eb5dc5a2e7c`

# Worker mutation audit

## 1. Results

The worker suite passed all 170 tests across its three binaries. Every test case killed at least one mutant, but **six behavioral faults survived the entire suite**, and independent tests exposed five malformed JSON inputs that the unmodified implementation accepts.

| Production file | Killed | Survived | Unviable | Timed out |
|---|---:|---:|---:|---:|
| `decisions.rs` | 69 | 4 | 4 | 0 |
| `memory.rs` | 45 | 5 | 7 | 0 |
| **Total** | **114** | **9** | **11** | **0** |

- Mutation score: **92.7%**, or **95.0%** after excluding three equivalent mutants.
- All nine survivors were replayed and survived again.
- Independent regression tests killed all six behavioral survivors and passed against BASE.
- Every unviable mutation had a compilable follow-up that was killed.

`cargo mutants` was unavailable, so the campaign used manually selected mutations. It does not represent an exhaustive enumeration.

### Evidence

| Artifact | Contents |
|---|---|
| [report.md](/private/tmp/claude-501/-Users-bardiasamiee-Developer-zirbana/886614f8-167d-45a6-86c0-14852d122e40/scratchpad/agents/mutation-worker/report.md) | Complete report |
| [test-matrix.tsv](/private/tmp/claude-501/-Users-bardiasamiee-Developer-zirbana/886614f8-167d-45a6-86c0-14852d122e40/scratchpad/agents/mutation-worker/test-matrix.tsv) | All 170 named cases, their behavior, oracle and killing mutants |
| [test-groups.md](/private/tmp/claude-501/-Users-bardiasamiee-Developer-zirbana/886614f8-167d-45a6-86c0-14852d122e40/scratchpad/agents/mutation-worker/test-groups.md) | All 53 test functions, grouped with their killing mutants |
| [mutants.tsv](/private/tmp/claude-501/-Users-bardiasamiee-Developer-zirbana/886614f8-167d-45a6-86c0-14852d122e40/scratchpad/agents/mutation-worker/mutants.tsv) | Every mutation attempt and survivor replay |
| [proposed-probes.rs](/private/tmp/claude-501/-Users-bardiasamiee-Developer-zirbana/886614f8-167d-45a6-86c0-14852d122e40/scratchpad/agents/mutation-worker/proposed-probes.rs) | Executed regression tests for surviving faults |

## 2. Survivors ranked by harm

### F1 — fault · `decisions.rs:166`, `memory.rs:86`

**A handler with no timeout can incorrectly lose its lease.**

D019:

```diff
- timeout.map_or(Duration::MAX, ...)
+ timeout.map_or(Duration::from_hours(24), ...)
```

M123:

```diff
- if let Some(timeout) = self.timeout
+ if let Some(timeout) = self.timeout.or(Some(Duration::from_hours(48)))
```

Both tests stop checking after one day, despite decisions [97] and [309] requiring renewal while the handler runs.

Append to the respective existing tests:

```rust
assert_eq!(
    renewals(None).nth(5_760),
    Some(Duration::from_secs(86_415))
);
```

```rust
assert_eq!(seen(queue.poll(at(172_800, 0)))?, None);
```

Both replacements were proven green on BASE and red on their respective mutants.

### F2 — fault · `memory.rs:118`

**An exhausted message can cause a poll to report no work while another message is ready.**

M088:

```diff
- continue;
+ return None;
```

The current test accepts an empty poll followed by due work because it compares both results without regard to order.

Decision [390] requires the exhausted read to go dead in the same step. Replace the existing poll assertions in `read_past_its_attempts_hands_the_work_to_no_handler_kills_it_and_hands_out_the_next_due`:

```rust
assert_eq!(
    seen(queue.poll(at(60, 0)))?,
    Some(Seen::Work {
        id: behind,
        attempt: 1,
        payload: json!({"n": 2}),
    })
);
assert_eq!(seen(queue.poll(at(60, 0)))?, None);
```

The independent probe failed on M088's first poll.

### F3 — fault · `memory.rs:147`

**Duplicate dead envelopes pass undetected.**

M106 inserts a duplicate envelope when the dead place already contains an entry. The existing test converts the results into a `BTreeSet`, discarding multiplicity.

Add before its set comparison:

```rust
assert_eq!(
    queue.dead().len(),
    2,
    "one dead envelope per terminal outcome"
);
```

The probe measured three envelopes instead of two. Decisions [95] and [115] supply the oracle.

### F4 — fault · `memory.rs:146`

**A supplied header can conceal the real cause of dead-lettering.**

M108:

```diff
- headers.insert("dead".to_owned(), cause.to_string());
+ headers.entry("dead".to_owned()).or_insert_with(|| cause.to_string());
```

Decisions [303] and [390] require the header to name the actual cause. Add:

```rust
#[rstest]
#[case(Outcome::Failed, "failed")]
#[case(Outcome::Retry { delay: None }, "attempts")]
fn dead_header_names_actual_outcome(
    #[case] outcome: Outcome,
    #[case] cause: &str,
) -> Result<(), Box<dyn Error>> {
    let mut queue = Memory::new(
        Retry {
            attempts: NonZero::<u32>::MIN,
            ..Retry::default()
        },
        None,
    );
    let id = queue.send(
        decoded(r#"{"payload":{},"headers":{"dead":"unrelated","tenant":"a"}}"#)?,
        at(0, 0),
    );

    assert!(matches!(
        queue.poll(at(0, 0)),
        Some(Poll::Work(w)) if w.id == id
    ));

    queue.complete(&id, NonZero::<u32>::MIN, outcome, at(0, 0));

    assert_eq!(queue.dead().len(), 1);
    let headers = &queue.dead()[0].headers;
    assert_eq!(headers.get("dead").map(String::as_str), Some(cause));
    assert_eq!(headers.get("tenant").map(String::as_str), Some("a"));
    Ok(())
}
```

The equivalent standalone probe passed BASE; M108 returned `"unrelated"` rather than `"failed"`.

### F5 — fault · `memory.rs:85`

**An unrepresentable due instant can incorrectly make work visible.**

M070:

```diff
- .is_ok_and(|due| due <= now)
+ .map_or(Timestamp::MAX <= now, |due| due <= now)
```

Decision [128] fixes visibility at the due instant, not a saturated timestamp.

```rust
#[test]
fn delayed_work_beyond_last_instant_stays_hidden()
    -> Result<(), Box<dyn Error>>
{
    let mut queue = Memory::new(Retry::default(), None);

    queue.send(
        decoded(r#"{"payload":{},"delay":"2s"}"#)?,
        Timestamp::MAX.checked_sub(Duration::from_secs(1))?,
    );

    assert!(queue.poll(Timestamp::MAX).is_none());
    Ok(())
}
```

BASE passed. M070 handed out the work at `Timestamp::MAX`.

### Equivalent survivors — refused

| Mutant | Change | Why no test should kill it |
|---|---|---|
| D026 | Replace Euclidean division with truncating division in calendar shifting | Both transformations preserve a Gregorian cycle and land within Croner's supported years. |
| D030 | Exclude `Timestamp::MIN` | The minimum timestamp is not a whole-minute cron slot. |
| D031 | Exclude `Timestamp::MAX` | The maximum timestamp is not a whole-minute cron slot. |

All three survived their replays. Croner 5.0.0, `src/lib.rs:194–200`, confirms support for years 1–5000.

## 3. Existing faults and tests to rebuild

### F6 — fault · `decisions.rs:38–70`

The derived decoders accept five inputs contrary to the closed message forms specified in decisions [101] and [114].

| Input | Expected | BASE |
|---|---|---|
| `{"completed":null}` | Refused | Accepted |
| `{"failed":null}` | Refused | Accepted |
| `{"retry":["10s"]}` | Refused | Accepted |
| `{"retry":[]}` | Refused | Accepted |
| `[{},null,null,{}]` as Send | Refused | Accepted |

The independent probes used fully consuming `serde_json::from_str`, not the existing test helper. All five failed.

Add these cases to the refusal tables and correct the production decoder. Serde JSON 1.0.154, `src/de.rs:1820–1869,2074–2097`, explains the positional-array and unit-null acceptance.

[Executed wire-form tests](/private/tmp/claude-501/-Users-bardiasamiee-Developer-zirbana/886614f8-167d-45a6-86c0-14852d122e40/scratchpad/agents/mutation-worker/forms-probes.rs)

### F7 — fault · `tests/messages.rs:17–20`

The `decoded` helper never checks whether the input ends after its first JSON value.

A diagnostic probe established that it accepts:

```text
"completed" "failed"
```

Both `Deserializer::end()` and `serde_json::from_str` refuse it.

Use the complete-value decoding already present in `tests/memory.rs:24–28`, then add trailing-value refusal cases. Decision [114] requires one JSON value.

This establishes a test-boundary fault, not a deployed binding fault.

### F8 — reduction · `tests/messages.rs:133–144`

The exact-string serialization test pins JSON object member order unnecessarily.

A behavior-preserving control reversed two `Envelope` field declarations. The suite returned **169 passed, 1 failed**; only this test failed.

Keep the original setup and replace its assertion with:

```rust
let encoded = serde_json::to_string(&work)?;

assert_eq!(
    serde_json::from_str::<Value>(&encoded)?,
    serde_json::from_str::<Value>(want)?
);

let fields: BTreeMap<
    String,
    BTreeMap<String, Box<serde_json::value::RawValue>>,
> = serde_json::from_str(&encoded)?;

assert_eq!(
    fields
        .get("work")
        .and_then(|work| work.get("payload"))
        .map(|payload| payload.get()),
    Some("[9007199254740993,1.00]")
);
```

The [replacement test](/private/tmp/claude-501/-Users-bardiasamiee-Developer-zirbana/886614f8-167d-45a6-86c0-14852d122e40/scratchpad/agents/mutation-worker/envelope-replacement.rs) passed BASE and the reordered control. It still killed D058, which omitted empty headers.

### F9 — fault · DESIGN [535], `docs/DESIGN.md:1766`

F4 of `docs/research/behind/dangling-2.md` remains unresolved.

Neither serialized `Open` nor serialized `Shutdown` exists. `Memory::new` and `Memory::shutdown` still accept parsed Rust values. Consequently, the suite cannot test the binding's opening and shutdown messages or their defaults and refusals.

Decision [96] explicitly defers holding `dead` until W3. The previous finding's proposed `Option<Duration>` is not established by that decision, which gives `dead` the default word `keep`.

## 4. Test inventory

The complete [case-level inventory](/private/tmp/claude-501/-Users-bardiasamiee-Developer-zirbana/886614f8-167d-45a6-86c0-14852d122e40/scratchpad/agents/mutation-worker/test-matrix.tsv) identifies every individual nextest case, including parameterized cases, its independent expected-value source and all its killing mutants.

The following summarizes the measured discrimination of each test group.

| Test behavior | Oracle | Targeted killing mutants |
|---|---|---|
| Retry exponential delay and cap | [94], calculated powers | D003–D006, D115 |
| Outcome and delivery count | [94–96], explicit outcomes | D001–D015 |
| Lease renewal and timeout boundary | [97,128], calculated offsets | D016–D018 |
| No-timeout renewal | [97,309] | D016, D017 |
| UTC cron slot arithmetic | [98], independent calendar walk | D027–D029, D114 |
| Timestamp limits | Jiff range | D032 |
| Cron field count and refusal | [98], expression and error kind | D033–D039 |
| Shutdown ordering | [116,117] | D020–D025 |
| Send, deduplication and key release | [128,131], independent payloads and keys | M063–M069, M127, M128 |
| Payload and header preservation | [114,115] | M089–M091, M100, M107, M129 |
| Timeout and lease lapse | [97,128] | M071–M076, M124 |
| Late-handler fencing | [129,130] | M092–M098 |
| Completion before any read | [129] | M134 |
| Spent delivery and next work | [390] | M086, M087 |
| Retry visibility and identity | [115,128,303] | M090, M126 |
| Terminal removal and dead place | [95,115,303] | D007–D009, M104, M105, M130 |
| Memory shutdown state | [116,117] | M077–M082, M125 |
| Duration parsing and refusal | [102,119] | D040–D045, D111, D116 |
| Outcome wire forms | [101,114], golden fixtures | D046, D050–D052, D117, D133 |
| Send wire forms | [101,114,119], golden fixtures | D047, D112, D113, D118–D121, D131, D132 |
| Poll wire forms | [114–116], golden fixtures | D053–D061 |

No test should be deleted merely because another shares its killing mutants. The distinct clock boundaries, input forms and read states justify the existing partitions.

**Unspecified:** conflicting terminal outcomes for the same still-current attempt, backward-moving supplied clocks, and zero delay or cap through the typed Rust API despite the wire's positive-time rule. The specification is also ambiguous on the application of the cap to an explicitly requested delay. No new tests were written for these choices.

## 5. Checks and closure

| Command | Exit | Result |
|---|---:|---|
| `cargo mutants --version` | 101 | Command unavailable |
| `cargo nextest run -p zirbana-worker --no-fail-fast` | 0 | Baseline: 170 passed; 1.99 s wall time |
| Manual mutation campaign | — | All mutants restored individually |
| Independent survivor probes | 100 on each mutant | All six behavioral survivors killed |
| Wire-form probes | 100 | Five existing decoder faults |
| Restored worker suite | 0 | 170 passed, 0 skipped; 0.93 s wall time |

No repository files or public shapes changed. The production files, tests and persisted regression fixture were compared byte-for-byte with BASE after mutation. Temporary probes were removed from the private copy, and its build directory was deleted.

**New STANDARD section 08 row:**

> The worker's serialized `Open` and `Shutdown` of decision [535] are absent, and the derived wire decoders accept unit-null and positional-array forms against [101,114]; use closed object/word decoding, positive-time/default cases and strict complete-value tests in the next worker pass.

No existing decision needs amendment or open row closes.

**Spec contradictions:** `docs/DESIGN.md:1332,1345,1766`; `docs/ARCHITECTURE.md:341–342`.

**Unverified:** the workspace gate, native bindings and non-memory stores. The proposed changes must pass `mise run gate` when landed. An exhaustive automated mutation pass remains unrun until `cargo mutants` is installed.