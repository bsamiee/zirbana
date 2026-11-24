# [SUPERVISORS_AUDIT]

Audit of how the engine runs a daemon under launchd and systemd, keeps its own session process, rotates daemon logs, and schedules `tend`, read against `HEAD` (`b9c39e9`) on 2026-11-24. Code is cited as `path:line` of `git show HEAD:<path>`, specs as `DESIGN:line` and decision numbers, and research rows as `this-computer.md 07 [n]`. Facts rest on four kinds of source:
- `launchd.plist(5)` and `launchctl(1)` of macOS 27.2.1 (26B131), saved as `scratchpad/agents/behind-supervisors/launchd.plist.5.txt` and `launchctl.1.txt` and cited `P:n` and `M:n`
- systemd's own man pages at `v262.2` (2026-11-05, the newest tag)
- Peers read at their newest tags, recorded in `scratchpad/agents/behind-supervisors/peers-fields.md` and `peers-background.md`
- Runs, marked `run`: on this Mac under `gui/501`, one job labelled `zirbana.zirbana-trial-supv.local.logs`, booted out after its run, with no file written in `~/Library/LaunchAgents`; and in two systemd containers, `zirbana-trial-supv-u2404` (Ubuntu 24.04, systemd 255.4, the floor of the six distributions) and `zirbana-trial-supv-f45` (Fedora 45, systemd 262.1), each built from `live-tests/tests/systemd_limits_hold/*.Dockerfile` and removed with its image and the base it pulled

The script of the systemd runs is `scratchpad/agents/behind-supervisors/t-systemd.sh`. The owner's Colima, Docker's settings, `~/Library/LaunchAgents`, and every other job were left as found.

Marks: `fault` (wrong behavior), `reduction` (code or calls that go with no loss), `depth` (capability completed), `decision` (a spec line a fact contradicts, with amended text), `owner` (changes what a consumer writes), `refused` (considered, and the fact against it). Ranked by mark, then by what each removes.

Count: 9 `fault`, 2 `reduction`, 4 `depth`, 8 `decision`, 4 `owner`, 20 `refused`.

## [01]-[FAULT]

### F1. A `'manual'` daemon on launchd starts at every login once it has been started once

- Bears on: `crates/drivers/src/supervisor.rs:167-171`, `DESIGN:665` (row [01], launchd cell), decision [405]
- What stands: a manual job is written to `~/Library/LaunchAgents` and `launchctl disable`d (`:169`). A start, by `DESIGN:665`, is `enable` then `bootstrap`, and `Step::Reload` runs `enable` then `bootstrap` for every reloaded job (`:168`), a manual one included. So a manual job is enabled after its first start. Its file still sits in a folder launchd loads at login (`man launchd` FILES, lines 54-60), and `RunAtLoad` is always true (`crates/planner/src/supervisor.rs:203`), so from that login on it starts with its user. Decision [405] says a manual daemon reloads "with no `enable`", and the driver's launchd half breaks it. The systemd half keeps it. No case covers it: `supervisor_carries_out_a_plan.rs:122` writes and removes a manual job and never reloads a started one.
- Run: a property list bootstrapped from a folder of the engine's own into `gui/501` with no `enable` loaded and ran (`bootstrap` exit 0, `launchctl print` `state = running`). `launchctl print-disabled gui/501` gained no entry for it. Before the run, that database held five `zirbana-trial-...` entries that earlier trials left (`disabled` and `enabled`), which no command removes (open row [161]).
- Replace: a manual daemon's property list lives in the engine's `daemons` folder, which no domain reads at login or boot. A start or reload of it is `bootstrap <domain> <that path>`, and neither `enable` nor `disable` is ever run for it.

```rust
// crates/planner/src/supervisor.rs, in `planned`, the launchd file of a daemon
Rendered::Launchd(bytes) => {
    let path = match daemon.keep.start {
        Start::Manual => kept(daemon.scope, home, Own::Job { name: &name }),
        Start::Boot | Start::Login => folder(Os::Macos, daemon.scope, home).join(format!("{name}.plist")),
    };
    BTreeMap::from([(path, bytes.clone())])
}
// crates/planner/src/supervisor.rs, `kept`
Own::Job { name } => folder.join(format!("daemons/{name}.plist")),

// crates/drivers/src/supervisor.rs, `changed`: a job's file is its list or its unit, wherever it sits
let job = written.keys().chain(removed).find(|path| path.extension().is_some_and(|extension| extension == "plist" || extension == "service"));
let commands: &[&[&OsStr]] = match (step, job) {
    (Step::Load | Step::Reload, Some(file)) if file.starts_with(folder(os, scope, home)) => &[&[OsStr::new("enable"), OsStr::new(&target)], &[OsStr::new("bootstrap"), OsStr::new(&domain), file.as_os_str()]],
    (Step::Load | Step::Reload, Some(file)) => &[&[OsStr::new("bootstrap"), OsStr::new(&domain), file.as_os_str()]],
    (Step::Load | Step::Reload, None) | (Step::Write | Step::Remove, _) => &[],
};
```

