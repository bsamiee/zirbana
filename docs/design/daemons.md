# [DAEMONS]

Daemons are programs a host's own supervisor runs directly: launchd on a Mac, systemd on Linux. The engine writes every supervisor file itself, keeps its own files in one folder per scope, and runs one timer of its own, housekeeping, that removes and renews what no command is left to.

## [01]-[ENGINE_FOLDER]

Engine files sit in `~/.zirbana` under user scope and in `/var/lib/zirbana` under system scope, on a Mac and on Linux alike. macOS holds `/var/lib` for root, and Lima's home and the session socket sit inside the folder, so one folder holds every file the engine owns but the programs a system supervisor runs, the engine's copy and each uploaded `binary`, which sit at their paths below under `/usr/local/sbin/zirbana` under system scope:

| [INDEX] | [PATH]                                          | [HOLDS]                                                            |
| :-----: | :---------------------------------------------- | :----------------------------------------------------------------- |
|  [01]   | `engine/<version>/zirbana`                      | Engine's own copy, which every own job runs                        |
|  [02]   | `daemons/<name>.env`                            | Variables of a systemd daemon, mode 0600                           |
|  [03]   | `daemons/<name>.plist`                          | Property list of a launchd daemon whose `start` is `'manual'`      |
|  [04]   | `daemons/<name>/<file>`                         | Uploaded `binary` of a daemon, mode 0755                           |
|  [05]   | `daemons/<name>.starts`, `.ready`               | Starts `supervise` counted this boot, and its ready PID, on a Mac  |
|  [06]   | `logs/<name>.log`, `.1` and on                  | Output of a job on a Mac, and its rotated copies                   |
|  [07]   | `logs/session.log`                              | Report of the session process                                      |
|  [08]   | `deadlines/<container ID or Pod UID>`, `.lock`  | Deadline file of an expiring container or Pod, and its lock        |
|  [09]   | `session/<version>.sock`, `.lock`, `.sock.lock` | Socket of the session process, its lock, and its socket's lock     |
|  [10]   | `fixture/<instance>.lock`                       | Lock under which a test run's fixture server is made               |
|  [11]   | `state/<backend>/<unit>/`                       | State of the file form, each unit locked on its `lock` file        |
|  [12]   | `pools/<pool hash>`                             | `warm` and template of a sandbox pool whose members this host runs |
|  [13]   | `lima/`, guest `zirbana`, `bin/limactl`         | Lima's home and program on a Mac                                   |
|  [14]   | `lib/install.sh`, `lib/gvisor/`                 | Docker's pinned install script and gVisor's programs for the guest |
|  [15]   | `readings/<key>`                                | Reading of a base's closure, under the key of its files and image  |
|  [16]   | `roots/<digest>`                                | Path of a definition root that app files were written from         |
|  [17]   | `snapshots/<digest>`                            | Git repository of a walked folder that is no repository            |
|  [18]   | `housekeeping.lock`                             | Lock one housekeeping run holds, written with the timer            |

`<name>` in a path of a daemon is its job's name, `zirbana.<backend>.<environment>.<name>`, so daemons of one name in 2 backends share no file.

Lima's home sets a limit on the user's home:
- Planning refuses a Mac home whose resolved path passes 55 bytes, where a command acts on the guest
- Refusal reads "home `<path>` is `<n>` bytes, past the 55 bytes Lima's guest sockets under `~/.zirbana/lima` allow"
- Command that needs no Docker and finds no guest running acts on none, so it makes none and refuses no home
- Lima 2.3 refuses a guest whose `<LIMA_HOME>/<name>/ssh.sock` with 17 spare bytes reaches the 104 bytes of a macOS socket path
- Lima reads `LIMA_HOME` through its links first, so a short link to a longer folder is refused as the longer one
- Home given as `--home` or `HOME` drops `//`, `.`, and a trailing `/`, so one folder takes one name of its timer

## [02]-[JOBS_AND_DOMAINS]

Names of jobs:
- Daemon is `zirbana.<backend>.<environment>.<name>`, as launchd label and as systemd unit name
- Own job is `zirbana.<word>`, named by one function: the timer `zirbana.housekeeping.<hash>` and the guest's agent `zirbana.lima`
- Own job belongs to no backend or environment, and its name never matches a daemon's prefix
- Listing of supervisor files is by the prefix `zirbana.<backend>.<environment>.` and never by `zirbana.` alone
- Units holding a container are listed by `container-zirbana.<backend>.<environment>.`, Podman's form over the container's name
- Held file belongs to that prefix's name and the first word after it with no dot, where that word is a `Name`
- Own jobs share the shorter prefix, a rotated log holds more than one extension, and `zirbana.<backend>.<environment>.plist` names no daemon

