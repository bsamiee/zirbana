BASE: 01a8f6b

## 1. Target files

- [crates/cli/src/commands/apply.rs](file:///Users/bardiasamiee/Developer/zirbana/crates/cli/src/commands/apply.rs): runs `local` apply across program lookup, Mac guest, engine install, containers, and daemons — `change`
- [crates/cli/src/commands/plan.rs](file:///Users/bardiasamiee/Developer/zirbana/crates/cli/src/commands/plan.rs): plans `local` or named environments and hosts helpers shared with `apply` — `change`
- [crates/cli/tests/plan.rs](file:///Users/bardiasamiee/Developer/zirbana/crates/cli/tests/plan.rs): tests the built `zirbana` binary for `plan` and `apply` with no live host services — `change`
- [crates/drivers/src/supervisor.rs](file:///Users/bardiasamiee/Developer/zirbana/crates/drivers/src/supervisor.rs): reads supervisor files and status, searches `PATH` for bare programs, and applies launchd and systemd changes — `change`
- [crates/planner/src/plan.rs](file:///Users/bardiasamiee/Developer/zirbana/crates/planner/src/plan.rs): builds `Plan::Local` / `Plan::Placed` and formats text and JSON output — `change`
- [crates/planner/src/supervisor.rs](file:///Users/bardiasamiee/Developer/zirbana/crates/planner/src/supervisor.rs): renders supervisor and timer files, parses status and overrides, resolves bare programs, and diffs daemon plans — `change`
- [crates/planner/src/supervisor/launchd.rs](file:///Users/bardiasamiee/Developer/zirbana/crates/planner/src/supervisor/launchd.rs): writes launchd XML property lists and reads `ZirbanaLogsMaxSize` — `change`
- [crates/planner/src/supervisor/systemd.rs](file:///Users/bardiasamiee/Developer/zirbana/crates/planner/src/supervisor/systemd.rs): writes systemd units, environment files, and timer units, and reads `LogsMaxSize=` — `change`
- [crates/types/src/refusal.rs](file:///Users/bardiasamiee/Developer/zirbana/crates/types/src/refusal.rs): defines typed document and planning refusals (`Refusal`, `Subject`, `Field`, `By`, `Rule`, `Supervisor`, `Os`) — `keep` (gives decision `[419]`'s `Subject::Program` with exact `Unresolved` prose; counterfactuals of reusing `Field::Program` fail because `Unresolved` takes `Subject`, and folding into `Subject::Thing` fails because programs are not `Kind:<name>` identities and allow dots/underscores; note only that `Subject`'s doc comment at lines 32–33 omits `Port` and `Program`)
- [live-tests/tests/local_runs_unchanged.rs](file:///Users/bardiasamiee/Developer/zirbana/live-tests/tests/local_runs_unchanged.rs): live macOS binary test of `plan` and `apply` end-to-end — `change`
- [live-tests/tests/supervisor_carries_out_a_plan.rs](file:///Users/bardiasamiee/Developer/zirbana/live-tests/tests/supervisor_carries_out_a_plan.rs): live macOS launchd test of load, reload, manual start, and orphan removal — `change`
- [tests/src/plan.rs](file:///Users/bardiasamiee/Developer/zirbana/tests/src/plan.rs): unit tests of `Plan` rendering/JSON and `installed` — `change`
- [tests/src/snapshots/metrics.snap](file:///Users/bardiasamiee/Developer/zirbana/tests/src/snapshots/metrics.snap): committed crate census snapshot — `change`
- [tests/src/supervisor.rs](file:///Users/bardiasamiee/Developer/zirbana/tests/src/supervisor.rs): pure unit tests of `files`, `status`, `located`, `disabled`, `planned`, `kept`, and `timer` — `change`

---

## 2. Findings

### F1 [`fault`] [crates/drivers/src/supervisor.rs:272](file:///Users/bardiasamiee/Developer/zirbana/crates/drivers/src/supervisor.rs#L272)
`written` assigns mode `0644` only to `.service` files, writing `zirbana.tend.timer` at `0600` and re-introducing systemd's world-inaccessible warning ([docs/research/behind/supervisors.md](file:///Users/bardiasamiee/Developer/zirbana/docs/research/behind/supervisors.md) F7, especially under `Scope::System` in decision `[488]`).

```rust
let mode = if matches!(path.extension().and_then(OsStr::to_str), Some("service" | "timer")) { "0644" } else { "0600" };
```

- **Break / command**: In [live-tests/tests/systemd_keeps_a_unit.rs](file:///Users/bardiasamiee/Developer/zirbana/live-tests/tests/systemd_keeps_a_unit.rs), asserting `metadata(&timer_path).permissions().mode() & 0o777 == 0o644` after installing `zirbana.tend.timer` fails with `0o600`.
- **Removes / adds**: Replaces single-extension check with `service | timer` match; no public API change (superseded if F9 lands together).

### F2 [`fault`] [crates/drivers/src/supervisor.rs:259](file:///Users/bardiasamiee/Developer/zirbana/crates/drivers/src/supervisor.rs#L259)
`Act::Remove` hardcodes `--type=service` when querying `systemctl list-units`, so a failed `.timer` unit named in `unit` (`line 234`) is never listed and never passed to `reset-failed`.

```rust
let kind = if timer { "timer" } else { "service" };
let unit = format!("{name}.{kind}");
// line 259:
let listed = succeeded(ran(systemctl(*scope).args(["list-units", &format!("--type={kind}"), "--all", "--plain", "--no-legend", "--full", &unit]), None).await?)?;
```

- **Break / command**: `Act::Remove` of a failed `zirbana.tend.timer` leaves `failed` state in systemd because `systemctl list-units --type=service zirbana.tend.timer` returns empty stdout.
- **Removes / adds**: Removes hardcoded `"--type=service"`, reuses `kind` for both `unit` and `--type=`.

### F3 [`fault`] [crates/drivers/src/supervisor.rs:126-145](file:///Users/bardiasamiee/Developer/zirbana/crates/drivers/src/supervisor.rs#L126-L145)
`found` aborts `plan`/`apply` on `PermissionDenied` from an earlier `PATH` directory (Linux `PATH` opens with `/usr/local/sbin`), treats `mode() & 0o111 != 0` as executable for `Scope::User` (accepting `0700 root:root` binaries the user cannot exec), re-stats duplicate bare programs, and has zero direct tests.

Pinned workspace crate `rustix` `1.1.6` provides safe `rustix::fs::access` (`rustix-1.1.6/src/fs/abs.rs:244`) under zero-dependency feature `fs = []` (`rustix-1.1.6/Cargo.toml:97`). Add `features = ["fs"]` to `rustix` in [crates/drivers/Cargo.toml](file:///Users/bardiasamiee/Developer/zirbana/crates/drivers/Cargo.toml) and key lookups by `(Scope, String)`:

```rust
pub async fn found<K>(os: Os, daemons: &[Daemon<K, Scope>]) -> Result<BTreeMap<(Scope, String), String>, JobError> {
    let bare = daemons
        .iter()
        .filter_map(|daemon| match (&daemon.command.program, &daemon.binary) {
            (Program::Bare(program), Binary::Present) => Some((daemon.scope, program.clone())),
            (Program::Bare(_), Binary::File(_)) | (Program::Absolute(_), Binary::Present | Binary::File(_)) => None,
        })
        .collect::<BTreeSet<_>>();
    let folders = path(os);
    tokio::task::spawn_blocking(move || {
        let mut found = BTreeMap::new();
        for (scope, program) in bare {
            for folder in folders.split(':') {
                let file = format!("{folder}/{program}");
                let runnable = match fs_err::metadata(&file) {
                    Ok(held) if !held.is_file() => false,
                    Ok(held) => match scope {
                        Scope::User => match rustix::fs::access(&file, rustix::fs::Access::EXEC_OK) {
                            Ok(()) => true,
                            Err(rustix::io::Errno::ACCES | rustix::io::Errno::NOENT | rustix::io::Errno::NOTDIR) => false,
                            Err(error) => return Err(JobError::File(io::Error::from(error))),
                        },
                        Scope::System => held.mode() & 0o111 != 0,
                    },
                    Err(absent) if matches!(absent.kind(), io::ErrorKind::NotFound | io::ErrorKind::NotADirectory | io::ErrorKind::PermissionDenied) => false,
                    Err(error) => return Err(JobError::File(error)),
                };
                if runnable {
                    found.insert((scope, program), file);
                    break;
                }
            }
        }
        Ok(found)
    })
    .await
    .map_err(|source| JobError::File(io::Error::from(source)))?
}
```

- **Break / command**: Testing a helper `found_in(folders, ...)` over a tempdir `PATH` containing a `0000` directory ahead of an executable directory and a `0644`/root-only `0700` file shadowing a `0755` executable fails with `PermissionDenied` or selects the unexecutable file at `01a8f6b`.
- **Removes / adds**: Adds `rustix` feature `fs` (0 new crates); removes per-stat async dispatch, duplicate `stat` calls, and `PermissionDenied`/root-only false matches.
- **Caveat**: Under `Scope::System` with a non-root `daemon.user`, `mode & 0o111 != 0` still approximates root rather than `daemon.user`; resolving target user groups requires reading `/etc/passwd` + `/etc/group`, out of scope on `local`.

### F4 [`fault`] [crates/planner/src/plan.rs:180-184](file:///Users/bardiasamiee/Developer/zirbana/crates/planner/src/plan.rs#L180-L184) and [tests/src/plan.rs:258-269](file:///Users/bardiasamiee/Developer/zirbana/tests/src/plan.rs#L258-L269)
`Plan::Placed` drops replica counts from `Run.on: BTreeMap<Id<{ Kind::Machine }>, NonZero<u16>>` ([crates/resolver/src/processes.rs:22](file:///Users/bardiasamiee/Developer/zirbana/crates/resolver/src/processes.rs#L22)), printing `process portfolio.web: on web` and `"on": ["web"]` in direct contradiction of amended decision `[490]` ([docs/DESIGN.md:1721](file:///Users/bardiasamiee/Developer/zirbana/docs/DESIGN.md#L1721): `on box (2), web (1)` and `"on": {"box": 2, "web": 1}`).

```rust
// crates/planner/src/plan.rs (add `use core::num::NonZero;`)
enum Said<'plan> {
    #[display("{_0}")]
    Change(Act),
    #[display("on {}", _0.iter().format(", "))]
    On(Vec<&'plan str>),
    #[display("on {}", _0.iter().format_with(", ", |(machine, count), out| write!(out, "{machine} ({count})")))]
    #[serde(rename = "on")]
    Spread(BTreeMap<&'plan str, NonZero<u16>>),
    #[display("at {_0}")]
    At(String),
}
// lines 180-184:
let processes = processes.iter().map(|Run { process, on, keep: _ }| Row {
    thing: Thing::Process,
    name: Cow::Owned(format!("{}.{}", process.app.name, process.process)),
    said: Said::Spread(on.iter().map(|(machine, count)| (machine.name.as_ref(), *count)).collect()),
});
```

Update [tests/src/plan.rs:258-270](file:///Users/bardiasamiee/Developer/zirbana/tests/src/plan.rs#L258-L270) to expect `process portfolio.web: on web (1)` / `"on": { "web": 1 }` and add a two-machine process with `replicas: 3` checking `on box (2), web (1)` and `{"box": 2, "web": 1}`.

- **Break / command**: Updating `tests/src/plan.rs:258-270` to decision `[490]` and running `cargo nextest run -p zirbana-tests plan::a_named_environment_prints_where_each_thing_runs` fails against `01a8f6b`.
- **Removes / adds**: Replaces lossy `on.keys()` projection with `Said::Spread`.

### F5 [`fault`] [crates/planner/src/supervisor.rs:105-113](file:///Users/bardiasamiee/Developer/zirbana/crates/planner/src/supervisor.rs#L105-L113), [142-154](file:///Users/bardiasamiee/Developer/zirbana/crates/planner/src/supervisor.rs#L142-L154), [crates/cli/src/commands/apply.rs:44-45](file:///Users/bardiasamiee/Developer/zirbana/crates/cli/src/commands/apply.rs#L44-L45), [crates/cli/tests/plan.rs:91-106](file:///Users/bardiasamiee/Developer/zirbana/crates/cli/tests/plan.rs#L91-L106)
`located` returns the identical `Vec<Daemon<Keep, Scope>>` it accepts and hardcodes `within: Box::new(Subject::Local)`, so callers ([live-tests/tests/supervisor_carries_out_a_plan.rs:62-65](file:///Users/bardiasamiee/Developer/zirbana/live-tests/tests/supervisor_carries_out_a_plan.rs#L62-L65), [live-tests/tests/systemd_keeps_a_unit.rs:65-68](file:///Users/bardiasamiee/Developer/zirbana/live-tests/tests/systemd_keeps_a_unit.rs#L65-L68)) silently bypass it, `files()` keeps a dead `Program::Bare` + `Binary::Present` branch (`supervisor.rs:107`), Phase 07 machines cannot pass `Subject::Thing { kind: Kind::Machine, .. }` (contradicting decision `[419]`), and deleting `apply.rs:44-45` passes every test because `crates/cli/tests/plan.rs:91-106` never tests `&["apply"]` and discards `left` (`_`).

Structural fix in **Plan P1** (`Daemon<K, S, O, P = Program>`, `CommandLine<P = Program>`, `pub enum Executable { Absolute(String), Uploaded(String) }`, `located(within: &Subject, ...)`). Also extend [crates/cli/tests/plan.rs:91-106](file:///Users/bardiasamiee/Developer/zirbana/crates/cli/tests/plan.rs#L91-L106):

```rust
#[case::plan_of_a_program_held_nowhere(&["plan"], "zirbana-trial-absent", Ok(ExitCode::DataErr), true)]
#[case::apply_of_a_program_held_nowhere(&["apply"], "zirbana-trial-absent", Ok(ExitCode::DataErr), true)]
#[case::plan_of_a_program_held(&["plan"], "sleep", Ok(ExitCode::Ok), false)]
// lines 100-104:
let (got, stderr, stdout, left) = ran(&definition, command, &[])?;
let refusal = format!("error: the definition printed a document this engine refuses: `daemon:sync` names program `{program}`, which `local` does not hold\n");
let loaded = stdout.lines().any(|line| line == "daemon zirbana.zirbana-trial-program.local.sync: load");
assert_eq!((got, stderr == refusal, loaded, left), (status, refused, !refused, Vec::new()), "{command:?} of `{program}`: {stderr}{stdout}");
```

- **Break / command**: Deleting `apply.rs:44-45` (`let supervised = stated;`) compiles and passes `cargo nextest run -p zirbana-cli` at `01a8f6b`. With P1, bypassing `located` fails to compile; with the test row, `apply` refusal and zero-side-effect `left == []` are verified.
- **Removes / adds**: Removes dead `Program::Bare` branch in `files()` and hardcoded `Subject::Local`; adds `Executable` stage type and `P = Program` parameter.

### F6 [`fault`] [crates/drivers/src/supervisor.rs:119](file:///Users/bardiasamiee/Developer/zirbana/crates/drivers/src/supervisor.rs#L119), [211-214](file:///Users/bardiasamiee/Developer/zirbana/crates/drivers/src/supervisor.rs#L211-L214), [238](file:///Users/bardiasamiee/Developer/zirbana/crates/drivers/src/supervisor.rs#L238) and [crates/planner/src/supervisor.rs:162](file:///Users/bardiasamiee/Developer/zirbana/crates/planner/src/supervisor.rs#L162)
Three supervisor state bugs remain: (a) `timed` (`drivers/src/supervisor.rs:119`) treats every non-zero `systemctl is-active` exit (including exit 1 bus/permission failure or signal) as `Ok(Some(false))`; (b) `(Act::Write(_), false)` (`drivers/src/supervisor.rs:238`) runs `systemctl revert`/`daemon-reload`/`reenable` even when `!managed(*scope).await?`, crashing `apply` for a `'manual'` daemon on Linux with no user manager although `observed` skipped `systemctl`; (c) `disabled()` (`planner/src/supervisor.rs:162`) uses `trim_start()` rather than `trim()`, failing on trailing whitespace, and `drivers/src/supervisor.rs:211` calls `disabled("", name)` unnecessarily when `!listed`.

```rust
// drivers/src/supervisor.rs:119
Os::Linux => {
    let (command, output) = ran(systemctl(scope).args(["is-active", "--quiet", &format!("{name}.timer")]), None).await?;
    match output.status.code() {
        Some(0) => Ok(Some(true)),
        Some(3 | 4) => Ok(Some(false)),
        _ => Err(JobError::Failed { command, output }),
    }
}
// drivers/src/supervisor.rs:238
(Act::Write(_), false) => if managed(*scope).await? { &[&["revert", &unit], &["daemon-reload"], &["reenable", &unit]] } else { &[] },
// drivers/src/supervisor.rs:210-215
let listed = file.starts_with(folder(Os::Macos, *scope, home));
if listed && disabled(&String::from_utf8_lossy(&succeeded(ran(command(root, "launchctl").args(["print-disabled", &domain]), None).await?)?.stdout), name) {
    succeeded(ran(command(root, "launchctl").args(["enable", &target]), None).await?)?;
}
// planner/src/supervisor.rs:162
printed.lines().any(|line| line.trim().strip_prefix('"').and_then(|line| line.strip_prefix(label)).and_then(|line| line.strip_prefix('"')) == Some(" => disabled"))
```

- **Break / command**: On Linux without `/run/user/<uid>/systemd/private`, applying a `start: 'manual'` daemon hits `JobError::Failed` at `systemctl --user revert`; in `tests/src/supervisor.rs`, passing `"\t\t\"label\" => disabled "` to `disabled` returns `false` at `01a8f6b`.
- **Removes / adds**: Removes silent `systemctl` error suppression, redundant `disabled("")` scan, and no-manager crash on manual writes.

### F7 [`fault`] [live-tests/tests/local_runs_unchanged.rs:43-65](file:///Users/bardiasamiee/Developer/zirbana/live-tests/tests/local_runs_unchanged.rs#L43-L65), [69](file:///Users/bardiasamiee/Developer/zirbana/live-tests/tests/local_runs_unchanged.rs#L69), [123-150](file:///Users/bardiasamiee/Developer/zirbana/live-tests/tests/local_runs_unchanged.rs#L123-L150)
Beyond its `#[ignore]`, `local_runs_unchanged.rs` asserts pre-decision-`[488]` output omitting `engine <version>: write|unchanged`, `timer zirbana.tend: load|unchanged`, and JSON `"engine": [...]`, and `Home::drop` boots out `DAEMON` alone without booting out the timer job.

Update lines 123, 127, 132, 140–145 to include `engine {VERSION}: write|unchanged`, `timer {TIMER}: load|unchanged`, and `"engine": [...]`, and boot out the home's timer label beside `DAEMON` in `Home::drop` once F15 settles non-default `--home` timer labels.

- **Break / command**: Running `cargo test --package zirbana-live-tests --test local_runs_unchanged -- --ignored` (after label isolation) fails immediately at line 123's `first_plan` assertion.
- **Removes / adds**: Restores conformance with decision `[488]`.

### F8 [`decision`] [docs/DESIGN.md:764](file:///Users/bardiasamiee/Developer/zirbana/docs/DESIGN.md#L764), [1465](file:///Users/bardiasamiee/Developer/zirbana/docs/DESIGN.md#L1465), [1719](file:///Users/bardiasamiee/Developer/zirbana/docs/DESIGN.md#L1719) and [crates/cli/src/main.rs:112](file:///Users/bardiasamiee/Developer/zirbana/crates/cli/src/main.rs#L112)
`5d30ced` contradicted three spec lines without amending them, and `Operation::Render` ([crates/cli/src/main.rs:112](file:///Users/bardiasamiee/Developer/zirbana/crates/cli/src/main.rs#L112)) still prints `"write a daemon's property list"` on Linux and for timers (`plan.rs:161, 169`).

1. **`docs/DESIGN.md:1465` (decision `[234]`)**: replace `after \`enable\` for a list in the supervisor's folder` with `after \`enable\` where \`launchctl print-disabled\` lists the label as disabled, for a list in the supervisor's folder alone`.
2. **`docs/DESIGN.md:764` (section `08.4` row `[05]`)**: replace `then \`enable\` and \`bootstrap\` for a list in the supervisor's folder` with `then \`enable\` where \`print-disabled\` lists the label as disabled and \`bootstrap\` for a list in the supervisor's folder`.
3. **`docs/DESIGN.md:1719` (decision `[488]`)**: replace `timer zirbana.tend: load|reload|unchanged` with `timer zirbana.tend: load|reload|write|unchanged` and add `, or written unloaded where no supervisor of its scope runs and a file differs`.
4. **`crates/cli/src/main.rs:112`**: change `#[display("write a daemon's property list")]` to `#[display("write a supervisor file")]`.

- **Break / command**: `rg -n 'after \`enable\`|timer zirbana\.tend:' docs/DESIGN.md` shows the drift directly.
- **Removes / adds**: Aligns specs and error prose with actual macOS and Linux behavior.

### F9 [`reduction`] [crates/drivers/src/supervisor.rs:269-277](file:///Users/bardiasamiee/Developer/zirbana/crates/drivers/src/supervisor.rs#L269-L277)
`written` spawns `sh -c` per file with a racy fixed `$1.new` temp filename and no `sync_all` even for `Scope::User`, where [crates/drivers/src/tend.rs:182-193](file:///Users/bardiasamiee/Developer/zirbana/crates/drivers/src/tend.rs#L182-L193) (`copied`) already performs atomic write-by-rename with workspace crates `tempfile::NamedTempFile::new_in` + `fs_err::create_dir_all` + `Permissions::from_mode` + `persist`.

```rust
async fn written(root: bool, logs: &Path, files: &BTreeMap<PathBuf, Vec<u8>>) -> Result<(), JobError> {
    if !root {
        let (logs, files) = (logs.to_owned(), files.clone());
        return tokio::task::spawn_blocking(move || {
            fs_err::create_dir_all(&logs)?;
            for (path, bytes) in files {
                let place = path.parent().unwrap_or_else(|| Path::new("."));
                fs_err::create_dir_all(place)?;
                let mode = if matches!(path.extension().and_then(OsStr::to_str), Some("service" | "timer")) { 0o644 } else { 0o600 };
                let mut staged = tempfile::NamedTempFile::new_in(place)?;
                io::Write::write_all(&mut staged, &bytes)?;
                staged.as_file().sync_all()?;
                staged.as_file().set_permissions(std::fs::Permissions::from_mode(mode))?;
                staged.persist(&path).map(drop).map_err(io::Error::from)?;
            }
            Ok(())
        })
        .await
        .map_err(|source| JobError::File(io::Error::from(source)))?
        .map_err(JobError::File);
    }
    let script = r#"mkdir -p "${1%/*}" "$3" && umask 077 && tmp=$(mktemp "$1.XXXXXX") && trap 'rm -f "$tmp"' EXIT && cat > "$tmp" && chmod "$2" "$tmp" && mv -f "$tmp" "$1" && trap - EXIT"#;
    for (path, bytes) in files {
        let mode = if matches!(path.extension().and_then(OsStr::to_str), Some("service" | "timer")) { "0644" } else { "0600" };
        let arguments = [OsStr::new("-c"), OsStr::new(script), OsStr::new("sh"), path.as_os_str(), OsStr::new(mode), logs.as_os_str()];
        succeeded(ran(command(true, "sh").args(arguments), Some(bytes)).await?)?;
    }
    Ok(())
}
```

- **Break / command**: Concurrent `written(false, ...)` calls on the same path collide on `$1.new` and leak it on error; `NamedTempFile` removes both the race and N `sh` forks per user-scope `apply`.
- **Removes / adds**: Replaces shell-per-file user writes and fixed `.new` temp files with ledger crates `tempfile` + `fs-err` (`sync_all` included) and `mktemp` under `sudo`.

### F10 [`reduction`] [crates/planner/src/guest.rs:184](file:///Users/bardiasamiee/Developer/zirbana/crates/planner/src/guest.rs#L184), [crates/cli/src/commands/apply.rs:52-58](file:///Users/bardiasamiee/Developer/zirbana/crates/cli/src/commands/apply.rs#L52-L58), [93-96](file:///Users/bardiasamiee/Developer/zirbana/crates/cli/src/commands/apply.rs#L93-L96), [crates/cli/src/commands/plan.rs:76-82](file:///Users/bardiasamiee/Developer/zirbana/crates/cli/src/commands/plan.rs#L76-L82), [crates/planner/src/plan.rs:23-30](file:///Users/bardiasamiee/Developer/zirbana/crates/planner/src/plan.rs#L23-L30)
Three duplications and one unreachable arm remain:
1. [crates/planner/src/guest.rs:184](file:///Users/bardiasamiee/Developer/zirbana/crates/planner/src/guest.rs#L184) still hardcodes `"/usr/bin:/bin:/usr/sbin:/sbin"` instead of calling `crate::supervisor::path(Os::Macos)` extracted in `5d30ced`.
2. [crates/cli/src/commands/apply.rs:52-58](file:///Users/bardiasamiee/Developer/zirbana/crates/cli/src/commands/apply.rs#L52-L58) and [plan.rs:76-82](file:///Users/bardiasamiee/Developer/zirbana/crates/cli/src/commands/plan.rs#L76-L82) duplicate the 7-line Mac guest filter, and `apply.rs:44-45` / `plan.rs:52-53` duplicate `supervisor::found` + `located`. Extract `active(guest, has_containers)` and `located_daemons(stated)` in `plan.rs` (two readers -> clears `single_reader`).
3. [crates/cli/src/commands/apply.rs:93-96](file:///Users/bardiasamiee/Developer/zirbana/crates/cli/src/commands/apply.rs#L93-L96) constructs `Plan::Local { .., containers: Some(planned), .. }` solely to print it, then writes an unreachable `let Plan::Local { .. } = plan else { return Ok(()) };`. Extract `pub struct LocalPlan` in `crates/planner/src/plan.rs` implementing `Display` and `Serialize`, with `Plan::Local(LocalPlan)`, so `apply.rs` formats `LocalPlan` directly without matching or re-wrapping `containers`.

- **Break / command**: `rg '/usr/bin:/bin:/usr/sbin:/sbin' crates/` hits `guest.rs:184` beside `supervisor.rs:132`; `rg 'else \{ return Ok\(\(\)\) \}' crates/cli/src/commands/apply.rs` hits line 96.
- **Removes / adds**: Removes 1 hardcoded `PATH`, 2 duplicated blocks, 1 unreachable `else`, and 1 redundant `Option` wrap/unwrap; adds `LocalPlan`.

### F11 [`structure`] [crates/cli/src/commands/apply.rs:36-112](file:///Users/bardiasamiee/Developer/zirbana/crates/cli/src/commands/apply.rs#L36-L112) and [crates/drivers/src/supervisor.rs:155-265](file:///Users/bardiasamiee/Developer/zirbana/crates/drivers/src/supervisor.rs#L155-L265)
`5d30ced`'s commit message falsely claimed "`run` of apply sits under sixty lines (row [195])": `apply::run` is 77 lines ([tests/src/snapshots/metrics.snap:47](file:///Users/bardiasamiee/Developer/zirbana/tests/src/snapshots/metrics.snap#L47) stayed `long_functions: 4`), and `supervisor::changed` is 111 lines ([metrics.snap:92](file:///Users/bardiasamiee/Developer/zirbana/tests/src/snapshots/metrics.snap#L92) stayed `long_functions: 2`) because nesting 59-line `async fn launchd` (`lines 163-221`) inside `changed` still counts inside `changed`'s AST span ([tests/src/metrics.rs:47](file:///Users/bardiasamiee/Developer/zirbana/tests/src/metrics.rs#L47)) and violates `rust:coding` `[01]` and `code:refactor` `[05]` row `[03]`.

Reading Rasm's `SINGLE_READER` source (`Rasm/tools/dylint/items/modules.rs:107-169, 457-471`) shows why `crates/planner/src/supervisor/{launchd,systemd}.rs` passes without `#[expect]`: `movable()` returns `false` whenever a submodule function reads any private helper in its own submodule (`reach.hidden == true`). Splitting `crates/drivers/src/supervisor.rs` into `supervisor/launchd.rs` and `supervisor/systemd.rs` (**Plan P2**) and applying F10 to `apply.rs` drops `zirbana-cli` `long_functions` `4 -> 3` and `zirbana-drivers` `long_functions` `2 -> 1` cleanly.

- **Break / command**: `cargo nextest run -p zirbana-tests metrics` reflects `long_functions` dropping `4 -> 3` (`zirbana-cli`) and `2 -> 1` (`zirbana-drivers`).
- **Removes / adds**: Removes nested 59-line `fn launchd` and both long-function violations; adds `supervisor/{launchd,systemd}.rs` mirroring `planner`.

### F12 [`cost`] [crates/planner/src/supervisor/systemd.rs:53](file:///Users/bardiasamiee/Developer/zirbana/crates/planner/src/supervisor/systemd.rs#L53), [74-75](file:///Users/bardiasamiee/Developer/zirbana/crates/planner/src/supervisor/systemd.rs#L74-L75) and [crates/planner/src/supervisor/launchd.rs:125](file:///Users/bardiasamiee/Developer/zirbana/crates/planner/src/supervisor/launchd.rs#L125)
`systemd.rs:53, 74-75` allocates three intermediate `Vec<String>`s for `.join(...)` where workspace dependency `itertools::Itertools::format` (`STANDARD.md` ledger row `[47]`) formats lazily; `launchd.rs:125` chains three `.replace(...)` calls (3 `String` allocations per key and value even on clean text), whereas `BytesText::from_escaped` (`quick-xml-0.42.0/src/events/mod.rs:563`) accepts `Cow<'_, str>`.

```rust
// systemd.rs (add `use itertools::Itertools as _;`)
Some(format!("ExecStart={}", line.format(" "))),
// lines 74-75:
let unit = ordered.chain([limited]).format("\n");
Ok(format!("[Unit]\n{unit}\n\n[Service]\n{}\n{installed}\n[{SECTION}]\n{KEY}={limit}\n", service.into_iter().flatten().format("\n")))

// launchd.rs:125 (add `use std::borrow::Cow;`)
let text = |text: &str| {
    let escaped = if text.contains(['&', '<', '>']) {
        Cow::Owned(text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;"))
    } else {
        Cow::Borrowed(text)
    };
    BytesText::from_escaped(escaped)
};
```

- **Note**: `quick_xml::escape::partial_escape` (`quick-xml-0.42.0/src/escape.rs:128-130`) cannot replace this because it escapes `\r` as `&#13;`, contradicting decision `[230]` ("a carriage return written raw").
- **Break / command**: `tests/src/supervisor.rs` golden XML and unit tests stay byte-identical with zero intermediate `Vec`s in `systemd::unit` and zero heap allocations per clean key/string in `launchd::plist`.
- **Removes / adds**: Removes 3 `Vec<String>` allocations per unit and 3 `String` allocations per clean plist key/string.

### F13 [`depth`] Decision-by-decision depth audit (`READS`, `DESIGN.md` section 08, `STANDARD.md` `[161]` & `[195]`, `BRIEF.md` `[69]`–`[72]`)

| Decision / Row                     | Capability                                                                              | Status      | Exact gap at `01a8f6b`                                                                                                                                                                                                                                                                                                             |
| :--------------------------------- | :-------------------------------------------------------------------------------------- | :---------- | :--------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `[225]`, `08.2[04]`, `[161]`       | Daemon `ready` probes (`http`/`tcp`/`exec` on `127.0.0.1`, `ExecStartPost=` on systemd) | **absent**  | `apply.rs:106-109` does not wait on `daemon.keep.ready`; `systemd.rs:45-50` ignores `Http`/`Tcp`/`Exec`                                                                                                                                                                                                                            |
| `[230]`                            | launchd XML property lists                                                              | **whole**   | Matches `plutil -convert xml1`, raw `\r`, sorted keys, `LimitLoadToSessionType`                                                                                                                                                                                                                                                    |
| `[232]`                            | Default `PATH`, bare lookup, uploaded path                                              | **partial** | `found` bugs (F3), `guest.rs:184` hardcoded `PATH` (F10), upload absent (`[241]`)                                                                                                                                                                                                                                                  |
| `[234]`                            | launchd `bootout` loop, conditional `enable`, `bootstrap`                               | **partial** | Works for `listed`; spec `[234]`/`08.4[05]` stale (F8); no live case tests a previously disabled label                                                                                                                                                                                                                             |
| `[235]`, `[161]`                   | Byte-diff drift, `NeedDaemonReload`/drop-ins, Mac system orphan                         | **partial** | `supervisor.rs:69` misses a Mac system job whose plist was deleted after moving to user scope; `timed` checks no `NeedDaemonReload`/drop-in on `.timer`                                                                                                                                                                            |
| `[236]`, `[252]`, `[486]`, `[195]` | Daemon log rotation & orphan cleanup in `tend`                                          | **partial** | [crates/drivers/src/tend.rs:81-102](file:///Users/bardiasamiee/Developer/zirbana/crates/drivers/src/tend.rs#L81-L102) and [crates/cli/src/commands/tend.rs:34-38](file:///Users/bardiasamiee/Developer/zirbana/crates/cli/src/commands/tend.rs#L34-L38) read `Scope::User` alone; `/var/lib/zirbana/logs` never rotated or cleaned |
| `[241]`, `[420]`                   | Upload `binary: file(...)` relative to definition folder at `0755`, drift, removal      | **absent**  | `files()` emits `daemons/<name>/<file>` (`supervisor.rs:106`), but nothing reads, copies, diffs, or removes the binary                                                                                                                                                                                                             |
| `[250]`, `[251]`, `[489]`          | `tend` timer rendering and Linux `.timer` lifecycle                                     | **partial** | `.timer` written at `0600` (F1); timer removal filters `--type=service` (F2); `timed` swallows errors (F6)                                                                                                                                                                                                                         |
| `[383]`, `[441]`                   | Typed `CommandLine { program: Program, arguments }`                                     | **partial** | Decoded and checked, but `located` does not narrow `Program` (F5)                                                                                                                                                                                                                                                                  |
| `[419]`                            | Refuse absent bare program as `Unresolved` naming daemon, program, host                 | **partial** | Hardcodes `Subject::Local`; `apply` refusal untested (F5)                                                                                                                                                                                                                                                                          |
| `[485]`                            | Log limit in supervisor file (`ZirbanaLogsMaxSize` / `[X-Zirbana]`)                     | **whole**   | Written and parsed accurately on both supervisors                                                                                                                                                                                                                                                                                  |
| `[487]`                            | `tend` orphan deadline removal                                                          | **whole**   | Implemented in [crates/planner/src/tend.rs:70-76](file:///Users/bardiasamiee/Developer/zirbana/crates/planner/src/tend.rs#L70-L76)                                                                                                                                                                                                 |
| `[488]`, `[195]`                   | `apply` installs engine copy + `tend` timer; `plan` prints both                         | **partial** | `up` not built (phase 06); `Act::Write` absent from `[488]` (F8); `local_runs_unchanged.rs` stale (F7); `zirbana.tend` collides across `--home` on macOS (F15)                                                                                                                                                                     |
| `[490]`                            | `plan` prints placed process replica counts                                             | **partial** | Drops replica counts in `planner/src/plan.rs:180-184` (F4)                                                                                                                                                                                                                                                                         |

Whole-product check (`BRIEF.md` `[69]`–`[72]`, `coverage.md`, [docs/research/shape-whole.md:655](file:///Users/bardiasamiee/Developer/zirbana/docs/research/shape-whole.md#L655)): consumers running host daemons (`github.runner()` per environment, bare-host workers, machine baselines) share one pipeline with no consumer branching once `located` takes host `Subject` (P1), `Binary::File` uploads flow through `files`/`planned`/`changed` (P3), and daemon `ready` probes run at `apply` / `ExecStartPost=` (P4).

### F14 [`depth`] [crates/drivers/src/supervisor.rs](file:///Users/bardiasamiee/Developer/zirbana/crates/drivers/src/supervisor.rs) and [crates/cli/src/commands/apply.rs:106-109](file:///Users/bardiasamiee/Developer/zirbana/crates/cli/src/commands/apply.rs#L106-L109)
Two core daemon capabilities in `DESIGN.md` section 08 are absent (`F13`):
1. **Uploads (`[241]`, `[420]`)**: `emitted()` ([crates/cli/src/commands/emit.rs:24](file:///Users/bardiasamiee/Developer/zirbana/crates/cli/src/commands/emit.rs#L24)) runs in the definition's folder; returning its canonical directory lets `plan`/`apply` read each `Binary::File(relative)` relative to that folder, include `(kept(daemon.scope, home, Own::Upload { name, file }), bytes)` in `files()`, diff it via `observed()` reading `daemons/<prefix>*/*`, write uploads at mode `0755` in `written`, and remove `daemons/<name>/<file>` + empty parent folder on `Act::Remove` (**Plan P3**).
2. **Daemon `ready` probes (`[225]`, `08.2[04]`, `[161]`)**: [crates/drivers/Cargo.toml](file:///Users/bardiasamiee/Developer/zirbana/crates/drivers/Cargo.toml) already includes `tokio` (`net`, `process`, `time`), `hyper` (`client`, `http1`), `hyper-util` (`tokio`), and `http-body-util`. A `supervisor::ready(os, scope, name, ready)` probes `127.0.0.1:<port>` via `tokio::net::TcpStream::connect` (`Ready::Tcp`), `hyper::client::conn::http1::handshake` + `GET <path>` expecting `< 400` with no redirect (`Ready::Http`), or `tokio::process::Command` (`Ready::Exec`) every 1 s under `tokio::time::timeout(within, ...)`, failing early if `observed_status` leaves `Running` (matching [crates/drivers/src/docker/probe.rs:26-81](file:///Users/bardiasamiee/Developer/zirbana/crates/drivers/src/docker/probe.rs#L26-L81)) (**Plan P4**).

- **Break / command**: Applying a definition with `binary: { file: "./bin/sync" }` or `keep: { ready: { tcp: 9999, within: "2s" } }` currently fails at exec with `ENOENT` or succeeds immediately while nothing listens on port `9999`.
- **Removes / adds**: Completes decisions `[225]`, `[241]`, and `[420]` using only already-pinned workspace crates.

### F15 [`owner`] [crates/planner/src/supervisor.rs:314-332](file:///Users/bardiasamiee/Developer/zirbana/crates/planner/src/supervisor.rs#L314-L332) and [crates/planner/src/guest.rs:177-189](file:///Users/bardiasamiee/Developer/zirbana/crates/planner/src/guest.rs#L177-L189)
On macOS, launchd's `gui/<uid>` domain is per-user while `--home` varies per invocation, so `zirbana apply --home /tmp/...` (including `local_runs_unchanged.rs`) overwrites the owner's `zirbana.tend` job (open row `[195]`):
- **Option A (recommended)**: Keep `zirbana.tend` / `zirbana.lima` when canonical `home` equals the user's real `$HOME`, and append `.{8-hex-sha256(canonical_home)}` when `--home` differs. Cost: ~15 lines in `planner::supervisor` + `cli`, preserves decision `[250]`'s fixed label for normal users, isolates multi-home and un-ignores `local_runs_unchanged.rs`; slight cost of two label shapes when `--home` differs from `$HOME`.
- **Option B**: Keep one global `zirbana.tend` label always and run `local_runs_unchanged.rs` only inside a macOS VM. Cost: zero production code change, but two `--home` folders of one user keep colliding and `local_runs_unchanged.rs` stays ignored on developer Macs.

---

## 3. Bounded change plans

### P1. Type-safe, host-parameterized `located` (fixes F5)
- **Files**: [crates/document/src/local.rs](file:///Users/bardiasamiee/Developer/zirbana/crates/document/src/local.rs), [crates/planner/src/supervisor.rs](file:///Users/bardiasamiee/Developer/zirbana/crates/planner/src/supervisor.rs), [crates/planner/src/supervisor/launchd.rs](file:///Users/bardiasamiee/Developer/zirbana/crates/planner/src/supervisor/launchd.rs), [crates/planner/src/supervisor/systemd.rs](file:///Users/bardiasamiee/Developer/zirbana/crates/planner/src/supervisor/systemd.rs), [crates/planner/src/guest.rs](file:///Users/bardiasamiee/Developer/zirbana/crates/planner/src/guest.rs), [crates/cli/src/commands/plan.rs](file:///Users/bardiasamiee/Developer/zirbana/crates/cli/src/commands/plan.rs), [crates/cli/src/commands/apply.rs](file:///Users/bardiasamiee/Developer/zirbana/crates/cli/src/commands/apply.rs), [crates/cli/tests/plan.rs](file:///Users/bardiasamiee/Developer/zirbana/crates/cli/tests/plan.rs), [tests/src/supervisor.rs](file:///Users/bardiasamiee/Developer/zirbana/tests/src/supervisor.rs), [live-tests/tests/supervisor_carries_out_a_plan.rs](file:///Users/bardiasamiee/Developer/zirbana/live-tests/tests/supervisor_carries_out_a_plan.rs), [live-tests/tests/systemd_keeps_a_unit.rs](file:///Users/bardiasamiee/Developer/zirbana/live-tests/tests/systemd_keeps_a_unit.rs).
- **Steps**:
  1. Add defaulted `P = Program` to `CommandLine<P = Program>` (`pub program: P`) and `Daemon<K = Keep, S = Option<Scope>, O = Option<Id<{ Kind::Machine }>>, P = Program>` (`command: CommandLine<P>`) in `crates/document/src/local.rs:96, 142`; `#[schemars(with = "Vec<String>", length(min = 1))]` stays unchanged.
  2. Add `#[derive(Debug, Clone, PartialEq, Eq)] pub enum Executable { Absolute(String), Uploaded(String) }` in `crates/planner/src/supervisor.rs`.
  3. Change `located<O>(within: &Subject, daemons: Vec<Daemon<Keep, Scope, O, Program>>, found: &BTreeMap<(Scope, String), String>) -> Result<Vec<Daemon<Keep, Scope, O, Executable>>, NEVec<Refusal>>`.
  4. Restrict `files`, `planned`, `launchd::job`, `systemd::unit`, `systemd::environment` to `Daemon<Keep, Scope, O, Executable>`, deleting the dead `Program::Bare` arm in `files()`, and return `Daemon<Keep, Scope, Option<Id<{ Kind::Machine }>>, Executable>` from `guest::agent`.
  5. Update `cli`, `tests/src/supervisor.rs` (adding a `Kind::Machine` host case), `crates/cli/tests/plan.rs` (adding `&["apply"]` + `left == []`), and both live tests.
- **Check**: Deleting `located(...)` in `apply.rs` fails to compile; `cargo nextest run -p zirbana-cli -p zirbana-tests` passes with the new `apply` refusal row.

### P2. Split `crates/drivers/src/supervisor.rs` by supervisor and shrink `apply::run` under 60 lines (fixes F1, F2, F6, F9, F10, F11)
- **Files**: [crates/drivers/src/supervisor.rs](file:///Users/bardiasamiee/Developer/zirbana/crates/drivers/src/supervisor.rs), new `crates/drivers/src/supervisor/launchd.rs`, new `crates/drivers/src/supervisor/systemd.rs`, [crates/planner/src/plan.rs](file:///Users/bardiasamiee/Developer/zirbana/crates/planner/src/plan.rs), [crates/planner/src/guest.rs](file:///Users/bardiasamiee/Developer/zirbana/crates/planner/src/guest.rs), [crates/cli/src/commands/apply.rs](file:///Users/bardiasamiee/Developer/zirbana/crates/cli/src/commands/apply.rs), [crates/cli/src/commands/plan.rs](file:///Users/bardiasamiee/Developer/zirbana/crates/cli/src/commands/plan.rs), [tests/src/snapshots/metrics.snap](file:///Users/bardiasamiee/Developer/zirbana/tests/src/snapshots/metrics.snap).
- **Steps**:
  1. Move macOS `observed`, `observed_status`, `changed`, and private `domain`/`timeout` into `crates/drivers/src/supervisor/launchd.rs`; move Linux `observed`, `observed_status`, `timed`, `changed`, and private `managed`/`systemctl`/`runtime` into `crates/drivers/src/supervisor/systemd.rs` with F1, F2, F6, F9 applied. Keep `JobError`, `found`, `written`, `command`, `ran`, `succeeded`, and thin dispatchers in `supervisor.rs`.
  2. Extract `pub struct LocalPlan` in `crates/planner/src/plan.rs`, replace `guest.rs:184`'s hardcoded `PATH` with `crate::supervisor::path(Os::Macos)`, and extract `active` + `located_daemons` in `plan.rs` for both `plan::run` and `apply::run`.
  3. Regenerate `tests/src/snapshots/metrics.snap`.
- **Check**: `cargo clippy` + Rasm `dylint` report zero `single_reader` findings, and `metrics.snap` drops `zirbana-cli` `long_functions` `4 -> 3` and `zirbana-drivers` `long_functions` `2 -> 1`.

### P3. End-to-end `Binary::File` uploads (`[241]`, `[420]`, F14)
- **Files**: [crates/cli/src/commands/emit.rs](file:///Users/bardiasamiee/Developer/zirbana/crates/cli/src/commands/emit.rs), [crates/cli/src/commands/plan.rs](file:///Users/bardiasamiee/Developer/zirbana/crates/cli/src/commands/plan.rs), [crates/cli/src/commands/apply.rs](file:///Users/bardiasamiee/Developer/zirbana/crates/cli/src/commands/apply.rs), [crates/planner/src/supervisor.rs](file:///Users/bardiasamiee/Developer/zirbana/crates/planner/src/supervisor.rs), [crates/drivers/src/supervisor.rs](file:///Users/bardiasamiee/Developer/zirbana/crates/drivers/src/supervisor.rs), [tests/src/supervisor.rs](file:///Users/bardiasamiee/Developer/zirbana/tests/src/supervisor.rs), [live-tests/tests/supervisor_carries_out_a_plan.rs](file:///Users/bardiasamiee/Developer/zirbana/live-tests/tests/supervisor_carries_out_a_plan.rs), [live-tests/tests/systemd_keeps_a_unit.rs](file:///Users/bardiasamiee/Developer/zirbana/live-tests/tests/systemd_keeps_a_unit.rs).
- **Steps**:
  1. Return the definition file's canonical directory from `emitted()`.
  2. Read each `Binary::File(relative)` relative to that directory into `uploads: BTreeMap<Name, Vec<u8>>` before planning (`EngineError::File` if absent).
  3. Emit `(kept(daemon.scope, home, Own::Upload { name, file }), bytes)` in `files()`, assign mode `0755` for paths under `daemons/<name>/` in `written`, read `daemons/<prefix>*/*` in `observed()`, and remove `daemons/<name>/<file>` + empty parent directory in `Act::Remove`.
- **Check**: Live launchd/systemd test with `binary: { file: "./bin/tool" }` executes the uploaded binary at `0755`, reloads on byte change, and deletes `daemons/<name>/tool` on removal.

### P4. Daemon `ready` probes (`[225]`, `08.2[04]`, open row `[161]`, F14)
- **Files**: `crates/drivers/src/supervisor/probe.rs` (new), [crates/drivers/src/supervisor.rs](file:///Users/bardiasamiee/Developer/zirbana/crates/drivers/src/supervisor.rs), [crates/cli/src/commands/apply.rs](file:///Users/bardiasamiee/Developer/zirbana/crates/cli/src/commands/apply.rs), [crates/cli/src/main.rs](file:///Users/bardiasamiee/Developer/zirbana/crates/cli/src/main.rs), [crates/planner/src/supervisor/systemd.rs](file:///Users/bardiasamiee/Developer/zirbana/crates/planner/src/supervisor/systemd.rs), [tests/src/supervisor.rs](file:///Users/bardiasamiee/Developer/zirbana/tests/src/supervisor.rs), [live-tests/tests/supervisor_carries_out_a_plan.rs](file:///Users/bardiasamiee/Developer/zirbana/live-tests/tests/supervisor_carries_out_a_plan.rs), [live-tests/tests/systemd_keeps_a_unit.rs](file:///Users/bardiasamiee/Developer/zirbana/live-tests/tests/systemd_keeps_a_unit.rs).
- **Steps**:
  1. Implement `supervisor::ready(os, scope, name, ready: &Ready)` using `TcpStream::connect`, `hyper::client::conn::http1::handshake`, and `tokio::process::Command` in a 1 s loop bounded by `within`, failing early if `observed_status` leaves `Running`.
  2. Call `supervisor::ready` in `apply.rs` after `Act::Load` / `Act::Reload` when `daemon.keep.ready` is `Some(Ready::Http(_) | Ready::Tcp(_) | Ready::Exec(_))`.
  3. Optionally add hidden `zirbana probe` and `ExecStartPost=` in `systemd.rs` to gate every systemd start per row `[161]`.
- **Check**: Applying a daemon with `keep: { ready: { tcp: <unused_port>, within: "2s" } }` fails `apply` after 2 s; one binding the port after 500 ms succeeds.

---

## 4. Consumer sets, decisions, open rows, and closing ledger

### Consumer sets for the landing agent
1. **Supervisor driver + systemd/launchd correctness & split**: F1, F2, F3, F6, F9, F11 (P2), F12.
2. **Stage-narrowed `located` + host `Subject` + binary refusal test**: F5 (P1).
3. **Placed process replica counts**: F4.
4. **Daemon depth (`Binary::File` uploads + `ready` probes) & `--home` timer isolation**: F7, F14 (P3, P4), F15 (after owner decision).
5. **Spec amendments & open rows**: F8.

### Decisions amended / needed
- **Amend `docs/DESIGN.md` `[234]` & `08.4[05]`**: conditional `enable` only where `launchctl print-disabled` lists the label as disabled (exact text in F8).
- **Amend `docs/DESIGN.md` `[488]`**: add `write` for `timer zirbana.tend` when no supervisor of its scope runs (exact text in F8).
- **New decision (if F15 Option A chosen)**: suffix non-default `--home` own-job labels (`zirbana.tend.<hash>`, `zirbana.lima.<hash>`) on macOS so two homes of one user never collide.

### `docs/STANDARD.md` section 08 open rows
- **Row `[161]` ([docs/STANDARD.md:220](file:///Users/bardiasamiee/Developer/zirbana/docs/STANDARD.md#L220))**: `5d30ced` closed only the launchd `enabled` override leak and half of bare-program lookup (`local` only); after Consumer Sets 1–2 land, remove the override leak, bare lookup, and `supervisor::changed` > 60 lines, keeping `Binary::File` upload (until P3), daemon readiness probes (until P4), Mac deleted-plist system orphan (`supervisor.rs:69`), and no-systemd Linux test.
- **Row `[195]` ([docs/STANDARD.md:238](file:///Users/bardiasamiee/Developer/zirbana/docs/STANDARD.md#L238))**: `5d30ced` resolved only the `ERR_MODULE_NOT_FOUND` tempdir location and Linux no-manager timer write, leaving `apply::run` > 60 lines (77 lines), `local_runs_unchanged.rs`'s stale `[488]` assertions, `--home` `zirbana.tend` collision (F15), and system-scope `tend` log rotation/cleanup.

### Closing ledger (`common.md`)
- **Changes made**: Read-only review; no repository file modified. (`write_file` to `SCRATCH/agents/review-5d30ced/report.md` was denied by the harness permission rule, so this final message is the complete report.) Refused alternatives: (1) `quick_xml::escape::partial_escape` for `launchd.rs:125` — escapes `\r` as `&#13;` (`quick-xml-0.42.0/src/escape.rs:128-130`), contradicting decision `[230]`; (2) merging `Subject::Program` into `Subject::Thing` or `Field::Program` — breaks `Rule::Name` and `Refusal::Unresolved` grammar; (3) running `enable` on `'manual'` launchd reloads — contradicts `docs/DESIGN.md:677` ("with no `enable` or `disable`") and adds an unnecessary `print-disabled` process.
- **Breaks before and after**: Read-only review; breaks establishing F1–F6 are named inside each finding.
- **Spec lines contradicted at `01a8f6b`**:
  - [docs/DESIGN.md:1721](file:///Users/bardiasamiee/Developer/zirbana/docs/DESIGN.md#L1721) (`[490]`) by `crates/planner/src/plan.rs:180-184` and `tests/src/plan.rs:258-269` (F4)
  - [docs/DESIGN.md:1650](file:///Users/bardiasamiee/Developer/zirbana/docs/DESIGN.md#L1650) (`[419]`) by `crates/planner/src/supervisor.rs:148` (hardcoded `Subject::Local`, F5)
  - [docs/DESIGN.md:1465](file:///Users/bardiasamiee/Developer/zirbana/docs/DESIGN.md#L1465) (`[234]`) & [docs/DESIGN.md:764](file:///Users/bardiasamiee/Developer/zirbana/docs/DESIGN.md#L764) (`08.4[05]`) by `crates/drivers/src/supervisor.rs:210-214` (F8)
  - [docs/DESIGN.md:1719](file:///Users/bardiasamiee/Developer/zirbana/docs/DESIGN.md#L1719) (`[488]`) by `crates/planner/src/plan.rs:54`, `tests/src/plan.rs:203-205, 223`, and `live-tests/tests/local_runs_unchanged.rs:123-150` (F7, F8)
  - [docs/DESIGN.md:1472](file:///Users/bardiasamiee/Developer/zirbana/docs/DESIGN.md#L1472) (`[241]`) & [docs/DESIGN.md:1651](file:///Users/bardiasamiee/Developer/zirbana/docs/DESIGN.md#L1651) (`[420]`) unimplemented across `planner`, `drivers`, `cli` (F13, F14)
  - [docs/DESIGN.md:1456](file:///Users/bardiasamiee/Developer/zirbana/docs/DESIGN.md#L1456) (`[225]`) & [docs/DESIGN.md:680](file:///Users/bardiasamiee/Developer/zirbana/docs/DESIGN.md#L680) (`08.2[04]`) unimplemented for daemons across `drivers` and `apply.rs` (F13, F14)
- **Unverified**:
  - `Unverified:` Whether `systemctl is-active --quiet` on systemd 255–262 exits `3` vs `4` for an unloaded/absent `.timer` and `1` for bus failure — settle in the Linux systemd test container with `systemctl --user is-active --quiet nonexistent.timer; echo $?` and `XDG_RUNTIME_DIR=/nonexistent systemctl --user is-active --quiet zirbana.tend.timer; echo $?`.
  - `Unverified:` Whether splitting `crates/drivers/src/supervisor.rs` into `supervisor/{launchd,systemd}.rs` passes every Rasm dylint lint (`single_reader`, `blocking_call_in_async`) — settle with `ZIRBANA_SCRATCH=$SCRATCH .claude/tools/check.sh review-5d30ced -p zirbana-drivers -- crates/drivers/src/supervisor.rs crates/drivers/src/supervisor/launchd.rs crates/drivers/src/supervisor/systemd.rs`.
  - `Unverified:` Whether `changed` on macOS successfully reloads a label that was explicitly `launchctl disable`d before `Load` — settle by adding a live case in `live-tests/tests/supervisor_carries_out_a_plan.rs` calling `launchctl disable` before `applied(...)` and asserting `Status::Running`.