- `observed` already reads `kept(scope, home, Own::Folder).join("daemons")` for files under the prefix (`crates/drivers/src/supervisor.rs:59`), so a manual list is held and compared with no new reading. A change of `start` moves the file between folders, and decision [430] already removes the old path before the new change.
- Removes: the `disable` call and the launchctl call of `Step::Write`, every override entry the engine would write for a manual job, and the leak into login. Adds: one `Own` variant and one guard arm.
- Mark: `fault`

### F2. A unit whose `start` turns `'manual'` keeps its enable link, and a reload never undoes a person's `disable`

- Bears on: `crates/drivers/src/supervisor.rs:178-184`, `crates/planner/src/supervisor.rs:290-299`, `DESIGN:752` (section 08.4 row [05])
- What stands: every unit is written with `[Install] WantedBy=` (`planner:296`). A loaded unit whose bytes changed takes `Reload`, which is `daemon-reload` then `restart` (`drivers:180`). A unit changed from `'login'` or `'boot'` to `'manual'` keeps its `default.target.wants` or `multi-user.target.wants` link and starts at the next boot. `DESIGN:752` gives "`daemon-reload`, `enable`, then restart", and `Reload` runs no `enable`.
- Run (255 and 262): a unit enabled under `multi-user.target`, rewritten with no `[Install]` section, reloaded, then `systemctl reenable`: exit 0, its link removed (`Removed '/etc/systemd/system/multi-user.target.wants/...'`), and `is-enabled` reads `static`. `enable` of a unit with no `[Install]` prints systemd's note and exits 0.
- Replace: the unit's bytes decide whether it is enabled. A manual unit has no `[Install]` section, and every write runs `reenable`, which links a unit with one and unlinks a unit without one.

```rust
// crates/planner/src/supervisor.rs, `unit`
let install = match (daemon.keep.start, scope) {
    (Start::Manual, _) => String::new(),
    (Start::Boot | Start::Login, Scope::User) => "\n[Install]\nWantedBy=default.target\n".to_owned(),
    (Start::Boot | Start::Login, Scope::System) => "\n[Install]\nWantedBy=multi-user.target\n".to_owned(),
};
// service: format!("[Unit]\n{}\n\n[Service]\n{}\n{install}", ...)

// crates/drivers/src/supervisor.rs, the systemd steps (F3 adds `reset-failed` to `Reload`, F4 adds `revert`)
Step::Load => &[&["revert", &unit], &["daemon-reload"], &["reenable", &unit], &["restart", &unit]],
Step::Reload => &[&["revert", &unit], &["daemon-reload"], &["reenable", &unit], &["reset-failed", &unit], &["restart", &unit]],
Step::Write => &[&["revert", &unit], &["daemon-reload"], &["reenable", &unit]],
```

- Run (255): `reenable` of a unit with no `[Install]` that was never linked exited 0. `revert` of a unit that has no drop-in and sits only in `/etc` exited 0 and left the file.
- Removes: the manual daemon's dependence on which change it last took. Adds: one `match` in `unit`.
- Mark: `fault`

### F3. A daemon with `attempts: N` fails `apply` at its Nth change

- Bears on: `crates/drivers/src/supervisor.rs:179-180`, `crates/planner/src/supervisor.rs:250-253`, `DESIGN:674`
- What stands: `attempts: N` writes `StartLimitBurst=N` with `StartLimitIntervalSec=infinity`. systemd counts every start, a manual one included, until `reset-failed` or an unload (`this-computer.md` 07 [07], [08]). Each `apply` that changes the daemon runs `restart`, so the start after N applies is refused and the unit is left `failed`.
- Run (255 and 262): a unit with `StartLimitBurst=2` and `StartLimitIntervalSec=infinity` restarted three times with `daemon-reload` before each. Restarts 1 and 2 exited 0. Restart 3 exited 1 with `Result=start-limit-hit` and `ActiveState=failed`, and on 262 systemd printed `start of the service was attempted too often`. After `reset-failed`, which exited 0 on a failed unit and on an active one, three more restarts each exited 0.
- Run (255): `reset-failed` of a unit written and reloaded but never started exited 1 with `Unit ... not loaded`, since systemd loads an unreferenced unit only when something names it. So `reset-failed` belongs to `Reload` alone. `Reload` is planned only where the status is other than `Unloaded`, and decision [421] reads that status from an `ExecMain` record, which only a loaded unit holds. A `Load` meets a unit that is unloaded, and an unloaded unit holds no counter.
- Replace: `reset-failed <unit>` before the `restart` of `Reload`, the step table of F2.
- Removes: nothing. Adds: one step. A count then counts the supervisor's own restarts since the last apply, which is what Docker's `on-failure:N` counts.
- Mark: `fault`

### F4. A person's `systemctl edit` changes a running unit with no plan seeing it