Folders and domains:

| [INDEX] | [HOST] | [SCOPE]  | [FOLDER]                 | [DOMAIN]                                               |
| :-----: | :----- | :------- | :----------------------- | :----------------------------------------------------- |
|  [01]   | Mac    | `user`   | `~/Library/LaunchAgents` | `gui/<uid>` for the console's owner, else `user/<uid>` |
|  [02]   | Mac    | `system` | `/Library/LaunchDaemons` | `system`                                               |
|  [03]   | Linux  | `user`   | `~/.config/systemd/user` | User manager, `WantedBy=default.target`                |
|  [04]   | Linux  | `system` | `/etc/systemd/system`    | System manager, `WantedBy=multi-user.target`           |

- User owns the console when the `MetadataExt::uid` of `/dev/console` equals `rustix::process::getuid`
- User reached over SSH has no login session for `gui/<uid>`, and Homebrew reaches the same rule through its SSH and console checks
- User-scope property list states `LimitLoadToSessionType` as `Aqua` and `Background`, so it loads in `gui/<uid>` and `user/<uid>` alike
- System-scope property list states `System`, since `bootstrap` in `system` refuses a list naming `Aqua` or `Background` with exit 5
- `launchctl bootstrap user/<uid>` refuses a list with no session type with exit 5
- Property list of a daemon whose `start` is `'manual'` sits in the engine's `daemons` folder, which no domain loads at login or boot
- `start: 'boot'` of a user-scope daemon is refused on Linux as on a Mac, and the engine turns on no lingering
- Lingering starts every user unit under `default.target` at boot with no session open, which makes each `'login'` daemon a boot daemon
- Each scope's systemd is read only where its manager runs: `/run/systemd/system` and `/run/user/<uid>/systemd/private` mark each
- Each `systemctl --user` the engine runs states `XDG_RUNTIME_DIR=/run/user/<uid>` itself, as `systemctl` reaches a user manager by that variable
- OpenSSH under PAM and `su -l` from a system service set that variable through `pam_systemd`, and `su -l` inside another session clears it
- Tailscale SSH runs a command without a terminal through `su -l`, and with SELinux enforcing through its own incubator with no PAM session
- Both launchd domains are listed by `launchctl print <domain>` with no `sudo`, each label under the prefix read from its `services` section
- `sudo` reads the status of a listed system label alone, and every read of systemd (`show`, `list-units`, `is-active`, `is-enabled`) runs with none

## [03]-[DAEMON_FILES]

Consumers state values of these fields and never name a supervisor, a unit file, or a property list, and a daemon declared with `command` alone is complete. Fields of a daemon beside `keep`, and what each becomes:

| [INDEX] | [FIELD]   | [DEFAULT]                              | [LAUNCHD]                        | [SYSTEMD]                                 |
| :-----: | :-------- | :------------------------------------- | :------------------------------- | :---------------------------------------- |
|  [01]   | `command` | Required                               | `ProgramArguments`               | `ExecStart=`                              |
|  [02]   | `binary`  | Present on its host                    | Copy in `daemons/<name>/`        | Copy in `daemons/<name>/`                 |
|  [03]   | `scope`   | `'user'` on `local`, else `'system'`   | Domain and folder                | Manager and folder                        |
|  [04]   | `env`     | `PATH` alone                           | `EnvironmentVariables`           | `EnvironmentFile=`                        |
|  [05]   | `cwd`     | Scope's engine folder                  | `WorkingDirectory`               | `WorkingDirectory=`                       |
|  [06]   | `user`    | Root under system scope, else the user | `UserName`                       | `User=`                                   |
|  [07]   | `limits`  | None                                   | Held by `supervise`              | `MemoryMax=`, `CPUQuota=`, `LimitNOFILE=` |
|  [08]   | `after`   | None                                   | Held by `supervise`              | `After=`, `Wants=`                        |
|  [09]   | `logs`    | `{ maxSize, maxFiles }`, 50 MB, 1      | Output paths, `ZirbanaLogs` keys | Refused, both streams go to the journal    |

Refusals, each naming the daemon, the field, and the supervisor or the rule:
- `user` under user scope is `Unhonored` by the supervisor
- A daemon's `logs` on Linux is `Unhonored` by systemd, since the journal sets retention for the host
- `files` above `kern.maxfilesperproc` of a Mac is refused, since `setrlimit` refuses a count past it
- `files` above the user manager's hard limit under user scope on systemd is refused, since such a unit fails at start
  - That limit is `LimitNOFILE` of `user@<uid>.service` read where the user manager runs, `infinity` stating none and any other word refused
