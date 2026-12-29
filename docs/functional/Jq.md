# [FUNCTIONAL_JQ]

Use [jq 1.8](https://jqlang.org/manual/v1.8/) to turn JSON inputs into a stream of values. Design each filter around the shape and number of results its caller needs. Use [Bash](Bash.md) for process lifetimes and pipeline status.

## [01]-[REPORTS]

[`zirbana run follow`](../../crates/infrastructure/deployment/requests/runs.rs) takes a run ID and an optional environment. It waits for the run to finish. With `--json`, the CLI writes the [report](../../crates/infrastructure/deployment/runs.rs) directly to standard output. Read `.status.state` for the run outcome and `.events[].phase.status` for individual changes. A failed change on an earlier attempt can appear in a successful run.

To list withheld changes for one page, pass the run ID as `id` and the environment name as `environment`.

```bash
set -o pipefail
zirbana run follow "$id" "$environment" --json |
    jq -c '
        . as {$id, $environment}
        | .events[]
        | select(.phase.status == "withheld")
        | {$id, $environment, sequence, attempt, address, needs: .phase.needs}
    '
```

Binding `$id` and `$environment` before iterating keeps both in scope as `.` changes from the report to each event. Each row includes the event's sequence, the attempt that produced it and the unmet dependencies. Pages without withheld changes produce no rows.

For a caller that fetches the next page, filter only the event list. Supply the phase status with `--arg status "$status"`. This [update](https://jqlang.org/manual/v1.8/#update-assignment) keeps the run outcome, any failure details and the page cursor even when no event matches.

```jq
.events |= map(select(.phase.status == $status))
```

Keep the environment and run ID with the position you save for replay. After processing the page, apply `select(.end != null and .cursor < .end) | .cursor` to the report. Pass the result as `--after` even if the event filter matched nothing. When the cursor filter emits nothing, stop paging.

`--progress json` sends [live notifications](../../crates/infrastructure/deployment/requests/progress.rs) to standard error alongside any diagnostics. Separate the JSON notifications from diagnostic text before passing them to jq. Use `select(.kind == "runEvent") | {environment, id, sequence}` to extract each position. Live events can continue beyond the page in the report. To recover a missing event, call `run follow` again with `--after` set to the last sequence you processed before the gap.

`run cancel` and `run resume` return the observed state without waiting for completion. Their reports include events only when given `--after`. Zero in `.end` means the run finished without recorded events. When `.end` is `null`, read `.status.state`. For `"queued"`, `"running"` or `"cancelling"`, use `run follow` to wait for completion.

Failed and cancelled runs can lack a final sequence when the worker could neither save progress nor read that sequence. Keep the outcome and pause pagination until the event pages are readable and their claims have ended. To [read the next stored page](../design/releases.md#03-interruption) without starting another attempt, use `run follow` for the same run with `--after` set to the last sequence you processed without a gap, or zero if you processed none.

## [02]-[CARDINALITY]

jq runs a filter once per input. In `f, g`, both filters receive the same input and jq emits the results of `f` followed by those of `g`. In `f | g`, jq runs `g` once for each result of `f`. Collect the results only where a consumer needs an array.

| [INDEX] | [FILTER]                                    | [OUTPUTS_PER_PAGE]                     |
| :-----: | :------------------------------------------ | :------------------------------------- |
|  [01]   | `.events`                                   | One array, possibly empty              |
|  [02]   | `.events[]`                                 | One object per event                   |
|  [03]   | `first(.events[])`                          | One event or no output                 |
|  [04]   | `.events[0]`                                | One event or `null`                    |
|  [05]   | `[.events[] \| .attempt, .sequence]`        | One flat array, attempt then sequence  |
|  [06]   | `[.events[] \| [.attempt, .sequence]]`      | One array of pairs                     |
|  [07]   | `any(.events[]; .phase.status == "failed")` | One boolean, `false` for an empty page |

Object constructors combine every output of each field with every output of the others. For a page of `n` events, `{address: .events[].address, sequence: .events[].sequence}` pairs each address with every sequence and produces `n × n` objects. Use `.events[] | {address, sequence}` to keep each event's fields together. When a field produces no output, the constructor emits no object.

- Use `map(f)` to collect all outputs from each element of an array or value of an object into one array
- Use `map_values(f)` to retain the container kind. Each member gets the first output of `f` and disappears on `empty`
- Use `select(p)` with a single boolean per input. `select` emits the input once for each true result of `p`
- Use `limit(n; g)` or `skip(n; g)` to take or skip results of a generator. Both count outputs at that stage of the pipeline
- Use `all(g; p)` when every item must satisfy a predicate. An empty stream gives `true`

## [03]-[PRESENCE]

[Absence and failure](../quality/API.md#02-outcomes) need separate representations. In an object, `.field` returns `null` for a missing key and for a key holding `null`. Use `has("field")` when that difference changes the answer. A filter that returns `empty` contributes no value at all.

Only `false` and `null` are false in a condition. Zero, empty text, empty arrays and empty objects are true. To retain the `resumed` flag even on a fresh start, select started events by their tag.

```jq
.events[]
| select(.phase.status == "started")
| {sequence, address, resumed: .phase.resumed}
```

`a // b` emits every result of `a` except `false` and `null`. Only when none remain does it evaluate `b`. On an array of optional values, `.[] | . // $default` supplies a default for each false or null item. In `.[] // $default` the entire array contributes one default only when no other value survives.

- Use `values` to discard `null` while preserving `false`
- Use `first((.field | values), $default)` for a missing or null field that can hold `false`
- Use `first((select(has("field")) | .field), $default)` to default only when the key is absent
- Use `.field?` when an incompatible input may be skipped. The optional operator suppresses errors and still returns `null` for a missing key
- Use `?//` between alternative binding patterns for different shapes. Errors in the body can cause jq to retry the next pattern

## [04]-[FUNCTIONS]

Pass a filter when the operation has to run on each item. Pass a value when every item uses the same choice. In the following projection, `$address` binds once per address supplied at the call and `project` runs on each matching event.

```jq
def changes($address; project):
    .events[]
    | select(.address == $address)
    | project;

changes($target; {sequence, attempt, phase})
```

Supply `$target` with `--arg target "$address"`. When a generator supplies a value parameter, jq runs the body once per generated value. For functions with more than one value parameter, jq runs the body for every combination of their values.

- Bind `expression as $value | body` to reuse a result. The body receives the original input as `.`
- Put parentheses around a compound expression before `as` to bind its entire result
- Define a reusable filter before its callers. Keep a private step inside the definition that uses it
- Use `-f` for a program in a file. Put shared definitions in a `.jq` module. The importing program supplies the final expression

## [05]-[OBJECTS_AND_PATHS]

Project only the fields the caller needs. To keep the rest of the input intact, update a path. Assignments produce a new value and leave earlier bindings unchanged.

| [INDEX] | [EXPRESSION]                      | [EFFECT]                                             |
| :-----: | :-------------------------------- | :--------------------------------------------------- |
|  [01]   | `pick(.id, .status.state)`        | Preserve nesting and fill missing fields with `null` |
|  [02]   | `{id, state: .status.state}`      | Give the selected fields a new shape                 |
|  [03]   | `.state = .status.state`          | Read the right side from the whole report            |
|  [04]   | `.status \|= .state`              | Read the right side from the old `status` object     |
|  [05]   | `del(.events[].phase.failure)`    | Remove the selected fields                           |
|  [06]   | `.events \|= map({sequence, at})` | Replace the event list with its projected rows       |

Plain assignment `=` emits a complete result for each value on its right. Update assignment `|=` keeps the first result for each selected path and deletes that path on `empty`. When only some members should change, select them on the left. A `select` on the right can delete every member that fails the predicate.

- Use `.[$key]` to read a string key, including an address with punctuation. Use `{($key): .}` to construct a keyed object
- Use `to_entries` when a calculation needs both key and value. Use `with_entries(f)` to rebuild an object after changing its entries
- Use `path(.status.state)` for a known path and `paths(type == "boolean")` for paths to all nested booleans
- Pass a path array to `getpath` or `setpath`. Array indices are numbers and object keys are strings
- Use `walk(f)` for a bottom-up transformation when the same rule applies at every depth

## [06]-[REDUCTIONS]

For a stream of nonoverlapping pages from one run, count stored events by phase with one accumulator. Invoke jq with `-n` so `inputs` sees the first page too.

```bash
jq -n '
    reduce (inputs | .events[].phase.status) as $status ({}; .[$status] += 1)
'
```

Each update receives the running counts as `.`. For a new status, `.[$status]` returns `null`. Since `null` is the identity for `+`, the count starts at 1. With no input, `reduce` returns the initial object. Counts include every event for a resource across all attempts.

- Use `foreach stream as $item (initial; update; extract)` for running results. Emit one accumulator from each update
- Use `add(generator)` for a sum, concatenation or merge. An empty generator gives `null`. Seed a numeric sum with `add(0, generator)`
- Use `group_by(.attempt, .address)` to collect rows by both keys. The result follows key order
- Use `max_by(.sequence)` within a group to select its latest event. Decide ties explicitly when the ordering key can repeat
- Keep the environment and run ID with the sequence when merging runs. Resumption continues the sequence across attempts

For repeated lookups, [`INDEX` and `JOIN`](https://github.com/jqlang/jq/blob/jq-1.8.1/src/builtin.jq) differ in how they handle keys. `INDEX` converts keys to strings and keeps the last row for each key. `JOIN` uses the key as supplied. Convert a numeric sequence with `tostring` at lookup.

Pass a JSON array of sequence numbers with `--argjson sequences "$sequences"`. The filter emits one object per requested sequence in order, including repeats. A sequence outside this page gives `null` for `event`.

```jq
INDEX(.events[]; .sequence) as $events
| JOIN($events; $sequences[]; tostring; {sequence: .[0], event: .[1]})
```

Pass a cursor through unchanged. When [`have_literal_numbers`](https://jqlang.org/manual/v1.8/#have_literal_numbers) returns true, the jq build can preserve the digits of an input integer until arithmetic converts it to a double. Rounding can give distinct sequence numbers the same lookup key.

## [07]-[INPUT_AND_OUTPUT]

jq normally parses one JSON value at a time and applies the filter to each. Use `-s` when the operation needs all inputs as an array. To process a single large document incrementally, `--stream` emits path and leaf pairs and path-only closing events. Empty containers count as leaves. With `--stream-errors`, handle parse errors as separate message and path pairs.

- Use `--arg` for strings and `--argjson` for JSON values. Access all named arguments through `$ARGS.named`
- Use `--rawfile` for a file's text and `--slurpfile` for an array of its JSON documents
- Use `-c` for one JSON value per line. With `-r`, jq writes embedded newlines as line breaks
- Use `--raw-output0` for NUL-delimited strings. jq refuses a string containing NUL in that mode
- Use `@csv` or `@tsv` on arrays of fields with `-r`. Use `--unbuffered` when a reader needs each result immediately

## [08]-[FAILURES]

Scope `try expression catch handler` to the operation that can fail. Inside `catch`, `.` is the error. Bind the source identity before `try` if the handler needs it. A handler around a whole generator ends that generator at its first error. Put the handler inside the traversal to continue with the next independent item.

Use `error(value)` for a failure the caller can handle and `error` to rethrow the current error. At a program entry, `halt_error(code)` writes its input to standard error without adding a newline and exits with the chosen code.

On normal completion, `jq -e` uses the last output. It exits with 1 for `false` or `null`, 4 when no result was produced and 0 for any other value. Use a single predicate over the intended scope when the caller needs one decision. An earlier result can reach the reader before a later parse or evaluation failure.