- Bears on: `crates/drivers/src/supervisor.rs:52`, `:59-69`, decision [235]
- What stands: `observed` reads regular files whose names begin with the prefix (`:52`), and the `<unit>.d` folder `systemctl edit` writes is a folder. Decision [235] rests on "a loaded job differs from its file only by a person's hand, which the byte comparison sees", which fails for the way systemd's own documentation tells a person to change a unit.
- Run (262): `systemctl edit --stdin` of an enabled unit wrote `/etc/systemd/system/<unit>.d/override.conf`, and `MemoryMax` read `1000000` where the unit file said `300000000`. `NeedDaemonReload` read `no` and the unit's bytes were unchanged. `DropInPaths` listed the override beside Fedora's vendor drop-in `/usr/lib/systemd/system/service.d/10-timeout-abort.conf`. `systemctl revert <unit>` removed the override and its folder and left the unit file.
- Replace: `shown` reads `DropInPaths` beside `NeedDaemonReload`, and `observed` leaves out of `held` a unit with a drop-in under the folder of its scope, so the plan reloads it. `Reload` and `Load` start with `systemctl revert <unit>`, the F2 table.

```rust
// crates/drivers/src/supervisor.rs, `observed`
(Os::Linux, Some(unit)) => {
    let shown = succeeded(shown(scope, unit, &["NeedDaemonReload", "DropInPaths"]).await?)?.stdout;
    let shown = String::from_utf8_lossy(&shown);
    let mine = folder(os, scope, home);
    shown.lines().any(|line| line == "NeedDaemonReload=yes")
        || shown.lines().filter_map(|line| line.strip_prefix("DropInPaths=")).flat_map(str::split_whitespace).any(|path| Path::new(path).starts_with(&mine))
}
```

- Removes: nothing. Adds: one property and one step. A vendor drop-in outside the engine's folders stays, since `revert` removes vendor files only where a `/etc` copy overrides them (systemctl(1) `revert`).
- Mark: `fault`

### F5. `plan` fails on a Linux computer with no systemd, or with no user manager the engine can reach

- Bears on: `crates/drivers/src/supervisor.rs:71-80`, `crates/zirbana/src/commands/plan.rs:72`, `:137` (uncommitted), open row [160] ("`observed` needs a user bus, which no case has run without")
- What stands: `observed` runs `systemctl --user list-units` and `systemctl list-units` on every Linux host and fails on a nonzero exit. `plan` and `apply` call it for every backend, one with no daemon included. So a backend of containers alone fails `plan` in a CI container with no systemd, in a root shell, in a `sudo -i` shell, and over an SSH session without `pam_systemd`.
- Run: as root with no `XDG_RUNTIME_DIR`, `systemctl --user list-units` exited 1. systemd 255 printed `Failed to connect to bus: No medium found`. systemd 262 printed `Failed to connect to user scope bus via local transport: $DBUS_SESSION_BUS_ADDRESS and $XDG_RUNTIME_DIR not defined`. `ubuntu:24.04` holds no `systemctl` at all. The user manager of a lingering user answered at `/run/user/<uid>/systemd/private` on both. Ubuntu 24.04 holds no `/run/user/<uid>/bus`, since it ships no `dbus-user-session`, and Fedora 45 holds one. `/run/systemd/system` exists on both, and it is systemd's own test of whether it booted the host (`sd_booted(3)`).
- Replace: systemd is read only where it runs. The user manager is read only where its private socket exists, and each `systemctl --user` call carries `XDG_RUNTIME_DIR` set to `/run/user/<uid>`.

```rust
// crates/drivers/src/supervisor.rs, `observed`, Linux
let uid = rustix::process::getuid().as_raw();
let runtime = PathBuf::from(format!("/run/user/{uid}"));
let booted = fs_err::tokio::metadata("/run/systemd/system").await.is_ok();
let user = fs_err::tokio::metadata(runtime.join("systemd/private")).await.is_ok();
// list the system manager where `booted`, and the user manager where `user`, each else as no name loaded;
// `ran` sets `XDG_RUNTIME_DIR` to `runtime` on every `systemctl --user`
```

- Removes: `plan`'s failure on hosts that hold no daemon. Adds: two existence checks and one variable.
- Mark: `fault`

### F6. A removal by session label removes another engine version's objects under the same runner

- Bears on: `crates/drivers/src/docker/removal.rs:20`, decisions [242], [246], [248], [252]
- What stands: `removed` filters by `zirbana.session=<label>` alone. The label hashes the test runner's process id and start (decision [246]), and the socket is keyed by engine version (decision [242]). Two test binaries of one runner that depend on two engine versions share a label and reach two `serve` processes, for example `cargo nextest` over two crates of one workspace pinned to two releases, or a pnpm workspace with two versions under one runner. The first `serve` whose count falls to zero removes the other version's live fixtures. Decision [248] already has `attach` write `zirbana.engine` on each object.
- Replace:

```rust
let filters = Some(HashMap::from([("label".to_owned(), vec![format!("zirbana.session={label}"), format!("zirbana.engine={}", env!("CARGO_PKG_VERSION"))])]));
```

- Docker ANDs two `label` filters (`moby daemon/list.go:26-43`, `this-computer.md` 03 [20]).
- Removes: nothing. Adds: one filter value. Where `zirbana.engine` names the socket path and not the version, as decision [252] words it, the value is that path.
- Mark: `fault`

### F7. Every unit file is written at mode 0600, which systemd warns about on every reload and which protects nothing

