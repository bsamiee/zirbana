# [FUNCTIONAL_BASH]

Use shell where programs have to run on a host, in a container or in a workflow step. A script starts programs, connects their streams and reports facts. The program that sent the script [decides from those facts](../quality/Functional.md). Use [jq](Jq.md) where a step reads or writes JSON.

## [01]-[SHELLS]

Find out which shell will read the script before you choose a form. Every host and image brings its own `sh`.

| [INDEX] | [PLACE]                                           | [SHELL]            | [OPTIONS_SET]                                   |
| :-----: | :------------------------------------------------ | :----------------- | :---------------------------------------------- |
|  [01]   | `sh` on Debian and Ubuntu, `runcmd` of cloud-init | `dash` 0.5.12      | None                                            |
|  [02]   | `sh` in Alpine and BusyBox images                 | BusyBox `ash`      | None                                            |
|  [03]   | `sh` on Fedora and RHEL                           | Bash in POSIX mode | None                                            |
|  [04]   | `sh` and `bash` on macOS                          | Bash 3.2           | None                                            |
|  [05]   | Workflow step with `shell: bash`                  | Bash of the runner | `-e`, `pipefail`                                |
|  [06]   | Workflow step without `shell`                     | Bash of the runner | `-e`                                            |
|  [07]   | `nix develop --command bash`                      | Bash 5.3           | Those on the command line                       |
|  [08]   | Nix builder                                       | Bash 5.3           | `-e`, `pipefail`, `inherit_errexit`, `nullglob` |

