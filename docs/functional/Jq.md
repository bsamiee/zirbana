# [FUNCTIONAL_JQ]

Use jq where a workflow step, a build or a script reads or writes JSON. This guide covers the forms our filters need, and the [manual](https://jqlang.org/manual/v1.8/) has the rest of the language. Use [Bash](Bash.md) for the processes around a filter.

## [01]-[PROGRAMS]

Find out which program will read the filter. Tools that accept jq syntax differ in what they know.

| [INDEX] | [PLACE]                                  | [PROGRAM]        | [DIFFERENCE]                                                       |
| :-----: | :--------------------------------------- | :--------------- | :----------------------------------------------------------------- |
|  [01]   | Nix, runners with Ubuntu 26.04 or macOS  | `jq` 1.8         | Every form of this guide                                           |
|  [02]   | Runners with Ubuntu 24.04, `ubuntu-slim` | `jq` 1.7         | No `add(f)`, `skip`, `trim`, `trimstr`, `toboolean` or `@urid`     |
|  [03]   | `gh --jq`                                | `gojq`           | Sorted keys, no `keys_unsorted` or `$__loc__`, `gh` has no `--arg` |
|  [04]   | `yq`                                     | Its own language | No `def` or `reduce`                                               |
|  [05]   | Hosts and most containers                | None             | Program that sent the script decodes the reply                     |

- Convert TOML and YAML with `yq -p toml -o json` and compute in jq
- Put parentheses around an operator in an object value, `{size: (.size + 1)}`. jq 1.7 refuses it without them
- Keep a short filter inline in single quotes. Give one with definitions a `.jq` file beside its workflow
- Load definitions with `jq -L <folder> 'include "<file>"; <entry>'`. The file defines, and the command line names the entry

Keep the text of a filter constant. Whatever the shell sets into it runs as code.

| [INDEX] | [VALUE]                        | [FORM]                                                 |
| :-----: | :----------------------------- | :----------------------------------------------------- |
|  [01]   | Text                           | `--arg name "$name"`, read as `$name`                  |
|  [02]   | Number, list or object         | `--argjson ports "$ports"`                             |
|  [03]   | Secret, any value in `gh --jq` | `$ENV.TOKEN`                                           |
|  [04]   | Content of a file              | `--rawfile` for text, `--slurpfile` for JSON documents |
|  [05]   | Object of all named arguments  | `jq -n --arg id "$id" '$ARGS.named'`                   |
|  [06]   | Path chosen by the caller      | `getpath($path)` with `--argjson path '["auth","id"]'` |

## [02]-[SHAPES]

Parse a name once into a record and read every fact about it from one table row.

```jq
def lookup($table): $table[.] // error("\(.) is none of \($table | keys)");

def engine:
    . as $name
    | (capture("^engine-(?<os>[a-z]+)-(?<cpu>[a-z0-9]+)$") // error("\($name) names no engine"))
    | (.cpu | lookup({arm64: "aarch64", x64: "x86_64"})) as $arch
    | (.os | lookup({darwin: {system: "apple-darwin"}, linux: {system: "unknown-linux-musl", wheel: "--zig"}}))
    | {artifact: $name, target: "\($arch)-\(.system)", wheel: (.wheel // "")};

{include: map(engine)}
```

`capture` yields nothing for another name, and `map` would leave that item out without a word. An unknown key gives `null`, and the target would read `null-apple-darwin`. `// error(…)` stops at both. With one row per system, a new system states its target and its options in one place.

- Take a value as a parameter `$name` and a filter as `name`. The filter runs on the input of each place that uses it
- `{name, state: .status.state}` picks and renames. `{($key): .value}` computes the key
- Fields that yield more than one value make one object for each. Fields that yield nothing remove the whole object
- Add a part under a condition as `[{type: "file"}, (select($account != "") | {account: $account})] | add`
- `a + b` replaces fields at the top level. `a * b` merges nested objects and replaces arrays
- Change a document in place, `(.apps[] | select(.name == $name) | .image) = $image`. All other fields stay
- Keep `select` on the left of an update. `.apps[] |= select(.name == $name)` deletes the other apps
- Pass 64-bit IDs through unchanged. jq keeps their digits until arithmetic rounds them to a double

## [03]-[STREAMS]

Decide how many results each step yields. A filter runs once per input, `f | g` runs `g` once per result of `f`, and `f, g` yields the results of both.

| [INDEX] | [FILTER]                                    | [YIELDS]                                 |
| :-----: | :------------------------------------------ | :--------------------------------------- |
|  [01]   | `.apps`                                     | One array, or `null` for a missing field |
|  [02]   | `.apps[]`                                   | One value per app                        |
|  [03]   | `.apps[] \| select(.port)`                  | Apps with a port, possibly none          |
|  [04]   | `[.apps[] \| .name]`, `.apps \| map(.name)` | One array                                |
|  [05]   | `first(.apps[] \| select(.port))`           | One app or nothing                       |
|  [06]   | `any(.apps[]; .state == "failed")`          | One boolean, `false` without apps        |
|  [07]   | `all(.apps[]; .state == "ready")`           | One boolean, `true` without apps         |

Take apart files with different roles by their order.

```bash
jq -n --arg type application/vnd.oci.image.manifest.v1+json \
    '{schemaVersion: 2, mediaType: $type, config: input, layers: [inputs]}' config.json layers.json
```

`-n` starts without an input. `input` takes the first document and `[inputs]` the rest. Without `-n`, jq has already read the first one into `.`, and `inputs` misses it.

- Use `-s` when the filter needs all documents as one array. `. as [{$version}]` then takes fields from the first
- Use `reduce inputs as $row (…)` for a total over many documents. It holds one document at a time
- Use `INDEX(.id)` once for repeated lookups. It turns keys into text, so read with `$rows[$id | tostring]`
- Use `group_by(.app)` for rows and `reduce .[].state as $state ({}; .[$state] += 1)` for counts
- Bind a value before the input changes, `. as {$id} | .apps[] | {$id, name}`

## [04]-[DECISIONS]

Decide by the kind of answer: a value from a table, a part that is there or not, or a refusal.

| [INDEX] | [DECISION]                    | [FORM]                                                      |
| :-----: | :---------------------------- | :---------------------------------------------------------- |
|  [01]   | Value by key                  | `{x64: "x86_64"}[$cpu] // error("no target for \($cpu)")`   |
|  [02]   | Choice by one condition       | `(select(.version \| contains("-")) \| "next") // "latest"` |
|  [03]   | First rule that matches       | `first((select(.a) \| "x"), (select(.b) \| "y"), "z")`      |
|  [04]   | Change under a condition      | `select(.port == null) \|= del(.route)`                     |
|  [05]   | Name out of a set             | `select(.state \| IN("failed", "cancelled"))`               |
|  [06]   | By type                       | `(arrays \| map(.id)), (objects \| [.id])`                  |
|  [07]   | Default that keeps `false`    | `first(.enabled \| values, true)`                           |
|  [08]   | Missing key apart from `null` | `has("port")`                                               |

- `a // b` replaces `false` as well as `null`. Use it on fields that cannot hold `false`
- `0`, `""`, `[]` and `{}` count as true. Test `.apps | length > 0` for a list with content
- `.port` gives `null` for a missing key and fails on a text or a list. `.port?` skips those inputs in silence

## [05]-[FAILURE]

Refuse a document before the first result leaves. jq writes each result as it goes, and a later error cannot take it back.

```bash
jq -r '
    (select($ENV.TAG != "v\(.version)") | error("tag \($ENV.TAG) names another version than \(.version)")),
    "name=\(.name)",
    "version=\(.version)"
' package.json >>"$GITHUB_OUTPUT"
```

`select` lets the document through to `error` when the tag differs and yields nothing when it fits. Only then do the other lines follow.

| [INDEX] | [STATUS] | [MEANING]                                    |
| :-----: | :------: | :------------------------------------------- |
|  [01]   |   `0`    | Filter ran, also without any input or result |
|  [02]   |   `1`    | With `-e`, last result was `false` or `null` |
|  [03]   |   `2`    | Wrong option or unreadable file              |
|  [04]   |   `3`    | Filter does not compile                      |
|  [05]   |   `4`    | With `-e`, no result                         |
|  [06]   |   `5`    | Uncaught `error` or input that is no JSON    |

- Read a required field with `jq -er .id`. Without `-e`, a missing field prints the text `null` and an empty input prints nothing, both with status 0
- Behind `curl`, set `pipefail`. Otherwise a failed request looks like an empty document
- Name the subject in `error("app \(.name) has no port")`. The message is all a reader of the log gets
- Put `try` around one item, `map(try read catch {error: .})`. Around the whole list it ends at the first failure
- Exit with a number the caller knows through `halt_error(65)`, which prints its input to standard error

## [06]-[OUTPUT]

Choose the output by what the next reader can split without guessing.

| [INDEX] | [READER]                     | [FORM]                                                                      |
| :-----: | :--------------------------- | :-------------------------------------------------------------------------- |
|  [01]   | One variable                 | `id=$(jq -er .id <file)`                                                    |
|  [02]   | List without NUL, `lastpipe` | `jq --raw-output0 '.apps[].name' \| mapfile -d '' -t names`                 |
|  [03]   | List without NUL, `sh`       | `jq --raw-output0 … \| xargs -0r <program> --`                              |
|  [04]   | Variables and lists in Bash  | `words=$(jq -r '@sh "id=\(.id) names=(\(.names))"' <file) && eval "$words"` |
|  [05]   | `$GITHUB_OUTPUT`             | `"matrix=\({include: .} \| tojson)"` with `-r`                              |
|  [06]   | One document per line        | `-c`                                                                        |
|  [07]   | Query of a URL               | `"\($url)?audience=\($audience \| @uri)"`                                   |

- Leave `@tsv` to programs that decode it. `read` in shell leaves the escapes `\t` and `\n` in the text
- Print everything a step needs from one run of jq. A second run parses the same document again

## [07]-[SMELLS]

| [INDEX] | [SMELL]                                                       | [REBUILD]                                        |
| :-----: | :------------------------------------------------------------ | :----------------------------------------------- |
|  [01]   | Tables with the same keys side by side                        | One table whose rows hold every fact of a key    |
|  [02]   | `{…}[$key]` without an answer for a miss                      | `// error(…)`, or `// ""` where absence is valid |
|  [03]   | `with_entries(select($name != ""))` over a constant condition | Part added under the condition                   |
|  [04]   | `split("-")` and positions                                    | `capture` with names                             |
|  [05]   | Filter in double quotes, with values of the shell inside      | Single quotes, `--arg`, `$ENV` or `getpath`      |
|  [06]   | Token passed with `--arg`                                     | `$ENV.TOKEN`                                     |
|  [07]   | `if … then … else empty end`, `else . end`                    | `select(…) \| …`, `select(…) \|= …`              |
|  [08]   | `.[] \| select(.id == $id)` for each of many IDs              | `INDEX(.id)` once                                |
|  [09]   | `[f] \| length > 0`                                           | `isempty(f) \| not`                              |
|  [10]   | One jq process per field, or per turn of a loop               | One filter over the stream, one output           |
|  [11]   | JSON written with `printf` or a here-document                 | `jq -n` with arguments                           |
|  [12]   | `2>/dev/null \|\| true` behind a filter                       | `?` or `//` at the one field that can be absent  |