- Bears on: `crates/drivers/src/supervisor.rs:122-126`, `:66`, decision [239]
- What stands: the driver writes every file at 0600 (`:124`). Decision [239] asks 0600 of the variables file alone. Since a root-owned unit at 0600 cannot be read without root, `observed` reads every system file through `sudo -n cat` (`:66`).
- Run (255 and 262): a unit at 0600 logged, at each `daemon-reload`, `Configuration file /etc/systemd/system/<unit> is marked world-inaccessible. This has no effect as configuration data is accessible via APIs without restrictions. Proceeding anyway.` `systemctl show -p Environment` printed the `Environment=` values of a unit and nothing of an `EnvironmentFile=`. So 0600 protects the variables file and not the unit.
- Replace: `.service` at 0644 and `.env` and `.plist` at 0600. Under user scope `observed` reads files with `fs_err::tokio::read` and keeps `sudo -n cat` for a root-owned file of mode 0600 alone.

```rust
let mode = if path.extension().is_some_and(|extension| extension == "service") { "0644" } else { "0600" };
let script = r#"mkdir -p "${1%/*}" && umask 077 && cat > "$1" && chmod "$2" "$1""#;
```

- Removes: a journal warning per unit per reload, and a `cat` process per user-scope file. Adds: one argument.
- Mark: `fault`

### F8. `start: 'boot'` under user scope on Linux enables no lingering, so it starts at login

- Bears on: `crates/drivers/src/supervisor.rs:176-188`, `DESIGN:665` (systemd cell: "lingering for `'boot'` under user scope"), the resolver's `DAEMON` table (`crates/resolver/src/lib.rs:96`)
- What stands: the resolver accepts `'boot'` under user scope on Linux, and refuses it on launchd alone. `unit` writes the same bytes for `'boot'` and `'login'`. No code runs `loginctl` (`rg -n linger crates` finds none). So a user's boot daemon on Linux starts with the user's first session, as a login daemon does.
- Replace: owner item O1 decides the fix, since enabling lingering changes every login daemon of that user.
- Mark: `fault`

### F9. `attach` fails where `serve` accepted its connection while ending idle, and does not try again

- Bears on: `crates/zirbana/src/commands/session.rs:251-253`, `:270-286`, `:295`, open row [159]
- What stands: `serve` leaves its loop at idle (`:251-253`) with its socket file in place. A connection the kernel queued before that exit is closed unanswered, and `attach` returns `SessionError::Closed` (`:295`), which fails the test process's fixture. Ryuk closes such a connection with no `ACK` so that its client tries a new reaper (`this-computer.md` 08 [13], `ryuk reaper.go:218-228`).
- Replace: `serve` unlinks its socket file before it leaves the loop, so a later `attach` meets `NotFound` and starts a new `serve`. `attach` runs its connect, start, and first answer twice, and treats a close before the answer as `absent`.

```rust
// serve, as idle ends
if counts.idle(now) {
    fs_err::remove_file(&socket)?;
    break Ok(());
}
// attach: the connect-or-start and the `hold` exchange in one closure, tried a second time on `SessionError::Closed` before an answer
```

- sccache 0.20.1 drops its listener when its shutdown `select!` resolves, so a late client is refused and starts a fresh server (`sccache@v0.20.1 src/server.rs:767-818`, `src/commands.rs:337-339`). Gradle 9.9.2 refuses a command while the daemon is `StopRequested`, and its client tries the next daemon (`DaemonStateCoordinator.java:384-400`, `DaemonClient.java:159-169`). testcontainers-go v0.45.0 logs Ryuk's unanswered connection and does not retry it (`peers-background.md`, Ryuk table). That is the gap this finding closes.
- A second `serve` that fails the lock still exits (decision [245]). A new `attach` then retries its connect for the 5 seconds that decision gives, while the old process ends.
- Removes: a failed test fixture at the minute boundary. Adds: one unlink and one retry.
- Mark: `fault`

## [02]-[REDUCTION]

### R1. Read loaded units as JSON

- Bears on: `crates/drivers/src/supervisor.rs:73-85`
- Stands: `list-units --plain --no-legend --full`, split on whitespace, with the first word under the prefix taken.
- Run (255 and 262): `systemctl list-units --all --output=json '<pattern>'` printed `[{"unit","load","active","sub","description"}]`, and `systemctl show --output=json` printed `key=value` lines, so `show` keeps its text.
- Replace: `serde_path_to_error::deserialize` into `Vec<Listed { unit: String, load: String }>` and strip `.service`. The `load` of a unit whose file is gone reads `not-found` (`this-computer.md` 07 tried [06]), which decision [431] reads today by the absence of a held file.
- Removes: the whitespace scan. Adds: one private record of two fields.
- Mark: `reduction`

### R2. Read user-scope files without a process

- Bears on: `crates/drivers/src/supervisor.rs:66`
- Stands: `ran(scope == Scope::System, &["cat", path])` spawns `cat` for every file, a user's included.
- Replace: `fs_err::tokio::read(&path)` where the path is under `home`, and `sudo -n cat` for a root file of mode 0600 alone (F7).
- Removes: one process per user file. Adds: nothing.
- Mark: `reduction`

## [03]-[DEPTH]

### D1. Readiness gates every start under systemd, not only the start at `apply`