- Cycle of `after` is refused at check
- `after` naming a daemon that a host of the waiting daemon does not run is refused at planning, naming both and that host
- Program a supervisor would refuse or read as another is refused at `command[0]` as `Refusal::Value` under `Rule::Program`
  - Names with no `/` open with none of `-`, `@`, `:`, `|`, `+`, and `!`, which systemd strips as prefixes, and are none of `.`, `..`, and `;`
  - Paths open with `/` and end in none of `/`, `/.`, and `/..`, since systemd runs no relative path
  - Neither holds a control character, a quote, `\`, `*`, `?`, or `[`, a name past 255 bytes, or more than 1023 bytes, the path limit of macOS
- `cwd` other than a path from `/` with no `..` name inside the same lengths is refused at `cwd` under `Rule::WorkingDirectory`
  - Empty `WorkingDirectory=` reads as systemd's default, and systemd fails a unit whose folder is relative or holds `..`
- `cwd` under `~/Documents`, `~/Desktop`, or `~/Downloads` is refused at `cwd` under `Rule::WorkingDirectory` on a Mac
  - Such a job starts and launchd opens its log there, and TCC refuses the daemon's reads under those folders with `EPERM`
- Unqualified program that differs from its uploaded file's base name is refused at check as `Unhonored`, naming the program and `binary`
- Unqualified program its host holds nowhere along the daemon `PATH` is refused at planning as `Refusal::Unresolved`, naming daemon, program, and host

On a Mac, launchd runs the engine's own copy in each daemon's place, as daemontools runs `supervise` beside a service, so every field of a daemon holds under launchd as under systemd:
- `ProgramArguments` is `<copy> supervise [--system] '<JSON>' -- <program> <arguments>`, a hidden command of the engine binary, as systemd's probe line is
- Its JSON holds the daemon's job name, `keep`, `limits`, and the job names of each daemon `after` names
- `supervise` sets `RLIMIT_NOFILE` soft and hard to `limits.files` by `setrlimit`, the limit `LimitNOFILE=` sets, before its program starts
- Hard limit of open files launchd gives a job is unlimited, so a job of either scope sets both
- `NumberOfFiles` of launchd's own limits is no such key, since in a system job it also sets `kern.maxfiles`
- It starts each daemon `after` names that is loaded and not running by `launchctl kickstart`, as `Wants=` starts one
- It then waits until that daemon reads ready, or its start fails or ends past its `within`, and starts its program either way, as `After=` orders a start
- It counts its starts in `daemons/<name>.starts` beside the boot's `kern.boottime`, and a count of another boot reads as none, as systemd's ends at a reboot
- Past `attempts` it exits 0, which `KeepAlive` `{ SuccessfulExit: false }` leaves stopped
- Each `Create` and `Update` of the daemon removes that count, as `reset-failed` clears systemd's
- Under a count, `'always'` writes `KeepAlive` `{ SuccessfulExit: false }`, and `supervise` exits 1 where its program exits 0, so launchd restarts it
- At launchd's `TERM` it sends `SIGCONT`, then `stop.signal`, to its program and each descendant, then `KILL` past `stop.within`, launchd's `ExitTimeOut` a second longer
- It serves `'notify'` by sd_notify's protocol, ready at `READY=1` within `within`, on a datagram socket in `NOTIFY_SOCKET`
- That socket is `<first 12 hex digits of the SHA-256 of the job name>.sock` in the user's `DARWIN_USER_TEMP_DIR`, under the 104 bytes of a socket path whatever the home
- It removes `daemons/<name>.ready` before each start of its program, and writes its own PID there once its program reads ready
- `apply`'s gate and each `after` waiter take that file as ready only where `launchctl list` reports that PID for the job, so no ended run or earlier boot reads ready
- `setrlimit`'s `RLIMIT_AS` bounds virtual size, which a macOS process takes far past its resident memory, so `limits.memory` is no `setrlimit`
- `supervise` sums the physical footprint of its program and each descendant `proc_listchildpids` lists, by `proc_pid_rusage`, each second
- It kills them past `limits.memory`, a bound sampled each second, where `MemoryMax=` bounds each allocation of a cgroup
- XNU holds no CPU quota, so `supervise` stops and continues its program and each descendant by `SIGSTOP` and `SIGCONT` to hold `limits.cpus`, `cpulimit`'s method
- Each signal goes to a process by its PID, never to the job's process group, which holds `supervise` itself
- Daemon stating none of `memory`, `cpus`, a signal, a `ready` value, or a count under `'always'`, and named by no daemon's `after`, `exec`s its program after its limits and waits
- Supervisor launchd so watches that program itself, and no probe or ready file serves it
- Any other daemon keeps `supervise` as its program's parent, and launchd ends the process group at the job's end
- Engine upgrades rewrite each Mac daemon's list, since it names the copy of its version, so each such daemon reloads once
- On Linux systemd holds every field itself, so no unit runs `supervise`

Each daemon's `command` decodes into one typed program and its arguments, the schema keeping a list of strings. The program's form decides the uploaded name it must match, the lookup along `PATH`, and the path from `/` the plan writes. A program enters only through that rule, since no crate but `document` builds either form, and every other crate matches it.

Programs and their path:
- Every daemon states `PATH` as `/usr/bin:/bin:/usr/sbin:/sbin` on a Mac and `/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin` on Linux
- Each is its supervisor's own search path, and the engine assumes no package manager of a consumer
- `supervisor` reads, on the daemon's host at planning, the first folder along that `PATH` holding an executable file of an unqualified program
- Plan writes the program as that path
- Uploaded `binary` keeps its file's base name, and its program is written as `daemons/<name>/<file>` of its scope's engine folder
- `binary: file(...)` is copied there at mode 0755, since a unit cannot point into a project's packages, and a removal takes `daemons/<name>`
- With SELinux enforcing, as on Fedora and AlmaLinux, systemd refused a system unit that program under `/var/lib`, labelled `var_lib_t`, at step `EXEC` with `Permission denied`
- System scope's copies sit under `/usr/local/sbin/zirbana`, since a folder made there takes `bin_t` from its parent, the type `init_t` runs, and `/usr/local` stays writable where `/usr` is read-only
- Uploaded copy whose SHA-256 differs from its source is stale, and a stale copy reloads its daemon

Variables and defaults:
- Daemon's variables reach it in a file of mode 0600: its property list on launchd, and `daemons/<name>.env` on systemd
- Unit holds no variable and is written at 0644, and systemd's `LoadCredential=` is not used, since launchd has no credential store
- Rule of no group or world write in launchctl permits mode 0600
- `env` is text alone, and a daemon holds no secret of this product: a program that needs a token reads its own
- Stated `PATH` replaces the default
- `env`, `cwd`, and `user` stay absent through resolution, and the file writers set default `PATH`, the scope's engine folder, and no user key
- Each supervisor reads no user key as root under system scope and as the session's user under user scope

Property lists are written by `plist` from a typed job record through `serde`, in its XML form:
- Record's fields are declared in byte order of their keys, and its maps are `BTreeMap`s, so every dictionary sits in byte order of its keys
- `plist`'s own declaration, doctype, tab indents, and escapes stand, and the engine adds no byte rule of its own
- Drift compares a held list's bytes with the engine's own render, so no other writer's byte form is matched
- Every list the engine writes states `RunAtLoad` true, a daemon's, the guest's agent's, and the housekeeping timer's

Units write values in the forms systemd reads:
- Times as whole seconds, sizes as bytes, and a signal as `SIG` and its name, since systemd reads a bare number as seconds and `M` as 1024²
- Each daemon of `after` as `After=` and `Wants=` of `<name>.service`, since systemd drops a dependency with no suffix
- Unit whose `ready` is not `'notify'` is `Type=exec`, which fails `systemctl start` when the binary cannot run
- `limits.cpus` writes `CPUQuota=` at 100% per processor
- Soft limit above its hard one fails, so `LimitNOFILE=` and `supervise`'s `setrlimit` give both one value

Text in a unit is quoted by where systemd reads it:

| [INDEX] | [TEXT]                                                 | [WRITTEN_AS]                          |
| :-----: | :----------------------------------------------------- | :------------------------------------ |
|  [01]   | `ExecStart=` word or variable value outside a safe set | Double quotes, `\` and `"` escaped    |
|  [02]   | Line break or carriage return in a program or argument | `\n` and `\r`                         |
|  [03]   | Line break or carriage return in a variable value      | Raw inside its double quotes          |
|  [04]   | Empty argument, empty value                            | `""`, and a bare empty value          |
|  [05]   | Program or argument                                    | `%` as `%%`, and `$` as written       |
|  [06]   | Path or user directive                                 | `%` doubled, and a line break refused |

- Safe set is `A-Z a-z 0-9 _ . / : @ + , = -`
- Line breaks and carriage returns end a unit's line in systemd, which keeps both raw inside a double-quoted value
- Each `ExecStart=` opens with `:`, systemd's own switch against variable substitution, so a `$` reaches the program as written, as under launchd
- `%` in a command line still expands under systemd, and systemd reads the `:` ahead of a quoted program
- Specifiers in a path directive and a user directive expand under systemd

## [04]-[CHANGES]

Each daemon is a resource of `supervisor`, kind `daemon`, its address name the daemon's name. `supervisor` reads the files of both scopes' folders and each job's status into one observed record per address, so a change of scope is one address. Daemons hold no hash of their spec: the engine renders each wanted file, compares its bytes with disk, and reads presence by status:
- Loaded job differs from its file only by a person's hand, which the byte comparison sees, and `launchctl list` prints no environment
- Unit whose `NeedDaemonReload` is set reads as holding other bytes, since systemd sets it by a file's stat
- Unit a drop-in under its scope's supervisor folder changes, as `systemctl edit` writes, reads as holding other bytes
- Reload runs `systemctl revert` first, which removes such a drop-in
- Daemon whose uploaded copy is stale reads as holding none of its files

Status of a job:
- On launchd: `launchctl list <label>`, where exit 113 is not loaded, `"PID" = n;` running, and `"LastExitStatus" = n;` a raw wait status
- Wait status `n` holds exit code `n >> 8` and signal `n & 0x7f`, and `print` is no stable interface where `list` prints a stable dictionary
- On systemd: one `systemctl show` of `MainPID`, `ExecMainCode`, `ExecMainStatus`, `NeedDaemonReload`, and `DropInPaths`
- Main process is running, code 1 an exit of `ExecMainStatus`, codes 2 and 3 a signal of it, and code 0 with no process not loaded
- Unreferenced units that exited 0 are collected by systemd into the state of one never started
- `LoadState`, `ActiveState`, `SubState`, and `Result` decide nothing those properties do not
- Any other exit, code, or output with neither key fails the reading, naming the supervisor, the label, the exit, and the output

Diff of each daemon, in the one action set:

| [INDEX] | [ACTION] | [CAUSE]              | [WHEN]                                                               |
| :-----: | :------- | :------------------- | :------------------------------------------------------------------- |
|  [01]   | `Create` | `Absent`             | Unloaded with no file, and its `start` is not `'manual'`             |
|  [02]   | `Update` | `Changed`, `Drifted` | Loaded, with a file of other bytes or none                           |
|  [03]   | `Update` | `Changed`, `Drifted` | Unloaded, its `start` `'manual'`, with a file of other bytes or none |
|  [04]   | `Delete` | `Unwanted`           | Held file or loaded job no wanted daemon of that scope has           |

- Daemons loaded with their files, or `'manual'` and unloaded with their files, are unchanged and yield no operation
- Held file of a wanted daemon's name at a path its wanted files lack, as after a change of scope, is a `Delete` in that scope before its change
- Change then plans from an unloaded job
- Loaded name under the prefix that no wanted daemon has and no held file holds is a `Delete` in the scope listing it
- `launchctl print <domain>` and `systemctl list-units --all --output=json` list a job whose file is gone, which a listing of files never sees
- Delete on systemd takes the link `enable` made, since `disable` of a unit whose file is gone exits 1 and leaves the link
- Each daemon's operation waits on the operations of the daemons its `after` names, by order edges
- Failed operation blocks its dependents alone, every independent operation runs, and every failure is reported together
- `Create` and `Update` remove `daemons/<name>` before they place an upload, so a daemon moved to a present program keeps no copy

Apply of each action on launchd:
- `Update` of a loaded job and `Delete` run `bootout` again while it exits 0 or 36, each wait as long as the runs before it took
- Exits 3 and 113 mean gone, and the engine sets no stop bound of its own, as launchd's `ExitTimeOut` ends the job as systemd's `TimeoutStopSec=` ends a `stop`
- Job leaves its domain only after `bootout` returns, and launchd kills a job the `ExitTimeOut` of its list after asking it to stop
- `Create` and `Update` then write the files and run `bootstrap` of the list's path in its domain, a `'manual'` list written alone
- `enable` runs first only for a list in the supervisor's folder whose label `launchctl print-disabled` holds as disabled
- `enable` writes an override entry no command removes, and a fresh label's load leaves none
- Agent a person turns off under Login Items leaves its domain at once with no `print-disabled` entry, so its plan reads it unloaded
- `Create` of such an agent runs `bootstrap`, which exits 0 and starts it while Background Task Management still holds it `disallowed`
- `Delete` deletes its files, `daemons/<name>`, and its `.starts` and `.ready` first and runs `bootout` by label last, since launchd holds a loaded job in memory
- Job that boots out its own label is ended by `SIGTERM` before `launchctl bootout` returns, so a later deletion would never run

Apply of each action on systemd:

| [INDEX] | [ACTION]                     | [COMMANDS]                                                                 |
| :-----: | :--------------------------- | :------------------------------------------------------------------------- |
|  [01]   | `Create`                     | `revert`, `daemon-reload`, `reenable`, `restart`                           |
|  [02]   | `Update` of a loaded unit    | `reset-failed` if listed, `revert`, `daemon-reload`, `reenable`, `restart` |
|  [03]   | `Update` of a `'manual'` one | `revert`, `daemon-reload`, `reenable`, where its manager runs              |
|  [04]   | `Delete`                     | `stop`, files and link deleted, `daemon-reload`, `reset-failed` if listed  |

- `stop` exiting 5 reads as a unit not loaded
- `reset-failed` runs on a unit `list-units --all` shows, since systemd 257 collects a unit that exits 0 at once and `reset-failed` of a collected unit exits 1
- `reset-failed` ahead of an update's `restart` also clears the count `StartLimitBurst=` holds, so a restart the engine makes spends none of `attempts`
- `reenable` links a unit under `WantedBy=`, and a `'manual'` unit has no `[Install]` section, so it stays unlinked
- Every file is written to a staged file in its own folder at its mode and renamed into place, through `sudo` under system scope unless run as root

## [05]-[LOGS]

- On a Mac a job's standard output and error both go to `logs/<name>.log` of its scope's engine folder, `<name>` being the job's name
- Linux units set both `StandardOutput=journal` and `StandardError=journal` so the host's journal keeps both streams even where the manager defaults differ
- Read a user job with `journalctl --user -u <name>.service` and a system job with `journalctl -u <name>.service`
- Housekeeping truncates a Mac log in place once it exceeds `maxSize`, 50 MB by default. The default `maxFiles` of 1 keeps only that file
- For a larger count, housekeeping moves existing numbered copies up one in descending order and copies the live file to `.1` before truncating it. A write between the copy and truncation can be lost
- launchd opens the file before exec with `O_APPEND`. A rename leaves the daemon writing to the old file, and inherited output has no common reopen signal
- A reduction in `maxFiles` removes copies numbered `maxFiles` and above even when the live file fits
- On both systems `logs/session.log` uses the default limits and stays in place
- Document holding `logs: { max }` is refused as an unknown field

Each log limit of a Mac daemon is written into its own property list and read there alone:
- Property list holds the integer keys `ZirbanaLogsMaxSize` and `ZirbanaLogsMaxFiles` in its root dictionary, and launchd loads and runs a list holding an unknown key
- Only a positive integer at the root sets a limit. Without a size the file stays untouched, and without a count the default applies
- Changed limit is drift that `apply` rewrites, since the file is compared byte for byte
- Housekeeping reads no definition and reads those files already, as logrotate and newsyslog read a limit from a file installed beside the job

## [06]-[HOUSEKEEPING]

`zirbana housekeeping` is the periodic cleanup of a host, the work the kubelet calls its housekeeping, run by a native timer as `git maintenance` runs `git maintenance run` from a launchd job or a systemd timer: a daemon has no schedule field, and a native timer catches up a missed run. It is why no resident agent is needed for expiry or for what a crashed session leaves. Each run is a set of tasks over the engine folder, the supervisor's files, and Docker.

Where it runs:
- User agent on a Mac and a user timer on a Linux developer computer, installed by `apply` of `local` and by `up`
- System timer in the baseline of each machine, running `housekeeping --system` over `/var/lib/zirbana` and the system's supervisor folders
- On a cluster's node it also reads, renews, and deletes the expiring Pods bound to that node through the Kubernetes API
- It calls as that node's kubelet, which the node authorizer and `NodeRestriction` let list and delete Pods bound to that node, so no node holds another credential
- Renewed deadlines sit in the node's `deadlines/` files, so no Pod is patched
- System timer on a developer computer too, installed by `apply` of `local` where a daemon is of system scope or a systemd unit holds a container
- User-only apply so needs no `sudo`
- User timer runs `housekeeping --home <home>` over that home's engine folder, and only while its user's manager runs
- `Persistent=true` catches up a run missed while a computer was off, and on launchd `RunAtLoad` runs one at each load, at boot or login
- Calendar run missed while the Mac slept starts at its wake under launchd
- `session serve` installs neither the copy nor the timer
- Machines with a public address or an exit node hold a second system timer, `OnUnitActiveSec=10s`, running housekeeping's edge and egress checks alone

Its files:

| [INDEX] | [HOST] | [FILES]                          | [SCHEDULE]                                    | [PRIORITY]                         |
| :-----: | :----- | :------------------------------- | :-------------------------------------------- | :--------------------------------- |
|  [01]   | Mac    | `<name>.plist`                   | `StartCalendarInterval` minutes 0, 15, 30, 45 | `LowPriorityIO`, `Nice` 1          |
|  [02]   | Linux  | `<name>.timer`, `<name>.service` | `OnCalendar=*:0/15`, `Persistent=true`        | `Nice=1`, `IOSchedulingClass=idle` |

- `<name>` is `zirbana.housekeeping.` and the first twelve hex digits of the SHA-256 of the engine folder's path
- Engine folders of one user each hold a timer of their own, where one label per user would make each reload the other's
- Its program is `/bin/sh -c` of a fixed line that runs the engine's own copy, `engine/<version>/zirbana housekeeping`, where `housekeeping.lock` of the engine folder exists
- Its service is `Type=oneshot` with no `[Install]`
- Install writes `housekeeping.lock` with the timer, and every run opens it and leaves it, so the file stands for the engine folder
- The engine creates the job's `logs` folder on a Mac. Neither supervisor makes `housekeeping.lock`
- Where that lock is gone, as once a person deletes the engine folder, the line deletes the timer's files and the copy first and unloads its job last
- Engine folder a person deletes then leaves no job, no file in the supervisor's folder, no copy, and no folder, with no command run, under each scope
- System scope's copy outside the engine folder so goes with it, where a test of the copy alone would keep the timer running
- Words after the line are the paths and names the engine writes, passed as the shell's positional parameters, so no path is quoted for a shell
- On launchd they are the label, the list, the log, the `logs` folder, the engine folder, the lock, and the copy
- On systemd they are the timer unit, `--user` or `--system`, the timer, the service, its `timers.target.wants` link, the lock, and the copy
- On launchd the line deletes the list, the log, and the copy, runs `rmdir` of each folder they leave, and ends with `launchctl remove <label>`
- `rmdir` removes each folder only where empty, so a system copy's folder that a daemon's upload still holds stays
- `launchctl remove` acts on the domain its caller runs in, `gui/<uid>`, `user/<uid>`, or `system` as root, so the line names no domain
- On systemd the line deletes both files, the link, and the copy with each folder of its path left empty, then stops the timer and runs `daemon-reload`
- Line stopped midway on systemd leaves the timer running, and its next start finishes the removal
- No supervisor key removes a job's own file: `PathState`, `WatchPaths`, and `QueueDirectories` start a job, and `ConditionPathExists=` and `ExecCondition=` skip a start while the timer stays enabled and its files stay
- On a Mac its output goes to `logs/<name>.log` through both output keys, and its list states the default log limit, so a run rotates its own log
- Runs every 15 minutes keep a one-hour lifetime from running for 2 hours, as an hourly run would let it
- Apple's own periodic job `com.apple.newsyslog` states `LowPriorityIO` and `Nice` beside its `StartCalendarInterval`

Resources and their install by `apply` of `local`, by `up`, and by a machine's baseline:
- Engine copy is a resource of kind `file` and the timer one of kind `timer`, both of `supervisor`, in the unit of their host
- Timer's operation waits on the copy's by an order edge, so the copy is written before the timer that runs it
- Copy is `Create` or `Update` where its bytes differ from the running engine's, written by rename at mode 0755, so a run reads the old bytes or the new
- Timer is `Create` where unloaded, and `Update` where loaded with a file of other bytes or none, as a daemon is
- Where no supervisor of its scope runs, as on a Linux computer with no user manager, its files are written and nothing is loaded
- Where no supervisor of the user's scope runs, `apply`, `up`, and `exec` run housekeeping over the user's engine folder before they act
- `plan` and `emit` write their app files and their `roots/` entry alone, so neither runs housekeeping
- `session serve` answers its start within its caller's bound, and `session attach` runs once per test process, so neither runs housekeeping
- Command's run logs each of its failures and the command acts, since it stands in for a timer whose failure stops no command

On systemd `supervisor` applies a timer's `Create` by `daemon-reload` and `enable --now` of the timer, its `Update` by `daemon-reload` and `restart` of the timer, and its `Delete` by `disable --now` of the timer. It never enables or restarts the `.service` a timer starts, since `systemctl enable` of a unit with no `[Install]` exits 0 with a notice, so steps on the service run one housekeeping run and leave the timer inactive.

Each run takes `housekeeping.lock` of the engine folder by `File::try_lock`, and a run that finds it held logs it and exits 0, so no log is rotated by runs at once.

Each run trims the engine folder first, whatever Docker answers:
- It removes each `engine/<version>` of its scope's copy folder, the engine folder or `/usr/local/sbin/zirbana`, whose copy no file under `zirbana.` in the supervisor folder or the `daemons` folder names
- List names a copy by any word of its `ProgramArguments`, and a unit by any word of its `ExecStart=` or `ExecStartPost=`
- Entries of `engine` whose name starts with `.` are no copies, so a staging folder there stays
- It rotates each Mac daemon's `logs/<name>.log` past the limit its property list holds
- It removes `logs/<name>.log` and its copies once no property list or service of that scope owns the name. On Linux an older process can hold the file open until it exits, even after systemd reloads the unit
- It removes each `roots/` entry whose path no longer exists
- Entry of `roots/` whose name starts with `.` is a staging file, removed once last modified before the previous run
- It removes each `snapshots/` repository whose `core.worktree` folder no longer exists
- It removes each `readings/` entry last served over 30 days before, since each serve sets its modification time and a removed one is read again
- Entry with no `config` or no `core.worktree` is a staging folder, removed once last modified before the previous run, so a snapshot being made stays
- Delete of a daemon deletes only supervisor files and no peer removes a log, so housekeeping is the one reader of both
- Computer whose Docker does not run still has its logs rotated and its old copies removed
- Socket that is absent or refuses a connect is a Docker that does not run, logged and no failure, and its objects wait for a later run
- Socket that exists and cannot be used fails `zirbana housekeeping` after the trim, while a command's run before it acts logs it and trims alone
- That command then reports its refusal or installs Docker, and its next run reads Docker again

It then reads Docker at the engine's endpoint:
- It reads every container labelled `zirbana.lifetime=expiring` and its own folder's `zirbana.folder`, whatever its backend
- It renews each that renews by activity from the connections it accepted, and deletes each past its deadline, cause `Expired`
- Each renewal and deletion runs under the container's lock file, its deadline read again there
- Container labelled `zirbana.end=pause` past its deadline is paused in place of its deletion, an `Update` with cause `Expired`
- Expired container a systemd unit holds loses its unit first, so no start of the unit finds it gone
- Container's deadline is its file in `deadlines/` where one is held, else its label, and a container with neither is past
- Expired container of a backend's project leaves its file as `{ "expired": <RFC 3339> }` for that backend's next apply
- It removes each volume labelled `zirbana.lifetime` of `ephemeral` or `expiring` that no container mounts and was made before the previous run, with the folder it binds
- It makes and pauses members of each pool its `pools/` files hold, up to each file's `warm`
- It takes `session/<version>.sock.lock`, then `session/<version>.lock`, of each engine version, each by `File::try_lock`
- Holding both, it removes each object labelled `zirbana.session` and its own folder's `zirbana.folder` whose `zirbana.engine` is that version, then releases both
- Lock held by another process marks a live or starting session, whose objects stay, and that order is the order a session's start takes them
- Object of another folder's `zirbana.folder` stays, so a system run and another user's run on one Docker read no lock but their own
- Session process holds its socket's lock from start to bind and from idle to exit, its own lock between, so one starting or ending is live
- Object labelled `zirbana.session` with no `zirbana.engine` or `zirbana.folder` is kept, since the engine writes each of them on every session object
- Object's `zirbana.engine` names the one socket that owns it, `session/<version>.sock`, so no label of a creator process is needed
- It removes each container labelled `zirbana.project=helper` made before the previous run that Docker lists created, exited, or dead
- Helper's own command ends it: a probe's sleep with its gate, a connection count's `nft` with its listing, a closure reading's tool with its reading
- Running helper so stays
- Containers go by force with their anonymous volumes, then networks, then volumes
- Failed renewal ends no run: every container is still judged and removed, and each renewal's failure joins the report
- Deadline file that does not decode is reported, and its container falls back to its label
- Every failure is reported in order (the trim, the Docker half, an unusable socket), and the run exits with the first one's status

After its removals a run removes each file of `deadlines/` whose container ID no expiring container it keeps holds, with its lock file:
- File of a container this run removes goes in the same run, an expiry file of a backend's container aside, which its apply deletes
- File earlier than its container's label stays in force, since a replacement writes the deadline then in force as its label
- Files are named by their container's ID, so a later container of the same name never takes an old deadline
