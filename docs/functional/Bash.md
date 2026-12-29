# [FUNCTIONAL_BASH]

Use [Bash 5.3](https://www.gnu.org/software/bash/manual/bash.html) to assemble command arguments, connect streams and collect process results. Keep decisions about a deployment in the [operation that owns them](../quality/Architecture.md). Use [jq](Jq.md) to transform a JSON report.

## [01]-[ARGUMENTS]

Keep each argument in one array element until Bash starts the program. For a [local command](../design/development.md#04-commands), supply the project folder as `project`, the app address as `app` and the program with its arguments as the script's positional parameters.

```bash
session=(zirbana -C "$project" exec "$app" --)
exec "${session[@]}" "$@"
```

Bash's `exec` replaces the script with the CLI. Inside `session`, `exec` names the [operation](../../crates/infrastructure/deployment/requests/access.rs) that takes every word after `--` as part of the command. Quoting `"$@"` preserves empty arguments, embedded newlines and literal `*` characters. Bash expands an unquoted glob in the caller's working directory before the CLI starts the command in the app's working directory.

- Bind fixed arguments in a command array. Supply varying arguments after `"${command[@]}"` at the call
- When the program expects separate words, give the option and its argument separate elements. Omit both when the option is absent
- Use `"${@:3}"` to forward arguments starting at position 3. When the list ends earlier, the expansion produces no words
- Use `"${items[*]}"` for one joined string. The first character of `IFS` separates the elements
- Use `printf '%q'` to display one Bash word. Quotes inside a string become literal data when the string expands

Keep a selection distinct from its absence. For [`plan`](../../crates/infrastructure/deployment/requests/releases.rs), omitting app addresses selects the whole environment. When filtering a list can leave no work, decide what an empty selection means before invoking the command.

## [02]-[VALUES]

Use [parameter expansion](https://www.gnu.org/software/bash/manual/bash.html#Shell-Parameter-Expansion) for defaults and changes to each element. Choose whether an empty string has meaning at the point that supplies the value.

| [INDEX] | [EXPRESSION]           | [RESULT]                                                   |
| :-----: | :--------------------- | :--------------------------------------------------------- |
|  [01]   | `${name-default}`      | Default only when `name` is unset                          |
|  [02]   | `${name:-default}`     | Default when `name` is unset or empty                      |
|  [03]   | `${name+present}`      | `present` even for an empty value, empty for an unset name |
|  [04]   | `${name:+alternate}`   | Alternate only for a nonempty value                        |
|  [05]   | `"${paths[@]##*/}"`    | Last component of each path, empty after a trailing slash  |
|  [06]   | `"${names[@]/#/app:}"` | One app address per unqualified app name                   |
|  [07]   | `"${items[@]: -2}"`    | Last pair of elements in a dense array of length 2 or more |
|  [08]   | `"${!items[@]}"`       | Assigned indices or keys                                   |

For [`run follow`](../../crates/infrastructure/deployment/requests/runs.rs), supply the run ID as `id` and the environment name as `environment`. When `cursor` is unset, omit `--after` to start at the beginning. Pass an explicit zero through unchanged and let the CLI report an empty or malformed value.

```bash
zirbana run follow "$id" "$environment" --json ${cursor+"--after=$cursor"}
```

Quoting the option inside the expansion keeps it and its value together as one word. When `cursor` is unset, the expansion contributes no argument. When `cursor` is empty, `+` preserves the argument as `--after=`. Using `:+` would drop it.

Store ordered arguments in indexed arrays. Use `declare -A` for lookup by a nonempty string key. The count of a sparse array gives the number of assigned indices. Negative offsets start from one past the highest index. In `"${items[@]: -2}"` the space distinguishes the offset from the default operator `:-`.

- Match alternatives with `case`. Use `;;` to stop, `;;&` to try the next pattern and `;&` to run the next body unconditionally
- Quote the right operand of `[[ $name == "$expected" ]]` for a literal comparison. Leave a pattern unquoted for a pattern match
- Use `[[ $text =~ $pattern ]]` for an extended regular expression. Status 1 means no match and 2 means invalid syntax
- Copy captures from `BASH_REMATCH` before another match. Bash stores them globally
- Use arithmetic for counts. Bash evaluates the contents of arithmetic variables as expressions and reads an initial zero as octal

For filenames, quote the directory and leave only the pattern open to expansion, as in `files=("$directory"/*.json)`. With `nullglob` an unmatched pattern contributes zero words. With `failglob` it stops the expansion. Without either, the literal pattern remains. Bash 5.3 accepts `GLOBSORT=-mtime` for newest first. Set it before expanding the pattern.

## [03]-[FUNCTIONS]

Return a decision through the exit status and a stream through standard output. For a single string, the [command substitution](https://www.gnu.org/software/bash/manual/bash.html#Command-Substitution) determines which changes persist in the caller and whether the string keeps its trailing newlines.

| [INDEX] | [FORM]            | [SCOPE]       | [VALUE]                                     |
| :-----: | :---------------- | :------------ | :------------------------------------------ |
|  [01]   | `$(command)`      | Subshell      | Standard output without trailing newlines   |
|  [02]   | `${ command; }`   | Current shell | Standard output without trailing newlines   |
|  [03]   | `${\| command; }` | Current shell | Local `REPLY` with trailing newlines intact |

In Bash 5.3, both current-shell forms create a local scope for declarations. Positional parameters stay shared, `return` ends the substitution and `exit` ends the shell. The `REPLY` form starts with that variable unset, leaves standard output connected to the caller and restores the caller's `REPLY` afterward.

To join labels for display, bind the separator for just the expansion. Here `labels` is an indexed array.

```bash
caption=${| local IFS=,; REPLY="${labels[*]}"; }
```

Bash uses dynamic scope. A called function can see and change a caller's locals. Give inputs explicit parameters and make scratch variables local. Use `local -n` to name a caller's variable only when the function must write it. A local with the same name as the target can redirect the write or create a circular reference.

- Declare a local before assigning the output of a fallible command. `local report=$(command)` reports the status of `local`
- Use `report=$(command) || return` when later work requires success. An assignment with substitutions returns the last one's status
- Keep a partial report when the caller can act on it. A nonzero [CLI status](../../cli/README.md#03-results) can accompany useful output
- Use `local -` before changing `set` options in a function. Use a subshell for changes to `shopt` options, traps or the working directory

## [04]-[PIPELINES]

[CLI reports](../../cli/arguments.rs) go to standard output. Leave diagnostics and progress on standard error. Combining the streams with `|&` can put plain text or progress events into the report.

By default, Bash returns the status of the last command in a pipeline. With `pipefail`, Bash returns the rightmost nonzero status, or zero on success. Save `$?` and `PIPESTATUS` in one assignment. A second assignment would see the first one's status.

This script takes a run ID, an optional environment and any `--after` argument. On failure it prints both command statuses and exits with the pipeline status.

```bash
set -o pipefail
zirbana run follow "$@" --json | jq -r '.status.state' || {
    statuses=("$?" "${PIPESTATUS[@]}")
    printf 'pipeline %d, run follow %d, jq %d\n' "${statuses[@]}" >&2
    exit "${statuses[0]}"
}
```

When both commands fail, the script returns jq's status. When both succeed, the run itself can still have failed. Read the printed [`status.state`](../design/releases.md#031-results) for its outcome.

- Use `command || return` to propagate the original status. With `! command` the caller sees the inverted status
- Use `a && b` when `b` depends on `a`. In `a && b || c` a failure in either command starts `c`
- Propagate errors explicitly in a function called as a condition. Bash suppresses `errexit` in that context throughout its body
- Use `inherit_errexit` when command substitutions in subshells need to inherit `-e`. The exceptions for conditional commands still apply
- Handle expected statuses where they arise. An `ERR` trap follows the conditional exceptions of `-e` and needs `-E` for function inheritance

## [05]-[STREAMS]

Choose a delimiter that the data cannot contain. Bash variables cannot hold NUL. Use it between strings that may contain newlines. For line records, `IFS= read -r line` preserves surrounding whitespace and backslashes. A final unterminated line can leave text in `line` with a failing read status.

Given one run report on standard input, this pipeline collects event addresses in page order. An empty page gives an empty array.

```bash
set +m
set -o pipefail
shopt -s lastpipe
jq --raw-output0 '.events[].address' | mapfile -d '' -t addresses || exit
```

With job control off, `lastpipe` lets Bash run the final builtin of a foreground pipeline in the current shell. Otherwise `mapfile` assigns the array in a subshell and the script loses it.

- Use `mapfile -s` to skip records and `-n` to limit each read. A count of zero reads to the end
- Use `mapfile -O` to start at a given index. Without an origin, `mapfile` clears the array before writing
- Use `read -u` or `mapfile -u` on a separate descriptor when a child needs standard input
- Use `read -N` for a fixed character count. For byte counts use a single-byte locale and keep binary data out of shell variables
- Expect an early reader exit to close the pipe. The producer can receive `SIGPIPE`, handle the write error or finish before the close

Process substitution supplies a filename. In `mapfile -t rows < <(producer)` the status belongs to `mapfile`. Save `$!` for the producer immediately and `wait` for it separately when its status matters. Use a foreground pipeline with `pipefail` when every stage must succeed.

Redirections apply from left to right. In `command >"$file" 2>&1` both streams reach the file. In `command 2>&1 >"$file"` standard error still goes to the original standard output. In a pipeline Bash connects the pipe before it applies those redirections.

## [06]-[PROCESS_LIFETIMES]

Give each [child process](../quality/API.md#03-ownership) a caller that observes its exit. When a signal terminates a child, Bash reports 128 plus the signal number. An explicit exit with the same number looks identical to a shell caller. [`exec` and `connect`](../../cli/commands.rs) pass on the attached command's status.

- Save `$!` after each asynchronous command. The status of the launch says nothing about the eventual result
- Use [`wait "$pid"`](https://www.gnu.org/software/bash/manual/bash.html#Job-Control-Builtins) to collect the status of one child
- Plain `wait` normally returns zero. It waits for all background jobs and the last process substitution if its PID still matches `$!`
- Use `wait -n -p finished "${!jobs[@]}"` for the next child in a nonempty map from PID to input. Keep the key through failure
- Inspect `finished` before using it. A trapped signal can interrupt `wait` without assigning a child, and no eligible child gives status 127
- Close a coprocess's input after the last request, drain its output and wait for its saved PID. A full pipe can block writes in either direction
- Scope redirections to the command that uses them. With `varredir_close` Bash closes a `{name}` descriptor when that command finishes
- Use an `EXIT` trap for shell-owned resources. A successful `exec` replaces the shell and skips that trap
- In a signal trap, `BASH_TRAPSIG` gives the signal number. A trap can run after a foreground command finishes or interrupt a builtin `wait`

Shell job IDs belong to one shell. Interrupting `run follow` leaves the [deployment worker](../design/releases.md#03-interruption) running. Keep the environment and run ID to follow it from another process or request cancellation with `run cancel`.