- Bears on: `DESIGN:668` (row [04], systemd cell "else probed by the engine"), `DESIGN:680`, `crates/planner/src/supervisor.rs:266-272`, decisions [238] and [241]
- Stands: a daemon's `{ http }`, `{ tcp }`, and `{ exec }` are probed by the engine once, at apply, at the host's loopback address. On every later start, at boot or after a crash, nothing waits, so a dependent's `After=` orders it after a process merely exec'd.
- Run (255 and 262): unit A, `Type=exec`, became ready 3 s after exec, with `ExecStartPost=` looping until ready and `TimeoutStartSec=30`. Unit B had `After=A` and `Wants=A`. `systemctl start B` returned after 3.29 s on 255 and 3.22 s on 262, and on 255 B began 0.26 s after A was ready.
- Replace: the probe runs as the engine's own copy (decision [241]) from `ExecStartPost=`, and its time is `TimeoutStartSec=`.

```text
[Service]
Type=exec
ExecStart=/usr/local/bin/exporter
ExecStartPost=/home/u/.zirbana/engine/<version>/zirbana probe --http :9100/metrics
TimeoutStartSec=30
```

- `ready: 'notify'` writes `TimeoutStartSec=60` beside `Type=notify`. Today it waits systemd's 90 s (`DefaultTimeoutStartSec=`, `this-computer.md` 07 [09]), where `DESIGN:668` gives every probe 60 s by default.
- launchd keeps the engine's probe at apply, since it has no gate and no ordering (P:698-705).
- Removes: the engine's loopback probe at apply under systemd, since `systemctl restart` returns once the gate passes. Adds: a hidden `probe` command that calls the daemon probe `drivers` already holds (ledger row [35]).
- Mark: `depth`, with decision D-4

### D2. `tend` runs at low priority, as Apple's own sweep does

- Bears on: `crates/planner/src/supervisor.rs` `timer` (uncommitted, `:378-397`)
- Stands: `zirbana.tend` states no priority, which launchd reads as `Standard` (P:483-498).
- Read: `/System/Library/LaunchDaemons/com.apple.newsyslog.plist`, Apple's own periodic sweep, states `LowPriorityIO` true and `Nice` 1 beside a `StartCalendarInterval`.
- Replace: `("LowPriorityIO", Value::Bool(true))` and `("Nice", Value::Integer(1))` in the job, and `Nice=1` with `IOSchedulingClass=idle` in `zirbana.tend.service`.
- Removes: nothing. Adds: two keys and two directives.
- Mark: `depth`

### D3. A `'manual'` job's model is whole on both supervisors

- Bears on: `DESIGN:665`, F1 and F2
- With F1 and F2 a manual daemon is never loaded at login or boot on either supervisor, a person's `start` (`launchctl bootstrap` of the engine-folder path, or `systemctl start`) is its one start, and a reload keeps it manual. Today that holds under systemd until the first change of `start`, and under launchd until the first start.
- Mark: `depth`

### D4. `serve` reports its start to the `attach` that started it, where today `attach` polls blind

- Bears on: `crates/zirbana/src/commands/session.rs:270-286`, `:150-172`, decision [245]
- Stands: `attach` spawns `serve` and tries `connect` up to 100 times, 50 ms apart. A `serve` that fails, because Docker is unreachable (`:171`) or the lock is held, writes the reason to `logs/session.log`, and `attach` reports only `could not reach the session process` after 5 seconds.
- Peers: sccache 0.20.1 binds a notify socket before it spawns its server. The server writes one typed `ServerStartup` value, `Ok{addr}`, `AddrInUse`, `TimedOut`, or `Err{reason}`, and the client waits up to 10 s for it (`sccache@v0.20.1 src/commands.rs:94-137`, `src/server.rs:85-96`, `:173-199`, `:625-653`). Bazel 9.3.3 holds one end of a `socketpair` to see its server die during startup (`src/main/cpp/blaze_util_posix.cc:408-508`). Watchman v2026.11.23.00 has no such channel, and its source names the race that leaves (`watchman/main.cpp:825-831`).
- Replace: `attach` holds the read end of a pipe and passes its write end to `serve` as standard output. `serve` writes one JSON-RPC line, `{"result":"listening"}` after `bind` or an error object naming the step and its source, then closes it. `Held` reads as listening, since another `serve` answers. The 100-try loop becomes one read with a 5-second bound, then one `connect`.
- Removes: the poll loop and a failure that names no cause. Adds: one pipe and one line, typed by the `jsonrpsee-types` the binary already names (ledger row [17]).
- Mark: `depth`

## [04]-[DECISION]