[Runners](https://github.com/actions/runner-images) have Bash 5.3 on Ubuntu 26.04, 5.2 on Ubuntu 24.04 and `ubuntu-slim`, and 3.2 on macOS. Workflows that the engine generates also run on Macs, so their steps stay within Bash 3.2.

Write for `dash` wherever `sh` reads the script. BusyBox `ash` accepts many forms that `dash` refuses, so a script that works in an Alpine image can still fail on Debian. An image pinned by digest fixes its `ash`, and a script for that image alone can use `pipefail`. In `dash`, `$'…'` and `pipefail` arrive with 0.5.13.

| [INDEX] | [BASH_FORM]                        | [IN_DASH]                            | [PORTABLE_FORM]                         |
| :-----: | :--------------------------------- | :----------------------------------- | :-------------------------------------- |
|  [01]   | `[[ $name == web-* ]]`             | Status 127, false in a condition     | `case $name in web-*)`                  |
|  [02]   | `test "$a" == "$b"`                | Status 2, false in a condition       | `test "$a" = "$b"`                      |
|  [03]   | `program &>log`                    | Starts `program` in the background   | `program >log 2>&1`                     |
|  [04]   | `echo "$text"`                     | Replaces `\t` and `\n` in the text   | `printf '%s\n' "$text"`                 |
|  [05]   | `$'\n'`                            | Gives the text `$\n`                 | Line break inside quotes                |
|  [06]   | `trap clean EXIT`                  | Skipped when a signal ends the shell | One more trap [per signal](#07-effects) |
|  [07]   | `trap report ERR`                  | Refused, script goes on              | `program \|\| report`                   |
|  [08]   | `mapfile`, `read -d ''`, `wait -n` | Refused, script goes on without `-e` | `xargs -0`, `wait "$pid"`               |
|  [09]   | `items=(a b)`, `"${items[@]}"`     | Syntax error                         | `set -- a b`, `"$@"`                    |
|  [10]   | `<<<"$text"`, `< <(program)`       | Syntax error                         | Pipe or here-document                   |
|  [11]   | `${name//-/_}`, `${id:0:8}`        | Ends the script                      | `tr - _`, `printf '%.8s' "$id"`         |
|  [12]   | `set -o pipefail`                  | Ends the script                      | One status [per stage](#06-failure)     |
|  [13]   | `exec {log}>file`, `exec 10>file`  | Ends the script                      | Descriptors 3 to 9                      |

Shells read and run one command at a time, so a syntax error stops a script whose earlier lines took effect. Put braces around the whole script to have it read in full before the first command runs.

Utilities differ too. Bind the spelling once at the top, as in `case $(uname -s) in Darwin) mode='stat -f %Lp' ;; *) mode='stat -c %a' ;; esac`, and call `$mode -- "$path"`. Without quotes, `$mode` splits into the program and its options.

| [INDEX] | [PURPOSE]     | [GNU_AND_BUSYBOX] | [MACOS]         |
| :-----: | :------------ | :---------------- | :-------------- |
|  [01]   | Permissions   | `stat -c %a`      | `stat -f %Lp`   |
|  [02]   | Checksum      | `sha256sum`       | `shasum -a 256` |
|  [03]   | Lock          | `flock`           | `lockf -k`      |
|  [04]   | Edit in place | `sed -i`          | `sed -i ''`     |
|  [05]   | Durable file  | `sync <file>`     | `sync`          |

- Set `LC_ALL=C` before you compare messages, sort or match `[a-z]`. The host's locale changes each result
- Append `/usr/sbin:/sbin` to `PATH` over SSH. Debian gives them to `root` alone
- BusyBox answers `command -v` for its own applets, which have fewer options. Resolve the link to tell them apart

## [02]-[SHAPES]

Keep the text of a script constant. Values enter as arguments, on standard input or in the environment. Facts leave as records the caller can split without guessing.

```sh
set -e
unit=$1
shift
systemctl show --property=ActiveState --value -- "$unit"
printf '\0'
for path do
    printf '%s\0' "$path"
    sha256sum <"$path"
    printf '\0'
done
```

Callers run `sh -c "$script" sh "$unit" "$@"`, where the word after the script becomes `$0`. NUL ends each field, as no path or argument can contain it. Programs write straight into the reply, so `set -e` sees their status. Inside `printf '%s\0' "$(sha256sum <"$path")"` the status is lost. Send content that can contain NUL through `base64`.

| [INDEX] | [SHAPE]                         | [FORM]                                                 |
| :-----: | :------------------------------ | :----------------------------------------------------- |
|  [01]   | List                            | `"$@"`, rebuilt with `set --`                          |
|  [02]   | Argument that can be absent     | `${port:+"--port=$port"}`                              |
|  [03]   | Record of words                 | One line, `read -r unit step status <"$record"`        |
|  [04]   | Default for an unset value      | `${name-default}`, or `${name:-default}` for empty too |
|  [05]   | Presence, also of an empty text | `${name+present}`                                      |
|  [06]   | Required value                  | `${name:?reason}`, which ends the script               |
|  [07]   | File name and folder of a path  | `${path##*/}`, `${path%/*}`, if it has a folder        |
|  [08]   | Text before and after a colon   | `${pair%%:*}`, `${pair#*:}`                            |
|  [09]   | Variable for one program        | `LC_ALL=C sort`                                        |

Other readers change the text before the shell sees it. Escape for each reader on the way, from the shell outward.

| [INDEX] | [READER]                        | [EXPANDS]                        | [WRITE]                                             |
| :-----: | :------------------------------ | :------------------------------- | :-------------------------------------------------- |
|  [01]   | SSH server                      | Whole line, in the login shell   | Every word quoted, `sh -c` for shell syntax         |
|  [02]   | `ExecStart=` in a unit          | `$name`, `%i`                    | `$$`, `%%`                                          |
|  [03]   | `systemd-run`                   | `$name`                          | `$$`, or `--expand-environment=no` from systemd 254 |
|  [04]   | GitHub Actions                  | `${{ … }}`                       | Entry in `env`, then `"$NAME"`                      |
|  [05]   | Nix string in `''`              | `${…}`                           | `''${…}`                                            |
|  [06]   | `$GITHUB_ENV`, `$GITHUB_OUTPUT` | Line break as the end of a value | One line, or `name<<` and a random delimiter        |
|  [07]   | Rust `format!`                  | `{…}`                            | Constant script, values as arguments                |

- Send long lists and file contents on standard input. Linux refuses an argument of 128 KiB or more, and over SSH the whole line is one argument
- Send secrets on standard input or in the environment. Other users read arguments with `ps`
- Mask a secret with `::add-mask::` before a workflow step writes it to `$GITHUB_ENV`
- Put `--` before operands that arrive as values. A path such as `-rf` is an option without it
- Give `eval` only words quoted by `shlex`, `@sh` or `printf %q`, as for a list that arrives on standard input
- Remember that `$(…)` strips trailing newlines. Keep them with `text=$(program && printf .) && text=${text%.}`

## [03]-[FUNCTIONS]

Answer a question with the status and return text on standard output. Let callers tell "no" from "could not find out".

```sh
installed() {
    state=$(dpkg-query -W -f='${db:Status-Status}' -- "$1") || return
    test "$state" = installed
}
```

`return` without a number passes on the status of `dpkg-query`, which is 1 for an unknown package and 2 for an unreadable database. A removed package with leftover configuration has another state, and `test` answers 1 for it.

- Variables of a function belong to the whole script. With its body in parentheses, `render() ( … )`, they end there, as do options, traps and `cd`
- `local` works in `dash`, `ash` and Bash. Assign on a second line, as `local state=$(program)` returns the status of `local`
- Take a command as the last arguments and run it with `"$@"`. One function that records, locks or retries then serves every step
- Name the arguments on the first line, `action=$1 unit=$2`. Later `$4` and `shift 3` make a reader count
- Define a function above its first call. The shell knows it once the definition has run

## [04]-[BRANCHING]

Decide once, where the deciding value arrives. When a script serves more than one action, give each a function and call it by name.

```sh
set -e
action=$1 unit=$2 record=$3

inspect() {
    systemctl show --property=ActiveState,Result -- "$unit"
    cat -- "$record"
}

finish() {
    systemctl stop -- "$unit"
    rm -f -- "$record"
}

"$action"
```

Callers own the actions as an enum and send one name. Each function reads from start to end as the work of one action. When every stage asks `case $action` again, that work is spread over the file and a new action changes each stage. A word from outside needs a `case` with the accepted names, as `"$action"` runs any program.

| [INDEX] | [DECISION]                        | [FORM]                                                 |
| :-----: | :-------------------------------- | :----------------------------------------------------- |
|  [01]   | Values decided together           | `case $step:$status in *:0) … ;; refresh:*) … ;; esac` |
|  [02]   | Name out of a set                 | `case $ID in debian \| ubuntu) … ;; esac`              |
|  [03]   | Digits alone                      | `case $count in '' \| *[!0-9]*) refuse ;; esac`        |
|  [04]   | Status with more than one meaning | `program \|\| case $? in 1) … ;; *) exit ;; esac`      |
|  [05]   | Condition the script requires     | `test -d "$folder" \|\| refuse "$folder"`              |
|  [06]   | Argument present or absent        | `${name:+"--name=$name"}`                              |

- State a guard as the condition that must hold, then `||`. `test "$fault" && refuse` returns 1 when all is well and ends the script under `set -e`
- In `a && b || c`, a failure of `b` also starts `c`. Use `case $?` when `b` can fail
- Order patterns from narrow to wide, and end a closed set with a `*)` that refuses. Without a match `case` returns 0, and an unknown word passes
- `exit` and `return` without a number inside `case $?` pass on the status under test

## [05]-[ITERATION]

Give the whole list to one program. Loop where each item needs a decision or a status of its own.

```sh
for package do
    installed "$package" || case $? in
        1) set -- "$@" "$package" ;;
        *) exit ;;
    esac
    shift
done
test "$#" -eq 0 || exec apt-get install --yes -- "$@"
```

This filters a list in place. `for` expands `"$@"` before the first pass. Each pass drops one original from the front and appends the package when it is missing. A failed query ends the script with its own status instead of counting as missing.

| [INDEX] | [NEED]                     | [FORM]                                                              |
| :-----: | :------------------------- | :------------------------------------------------------------------ |
|  [01]   | One program over all items | `systemctl show --property=Id,ActiveState -- "$@"`                  |
|  [02]   | One program over a tree    | `find "$folder" -type f -exec sha256sum {} +`                       |
|  [03]   | Items out of a program     | `git ls-files -z \| xargs -0r sha256sum --`                         |
|  [04]   | Fields out of lines        | `while IFS=' ' read -r device path; do … done`                      |
|  [05]   | One text per item          | `printf 'package %s\n' "$@"`                                        |
|  [06]   | Sum, maximum, last match   | One `awk` program over the stream                                   |
|  [07]   | Independent work           | `program & pids="$pids $!"`, then `wait` for each                   |
|  [08]   | State that takes time      | Waiting option of the program, else `until probe; do sleep 1; done` |

- Loops behind a pipe run in a subshell. Their variables end there and `exit` leaves the loop alone. Put the reader in braces with the loop
- Programs inside `while read` share its standard input and can take the remaining lines. Give them `</dev/null`
- `for item in $(program)` ignores a failure of `program`. Assign first, `items=$(program) || exit`
- `read` returns 1 for a last line without a newline and still sets the variable. Add `|| test -n "$line"`
- Tabs count as whitespace in `IFS`, so an empty field between tabs disappears and shifts the others
- Patterns without a match stay as text. Start the loop with `test -e "$path" || continue`
- Split a list at newlines with `IFS` set to a newline and `set -f`, else spaces and `*` split and expand. Empty lines disappear
- `printf 'package %s\n' "$@"` prints one line without a package when the list is empty. Test `$#` first
- `wait` without a process ID returns 0 whatever happened. Wait for each ID you saved
- Bound a polling loop from outside, with `timeout` or the deadline of the caller

## [06]-[FAILURE]

Name the statuses that are answers. Let every other one end the script.

`set -e` stops at a failed command unless something tests its status. Behind `if`, `while`, `!`, `&&` or `||` the shell ignores it for the whole call, including every function inside. Run a group that must stop early as a command of its own and read `$?` on the next line.

```sh
(
    set -e
    stage "$@"
    commit "$@"
)
status=$?
clean "$@"
exit "$status"
```

`clean` follows a failure too, as the outer script has no `-e`. In one that has it, put `set +e` before the group. Written as `( … ) || status=$?`, the group would continue into `commit` after `stage` failed.

| [INDEX] | [LOSES_THE_STATUS]            | [KEEPS_IT]                                               |
| :-----: | :---------------------------- | :------------------------------------------------------- |
|  [01]   | `export name=$(program)`      | `name=$(program)`, then `export name`                    |
|  [02]   | `test "$(program)" = active`  | `state=$(program) \|\| exit`, then `test`                |
|  [03]   | `printf '%s\n' "$(program)"`  | `program` writing to the stream itself                   |
|  [04]   | `program \| consumer` in `sh` | `text=$(program) \|\| exit`, then `printf … \| consumer` |
|  [05]   | `program 2>/dev/null \|\| :`  | `program \|\| test "$?" = 1`                             |

- `exec first || exec second` never starts the second, as a failed `exec` ends the script. Ask `command -v first` before
- `program || :` accepts a missing program, a refused permission and a full disk alike. Accept the one status you expect
- `$(…)` drops `-e` in `ash` and `bash` and keeps it in `dash` and POSIX mode. End each step inside with `|| exit`
- `set -u` ends the script at a name nobody set. Read an argument that can be missing as `${3-}`
- Start `runcmd` text of cloud-init with `set -e`. It runs without the option, and later lines follow a failed one
- Under `pipefail`, `program | grep -q text` can fail after a match, as `SIGPIPE` ends `program`. Use `grep text >/dev/null`
- Give an outcome the caller acts on its own number, such as 66 for a missing input, 75 for a held lock or 77 for a refused permission
- Shells use 126 and 127 for programs they cannot start and 128 plus the signal number for a killed one
- Send diagnostics to standard error with the subject first, `printf '%s: %s\n' "$path" "$reason" >&2`

## [07]-[EFFECTS]

Decide what remains when the script dies at any line. Prepare beside the target, make it durable and replace the target in one rename. This is the form for Linux, with an absolute path in `record`:

```sh
set -e
record=$1 text=$2
folder=${record%/*}/
exec 9<"$folder"
flock 9
staged=$(mktemp -- "$record.XXXXXX")
trap 'rm -f -- "$staged"' EXIT
trap 'exit 129' HUP
trap 'exit 130' INT
trap 'exit 143' TERM
printf '%s\n' "$text" >"$staged"
sync -- "$staged"
mv -f -- "$staged" "$record"
sync -- "$folder"
```

Readers see the old record or the new one, also after a power failure. `dash` and `ash` skip the `EXIT` trap when a signal kills them, so each signal needs a trap that calls `exit`. `mktemp` creates files with mode 600. Set the final mode before the rename.

- Children inherit the descriptor, and the lock lasts until the last copy closes. Close it for a program that outlives the step, `program 9<&-`
- `trap '' TERM` makes every child ignore the signal as well. `trap : TERM` protects the shell alone
- End with `exec program`, which then receives the signals itself. As PID 1 of a container, a waiting shell without a trap ignores `TERM`
- `exec` skips the `EXIT` trap. Keep the shell alive while it has something to clean up
- Give a process that stays behind `</dev/null >/dev/null 2>&1`. One inherited stream keeps the SSH session or `docker exec` open
- Read a header with `read -r` and leave the rest for `exec cat`. `head -n 1` takes a whole block from the pipe
- Take an exact number of bytes with `dd bs="$size" count=1 iflag=fullblock status=none`
- Call `sudo -n`. It fails where `sudo` would wait for a password nobody types
- Signal a program started through `sudo` with `sudo -n kill`. The user's own shell has no right to signal it
- Redirections apply from left to right. `>log 2>&1` sends both streams to the file, `2>&1 >log` sends errors to the former output
- Compare before you write or restart. A step that finds its result in place then changes nothing

## [08]-[BASH]

Use what Bash adds where you know its version. Each row names the first release that has the form.

| [INDEX] | [SINCE] | [FORM]                                                  | [USE]                                       |
| :-----: | :-----: | :------------------------------------------------------ | :------------------------------------------ |
|  [01]   |   3.2   | `args=(--json ${out:+--output "$out"})`, `"${args[@]}"` | Command with optional words                 |
|  [02]   |   3.2   | `"${names[@]/#/--filter=}"`, `"${paths[@]##*/}"`        | Same change to every item                   |
|  [03]   |   3.2   | `[[ $tag =~ ^v([0-9.]+) ]]`, `${BASH_REMATCH[1]}`       | Check and split a text in one match         |
|  [04]   |   4.0   | `declare -A pin=([standard]=postgres)`                  | Value by key                                |
|  [05]   |   4.2   | `shopt -s lastpipe`                                     | Loop behind a pipe that keeps its variables |
|  [06]   |   4.4   | `mapfile -d '' -t paths`                                | List out of NUL-ended fields                |
|  [07]   |   4.4   | `shopt -s inherit_errexit`                              | `-e` inside `$(…)`                          |
|  [08]   |   5.1   | `wait -n -p pid "${!jobs[@]}"`                          | First child to finish                       |
|  [09]   |   5.2   | `printf '%s=%s\n' "${outputs[@]@k}"`                    | Map written as lines                        |
|  [10]   |   5.3   | `${ program; }`                                         | Output captured without a subshell          |
|  [11]   |   5.3   | `${\| REPLY=${1##*/}; }`                                | Value computed without a subshell           |

Start independent work together and keep the input beside its process ID. This needs Bash 5.2.

```bash
declare -A copies failures=()
for image in "$@"; do
    regctl image copy "$image" "$registry/${image##*/}" &
    copies[$!]=$image
done
for pid in "${!copies[@]}"; do
    wait "$pid" || failures[${copies[$pid]}]=$?
done
((${#failures[@]} == 0)) || {
    printf '%s ended with %d\n' "${failures[@]@k}" >&2
    exit 1
}
```

Every copy finishes and every failure names its image. The order of the waits does not matter when all of them have to finish. Use `wait -n -p` when the first result changes what happens next.

- Under `lastpipe` and `pipefail`, `program | mapfile -t rows` fails with `program`. `mapfile -t rows < <(program)` needs `wait "$!"` after it
- Read every status of a pipeline from `PIPESTATUS` in the next command. Any command resets it
- Check outside text with a pattern before arithmetic. `$((count))` evaluates the text as an expression and runs a `$(…)` inside a subscript
- Bash 3.2 ends `$(…)` at the first unmatched `)`. Write `case` patterns inside it with both parentheses, `(web-*)`
- Before Bash 4.4, `set -u` refuses `"${args[@]}"` for an empty array. Write `${args[@]+"${args[@]}"}`
- `nullglob` deletes a pattern without a match. A program left without operands then reads the folder or its input. Nix builders set the option
- Loadable builtins (`asort`, `fltexpr`) are absent on runners and hosts

## [09]-[SMELLS]

Follow each form to the decision behind it and rebuild there.

| [INDEX] | [SMELL]                                                    | [REBUILD]                                                               |
| :-----: | :--------------------------------------------------------- | :---------------------------------------------------------------------- |
|  [01]   | `case $action in` once per stage of a script               | Function per action, called by name                                     |
|  [02]   | `case` inside `case` over action, step and status          | One `case $action:$step:$status`                                        |
|  [03]   | `case $value in expected) ;; *) refuse ;; esac`            | `test "$value" = expected \|\| refuse`                                  |
|  [04]   | Flags packed in a text (`services=10`) and matched as `1?` | Names themselves, passed on as a list                                   |
|  [05]   | `failed=0`, `\|\| failed=1` around the same call per item  | One call over all items, or `xargs`, which returns 123                  |
|  [06]   | JSON taken apart with `grep -o`, `sed` and `cut`           | Decoder of the caller, `jq`, or a format option of the program          |
|  [07]   | Program started again for each property or item            | One call with every property and item                                   |
|  [08]   | `grep … \| cut … \| tail -n 1`                             | One `awk` program                                                       |
|  [09]   | `$(basename "$path")`, `$(dirname "$path")`                | `${path##*/}`, `${path%/*}`                                             |
|  [10]   | Values set into the script by `format!` or `${{ … }}`      | Arguments, or `env`                                                     |
|  [11]   | Message of a program compared to find out why it failed    | Status, a structured report, or an option such as `DPkg::Lock::Timeout` |
|  [12]   | `sleep` in the hope that a service is ready                | Waiting command of its manager, else a probe                            |
|  [13]   | `if` over a text that only chooses a value                 | `case` or expansion that gives the value, or a caller that sends it     |
|  [14]   | Same `test -z "$option"` in more than one place            | One branch, or one script per case, chosen by the caller                |
|  [15]   | Key rebuilt by a chain of `${key/…}`                       | Map from variant to key, or the key from its source                     |
|  [16]   | `echo … >>"$GITHUB_OUTPUT"` line after line                | Braces around the group with one redirection                            |
|  [17]   | File of another program edited with `sed -i`               | Drop-in file of your own, or the whole file written and renamed         |