- D-1, `DESIGN:665` row [01] launchd cell. Amended: "Domain and folder for boot against login, with `RunAtLoad` always. `'manual'`: the property list sits in the engine's `daemons` folder, which no domain reads at login or boot, and a start is `bootstrap` of that path, with no `enable` or `disable`." Systemd cell: "`reenable` under `WantedBy=`, with lingering for `'boot'` under user scope, and no `[Install]` section for `'manual'`, so `reenable` leaves it unlinked." Fact: F1, F2 runs.
- D-2, `DESIGN:674`. Amended: "systemd's own start limit is 5 starts in 10 seconds, so `'unlimited'` writes `StartLimitIntervalSec=0`, a count counts manual starts, and the driver runs `reset-failed` before it restarts a loaded unit, so a count holds the supervisor's restarts since the last apply." Fact: F3 run.
- D-3, `DESIGN:683`. Amended: "Continuous liveness is not offered: launchd has none, Docker restarts no unhealthy container, and systemd's `WatchdogSec=` reaches only a program that sends `WATCHDOG=1` over the notify protocol." Fact: `systemd.service(5)` `WatchdogSec=` at v262.2. The present text says no supervisor here gives one.
- D-4, `DESIGN:668` row [04] systemd cell. Amended: "`Type=notify` with `TimeoutStartSec=` of 60 seconds for `'notify'`, else `Type=exec` with the engine's own copy probing from `ExecStartPost=` and `within` as `TimeoutStartSec=`." Fact: D1 run.
- D-5, `DESIGN:752` row [05]. Amended: "On launchd `bootout`, a wait until the job leaves, then `enable` and `bootstrap` for a list in the supervisor's folder, or `bootstrap` alone for one in the engine's. On systemd `revert`, `daemon-reload`, `reenable`, `reset-failed` where the unit is loaded, then `restart`." Fact: F1 to F4 runs.
- D-6, decision [235]. Amended reason: "... and a unit with a drop-in under the engine's folders, which `systemctl edit` writes and which leaves the unit's bytes and `NeedDaemonReload` as they were, is read as holding other bytes, and its reload runs `systemctl revert` first." Fact: F4 run.
- D-7, decision [405]. Amended: "... and a manual daemon whose job a person started is reloaded under its new bytes from the engine's `daemons` folder, with no `enable`." Fact: F1.
- D-8, decision [251]. Amended per the owner's choice in O1.
- Holds, by a run: decision [236]. launchd opens `StandardOutPath` in append mode. A job's stdout and stderr on one file kept all 600 lines, and after `: > file` its next 50 lines started at offset 0 with no hole (340 bytes). So copying and truncating in place is safe on launchd as on systemd's `append:`.
- Holds, by source: decisions [242], [245], and [247]. Ryuk 0.14.0 is still Ryuk's newest release. A socket keyed by version matches Gradle's registry per version (`DaemonDir.java:34-43`). Taking a lock and then unlinking a stale socket matches sccache and watchman. sccache also probes the socket and checks its owner before unlinking it (`server.rs:98-162`), which a socket in the user's own folder does not need.
- Holds, by a run: `DESIGN:767` for systemd. A timer of `OnCalendar=*:0/15` with `Persistent=true` ran once at once on `start` when its stamp was 2 h old. It did not run at its first `enable`, when it had no stamp. `AccuracyUSec` read 1 min and `RandomizedDelayUSec` 0, on 255 and 262. launchd's catch-up is stated for sleep alone (P:376-380). A run after power-off stays manual (`launchd_keeps_a_job.rs:15-17`).

## [05]-[OWNER]

### O1. Lingering makes every user daemon on Linux a boot daemon

- Bears on: decision [251], `DESIGN:665`, F8
- Fact: `tend` on a Linux developer computer is a user timer with lingering (decision [251]). On 255, after `loginctl enable-linger`, a user unit under `WantedBy=default.target` was `active` after a restart of the host with no session open (`loginctl list-sessions`: 0, `Linger=yes`, `MainPID` set). So once `tend` is installed, every `start: 'login'` user daemon of that user starts at boot. And F8's fix for `'boot'` would do the same for the user's other daemons.
- Options:
  - (a) Drop lingering from `tend`. It then runs while the user's manager runs, and `Persistent=true` catches up at the next login. Refuse `'boot'` under user scope on Linux as on launchd: the resolver's `DAEMON` row at `crates/resolver/src/lib.rs:96` takes `&[Launchd, Systemd]`.
  - (b) Keep lingering, and state that `'login'` and `'boot'` are one under user scope on Linux.
  - (c) Make `tend` a system timer on a Linux developer computer, with `sudo` once.
- I would take (a). It keeps `'login'` meaning login, keeps `tend` free of sudo, and states the same refusal on both supervisors.

### O2. Daemon logs on Linux: the journal or a file

- Bears on: `DESIGN:719`, `DESIGN:730-731`, decision [236], SHAPE `logs: { maxSize }` (open row [148])
- Fact: `StandardOutput=append:` gives up journald's rotation, timestamps, `journalctl --user -u`, and the per-unit rate limit (`LogRateLimitIntervalSec=`, `LogRateLimitBurst=`), which does not reach a file output (`this-computer.md` 10 [31]). Copying and truncating loses lines written between the copy and the truncate. A sweep every 15 minutes lets a busy daemon pass `max` many times over. journald has no per-unit size cap, only a whole-journal one, or one per namespace for a system service.
- Options:
  - (a) Keep a file on both systems, as today
  - (b) Use the journal on Linux, with `logs.max` refused by systemd as `Unhonored`, as `memory` is refused on launchd, and `tend` rotating on a Mac alone
  - (c) Use the journal on Linux, with `LogNamespace=zirbana` and a `journald@zirbana.conf` cap for system scope, and refuse `logs.max` under user scope
- I would take (b). It removes the Linux half of rotation from `tend` and gives `zirbana logs` systemd's own reader.

### O3. A schedule for daemons

- Fact: five of seven peers state one. Homebrew has `run_type :cron` and `interval`, Nix `startAt` and `StartCalendarInterval`, pm2 `cron_restart`, Process Compose `schedule`, and supervisord `autostart` alone (`peers-fields.md` section 1, schedule row). Both supervisors carry one: launchd's `StartCalendarInterval` and systemd's timer, which the engine already writes for `tend`.
- Options: (a) none, where an in-process schedule is the worker's cron of `DESIGN` section 10; (b) `keep.start: { at: '<cron>' }` as a timer per daemon, by the writer `tend` uses.
- I would take (a) until a consumer sketch draws one.

### O4. Liveness for a program that speaks the notify protocol

- Fact: systemd's `WatchdogSec=` restarts a unit that stops sending `WATCHDOG=1` (D-3). Process Compose has `liveness_probe` and s6 has `s6-notifyoncheck`. launchd has nothing.
- Options: (a) none; (b) `ready: { notify: { watchdog: '30s' } }`, refused off systemd as `'notify'` is.
- I would take (a). D-3 fixes the text either way.

## [06]-[REFUSED]

| [INDEX] | [CONSIDERED]                                                                  | [FACT_AGAINST]                                                                                                                                                                                                                                                                                                                                                                                                                                                 |
| :-----: | :---------------------------------------------------------------------------- | :-------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | D-Bus through `zbus` 6.5.0 and `zbus_systemd` 0.26201.0 in place of `systemctl` | Both pass the repository's `deny.toml` under cargo-deny 0.21.0, adding 11 crates (`async-trait`, `endi`, `ordered-stream`, `uuid`, `winnow` 1.0.5, `zbus`, `zbus_macros`, `zbus_utils`, `zcheapstr`, `zruntime`, `zbus_systemd`). But a non-root `busctl call ... StartUnit` on the system bus answered `Access denied` (262, run), so system units still go through `sudo -n systemctl` (decision [418]). Files are still written by `sh`. A machine would need `systemd-stdio-bridge` over the SSH channel, by `Builder::socket` (`zbus-6.5.0/src/connection/builder.rs:272`). What it would replace is `unit_status`'s 15 lines |
|  [02]   | `systemctl edit --stdin --full --force` to write units                         | Missing at 255 (`unrecognized option '--stdin'`), present at 262 (run)                                                                                                                                                                                                                                                                                                                                                                                         |
|  [03]   | Varlink `io.systemd.Manager`                                                   | Present under `/run/user/<uid>/systemd/` at 262 and missing at 255 (run)                                                                                                                                                                                                                                                                                                                                                                                       |
|  [04]   | `SMAppService` and login items                                                 | `agentServiceWithPlistName` requires "a plist in the calling app's Contents/Library/LaunchAgents directory", and the class serves "helper executables that live inside of an app's main bundle" (`SMAppService.h:43`, `:103`, macOS 27.2 SDK). A command-line tool has no bundle                                                                                                                                                                              |
|  [05]   | `AssociatedBundleIdentifiers`                                                  | It names an app's bundle in the Login Items settings (P:686-690). The engine has none. Background Task Management records each list in `~/Library/LaunchAgents` as a `legacy agent` named for its executable, `Developer Name: (null)`, with `Disposition: [enabled, allowed, notified]` (`sfltool dumpbtm`, an existing agent on this Mac)                                                                                                                     |
|  [06]   | `newsyslog` for daemon logs                                                    | Its flags `B C D G J N U Z` hold no copy-and-truncate (`newsyslog.conf(5)` lines 115-149), so it archives by moving the file, and launchd never reopens a held file. Its configuration sits under `/etc` and needs root. nix-darwin writes such rows with `N` for its agents' logs (`/etc/newsyslog.d/launchd-agents.conf` on this Mac), which leaves each agent writing to the archived file                                                                                                                                          |
|  [07]   | `logrotate` `copytruncate`                                                     | A system tool configured under `/etc/logrotate.d` as root and run daily. It does what `tend` does, with less of it in reach                                                                                                                                                                                                                                                                                                                                    |
|  [08]   | Socket activation of `serve` (launchd `Sockets`, a systemd user `.socket`)     | It needs a job installed before the first `attach`, and a CI container or a host with no user manager has none (F5 run), so the detached start stays and both paths are written. launchd hands sockets over through `launch_activate_socket` (`launch.h:197`), a C call under a workspace that refuses `unsafe_code`. None of Ryuk 0.14.0, sccache 0.20.1, Bazel 9.3.3, Gradle 9.9.2, Turborepo 2.11.13, or watchman v2026.11.23.00 activates by socket. Watchman did from 2014, and removed `Sockets` in `83dab352f` (2017) after issue #358: launchd held the socket under a cached list naming a binary Homebrew had uninstalled, and clients hung. The engine's job would name one version's own copy (decision [241]) and meet the same upgrade                                                                                    |
|  [09]   | `StateDirectory=`, `LogsDirectory=`, `RuntimeDirectory=`                       | Under the user manager they sit under `~/.local/state` and `$XDG_RUNTIME_DIR`, not `~/.zirbana` (decision [205]). Under `User=` they are owned by that user, where `/var/lib/zirbana` is shared. launchd has no counterpart, so the driver's `mkdir` stays                                                                                                                                                                                                       |
|  [10]   | Sandboxing (`ProtectSystem`, `PrivateTmp`, `NoNewPrivileges`, `SystemCallFilter`) and `DynamicUser` | The engine's unit scores `9.6 UNSAFE` in `systemd-analyze security` (run), and each setting would break some arbitrary program (`PrivateTmp` hides a `/tmp` socket, `NoNewPrivileges` a setuid helper). The owner's rule takes no security gate into code, as decision [249] cites                                                                                                                                                                      |
|  [11]   | `LoadCredential=`, `systemd-creds`                                             | Decisions [239] and [385]                                                                                                                                                                                                                                                                                                                                                                                                                                      |
|  [12]   | `RandomizedDelaySec=` on `tend`                                                | One timer per host shares nothing to spread. `AccuracySec=` 1 min by default (run)                                                                                                                                                                                                                                                                                                                                                                             |
|  [13]   | `Type=notify-reload`                                                           | The engine converges by restart and never reloads (`DESIGN:757`)                                                                                                                                                                                                                                                                                                                                                                                               |
|  [14]   | `ExecCondition=`                                                               | No field states a condition                                                                                                                                                                                                                                                                                                                                                                                                                                    |
|  [15]   | `ProcessType` for a daemon                                                     | `Standard` equals unset (P:498). `Background` throttles CPU and I/O (P:491-495), which a declared daemon did not ask for. A run printed `spawn type = daemon (3)` and `jetsamproperties category = daemon` for a job with none                                                                                                                                                                                                                                  |
|  [16]   | `launchctl print` or `blame` for status                                        | "NOT API" (M:214-224). `blame` printed `speculative` for a `RunAtLoad` job (run), a word with no stable set                                                                                                                                                                                                                                                                                                                                                    |
|  [17]   | `systemd-run --user` for `serve`                                               | Linux alone, so a second path beside the Mac's                                                                                                                                                                                                                                                                                                                                                                                                                 |
|  [18]   | `KeepAlive` `Crashed`, `PathState`, `OtherJobEnabled`; `SessionCreate`          | `Crashed` restarts on a crash signal alone, narrower than `'on-failure'`, which trial [19] showed restarts after `SIGKILL` and `SIGTERM`. The other two are discouraged (P:219-255). `SessionCreate` places a job in a new audit session (P:671-674), which nothing asks                                                                                                                                                                                       |
|  [19]   | `network-online.target` by default                                             | `systemd.special(7)` at v262.2 (`man/systemd.special.xml:570-587`) ties it to units that require it. The engine cannot tell which daemon does, and `after` names daemons alone                                                                                                                                                                                                                                                                                |
|  [20]   | `MemoryHigh=` in place of `MemoryMax=`                                         | `limits.memory` is a hard limit on Docker and under systemd alike (decision [237]). A throttle in its place would make one field mean two things                                                                                                                                                                                                                                                                                                                 |

## [07]-[UNVERIFIED]

- Unverified: whether a list in `~/Library/LaunchAgents` that was enabled once loads and runs at the next login under `RunAtLoad`, the last step of F1. Settled by `launchctl enable` and `bootstrap` of a `zirbana-trial-...` agent, logout, login, `launchctl list <label>`, then `bootout`, `rm`, and `launchctl disable` to leave the database as found
- Unverified: whether Background Task Management records a job bootstrapped from a path outside `~/Library/LaunchAgents`. Settled by `sudo sfltool dumpbtm | rg -n <label>` while such a job is loaded
- Unverified: what `bootstrap` exits with for an agent a person turned off under Login Items. Settled by turning off a `zirbana-trial-...` agent in System Settings, running `launchctl bootstrap gui/$(id -u) <list>; echo $?`, and turning it back on
- Unverified: whether `reset-failed` exits 0 on a unit whose status reads `Exited` and that nothing references, which F3 places in `Reload` on the reading that such a unit stays loaded. Settled on 255 by a unit under `Restart=no` with no `[Install]` that exits 3, then `systemctl reset-failed <unit>; echo $?`
- Unverified: whether a non-interactive SSH command gets `/run/user/<uid>/systemd/private` on each of the six distributions. Settled by `ssh <host> 'ls /run/user/$(id -u)/systemd/private'` against each image with `openssh-server`
- Unverified: whether launchd's daemons, with `TCC`-protected paths in `cwd` or a log path (`~/Documents`, `~/Desktop`, `~/Downloads`), fail to start, as launchd.plist(5)'s CAVEATS state. Settled by a `zirbana-trial-...` agent with `WorkingDirectory` under `~/Documents`, read by `launchctl list <label>`, and a refusal at planning if it fails
- Unverified: whether `serve`'s 10- and 60-second waits count time the computer slept. They run on `std::time::Instant`, read from `CLOCK_UPTIME_RAW` on macOS and `CLOCK_MONOTONIC` on Linux by reading, and neither advances across suspend. Settled by holding and closing a label, running `pmset sleepnow` for 2 minutes, and reading `logs/session.log` for when the removal ran after wake
- Unverified: whether `StartCalendarInterval` catches up a run missed while the Mac was off. Settled by the manual step of `live-tests/tests/launchd_keeps_a_job.rs:15-17`
