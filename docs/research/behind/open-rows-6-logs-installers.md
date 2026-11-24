# Peers: log limits, unit keys, installers, flags

Read 2026-11-24. Every citation is `owner/repo@<short sha>:path:line` at the release named below, or a man page on this Mac (macOS 27.2.1, build 26B131).

## 0. Sources read

| [PROJECT] | [RELEASE] | [COMMIT] | [DATE] |
| :-- | :-- | :-- | :-- |
| Homebrew/brew | 7.0.16 | 7ef183d10e | 2026-11-23 |
| Homebrew/homebrew-core | default branch | ecd57bdcde (colima.rb last changed a74b84ee89, 2026-09-12) | 2026-11-24 |
| abiosoft/colima | v0.10.3 | 00f6c297e9 | 2026-06-04 |
| basecamp/kamal | v2.12.0 | bdefb8945a | 2026-06-18 |
| moby/moby | docker-v29.10.1 | 54cd494d0b | 2026-11-24 |
| keymetrics/pm2-logrotate | 3.0.1 (npm, published 2026-11-04; GitHub's last release is 3.0.0 at 15f30dc0de) | d7df97415e | 2026-11-04 |
| Unitech/pm2 | v7.1.2 | 7a7fb4e22e | 2026-11-03 |
| keymetrics/pmx | master | 94acbdd2f3 | 2025-09-01 |
| systemd/systemd | v262.2 | 63511d7283 | 2026-11-04 (released 2026-11-05) |
| logrotate/logrotate | 3.22.0 (newest release; master 4a54194cd9 of 2026-11-10 is unreleased) | 41efb71b76 | 2024-06-01 |
| Debian logrotate packaging | 3.22.0-1 | salsa.debian.org/debian/logrotate master | read 2026-11-24 |
| rust-lang/rustup | 1.29.3 | edbc831cec | 2026-11-02 |
| jdx/mise | v2026.11.14 | 383f858914 | 2026-11-24 |
| astral-sh/uv | 0.13.10 | e3e7c1eacb | 2026-11-24 |
| axodotdev/axoupdater | v0.10.3 | 752f746fb7 | 2026-10-21 |
| axodotdev/cargo-dist | v0.32.0 (uv's pinned `cargo-dist-version`) | 6886366640 | 2026-05-22 |
| apple-oss-distributions/launchd | launchd-842.92.1 (last open source launchd) | 49a9c79b29 | 2021-10-06 |
| hashicorp/terraform | v1.17.2 | ae094fc0ee | 2026-11-11 |
| pulumi/pulumi | v3.277.0 | a95f099fa0 | 2026-11-18 |
| docker/compose | v5.8.0 | aee88dcde5 | 2026-11-17 |

## 1. Where a file-log size limit lives and who reads it

### 1.1 Homebrew `brew services`

| [FACT] | [SOURCE] |
| :-- | :-- |
| `service do` has `log_path` (stdout) and `error_log_path` (stderr); each takes a path and nothing else | Homebrew/brew@7ef183d10e:Library/Homebrew/service.rb:214-235 |
| The plist gets `StandardOutPath` / `StandardErrorPath` set to the expanded paths | Homebrew/brew@7ef183d10e:Library/Homebrew/service.rb:628-629 |
| The systemd unit gets `StandardOutput=append:<path>` / `StandardError=append:<path>` | Homebrew/brew@7ef183d10e:Library/Homebrew/service.rb:704-705 |
| Parent directories of both log paths are created before load (`path_dirs` then `mkpath`) | Homebrew/brew@7ef183d10e:Library/Homebrew/service.rb:578-589; Library/Homebrew/services/cli.rb:500,516 |
| No rotation, truncation, newsyslog, or size key exists in `service.rb`, `services/cli.rb`, `services/formula_wrapper.rb`, `services/system.rb`, `services/system/systemctl.rb`, `cmd/services.rb` (`rg -c -i 'rotat|truncat|newsyslog|max_?size'` returns zero for each); code search of the repo for `logrotate` returns nothing | same files at 7ef183d10e |
| Label is `sh.brew.<formula>` (canonical), `homebrew.mxcl.<formula>` (legacy, still matched) | Homebrew/brew@7ef183d10e:Library/Homebrew/service.rb:91-98 |
| Per-user files are written to `~/Library/LaunchAgents` or `~/.config/systemd/user`; with sudo to `/Library/LaunchDaemons` or `/usr/lib/systemd/system` | Homebrew/brew@7ef183d10e:Library/Homebrew/services/system.rb:66-87 |
| A side file `$HOMEBREW_USER_CONFIG_HOME/services/<formula>.env` (default `~/.homebrew/services/<formula>.env`) is read when the plist/unit is generated and merged into its environment; "Changes take effect on the next `brew services restart`" | Homebrew/brew@7ef183d10e:Library/Homebrew/cmd/services.rb:26-30; Library/Homebrew/service.rb:483-500 |

Pattern: no limit and no rotator; the log path is baked into the plist/unit at generation, and the only per-service user setting is a side `.env` file read at generation time.

macOS's own rotator, for comparison: `newsyslog` reads `/etc/newsyslog.conf` and `/etc/newsyslog.d/*.conf` (newsyslog(8) lines 36-38, 119 on this Mac); each line has a `count` and a `size` in kilobytes (newsyslog.conf(5) lines 37-43); it rotates by signalling the writer (SIGHUP by default, newsyslog.conf(5) lines 159-169) and has no copy-truncate mode. `/System/Library/LaunchDaemons/com.apple.newsyslog.plist` runs `/usr/sbin/newsyslog` with `StartCalendarInterval {Minute = 30}` (read with `plutil -p`). Pattern: limit read from a root-owned drop-in file per log.

### 1.2 Kamal

| [FACT] | [SOURCE] |
| :-- | :-- |
| With no `logging:` driver or options, Kamal passes `--log-opt max-size=10m` to `docker run` | basecamp/kamal@bdefb8945a:lib/kamal/configuration/logging.rb:25-31 |
| With `logging.driver` or `logging.options`, it passes `--log-driver <driver>` and one `--log-opt k=v` per option, and drops the 10m default | basecamp/kamal@bdefb8945a:lib/kamal/configuration/logging.rb:26-28 |
| `logging:` sits at the root of `config/deploy.yml` or under a role (`servers/<role>/logging`); documented example `driver: json-file`, `options: max-size: 100m` | basecamp/kamal@bdefb8945a:lib/kamal/configuration/docs/logging.yml:9-21 |
| Root logging is read once; a role deep-merges its own over it | basecamp/kamal@bdefb8945a:lib/kamal/configuration.rb:73,228-229; lib/kamal/configuration/role.rb:23-25,66-67 |
| App containers get `role.logging_args`; accessories get the root `config.logging_args` | basecamp/kamal@bdefb8945a:lib/kamal/commands/app.rb:28; lib/kamal/commands/accessory.rb:21 |
| Docker's json-file driver reads `max-size` (default unlimited, `capval = -1`) and `max-file` (default 1) from the container's own log config | moby/moby@54cd494d0b:daemon/logger/jsonfilelog/jsonfilelog.go:39-58 |
| dockerd itself rotates when `size >= capacity`, by renaming `name` to `name.1`… and reopening; it owns the descriptor | moby/moby@54cd494d0b:daemon/logger/loggerutils/logfile.go:167-168,196-232,270-289 |

Pattern: the limit is stored with each container's run configuration, and the process that owns the descriptor (dockerd) reads it and rotates by rename. No sweep exists.

### 1.3 PM2 and pm2-logrotate

| [FACT] | [SOURCE] |
| :-- | :-- |
| Install is `pm2 install pm2-logrotate` (a PM2 module, a long-running PM2 process) | keymetrics/pm2-logrotate@d7df97415e:README.md:8-10 |
| Defaults in `package.json` `config`: `max_size "10M"`, `retain "30"`, `compress false`, `dateFormat "YYYY-MM-DD_HH-mm-ss"`, `workerInterval "30"` (seconds), `rotateInterval "0 0 * * *"`, `rotateModule true` | keymetrics/pm2-logrotate@d7df97415e:package.json:33-40 |
| On `pm2 install`, PM2 copies each `config` key into the module config with `setSyncIfNotExist("<module>:<key>")`, so user values survive reinstalls | Unitech/pm2@7a7fb4e22e:lib/API/Modules/NPM.js:238-244 |
| The module config file is `$PM2_HOME/module_conf.json`; `pm2 set <module>:<key> <value>` reads, edits, and rewrites it | Unitech/pm2@7a7fb4e22e:paths.js:43; lib/Configuration.js:35-70 |
| When PM2 starts a module it reads `module_conf.json` and passes the module's section as JSON in an environment variable named after the module | Unitech/pm2@7a7fb4e22e:lib/API/Modules/NPM.js:326-341 |
| The module reads that variable through `pmx.initModule()` (`JSON.parse(process.env[conf.module_name])`) | keymetrics/pmx@94acbdd2f3:lib/configuration.js:96-102; keymetrics/pm2-logrotate@d7df97415e:app.js:10 |
| Limits are global to the module: one `SIZE_LIMIT`, one `RETAIN`, one `WORKER_INTERVAL` for every app | keymetrics/pm2-logrotate@d7df97415e:app.js:46-54 |
| Every `workerInterval` it calls `pm2.list()` and reads each app's `pm_out_log_path` / `pm_err_log_path` / `pm_log_path` from the PM2 daemon | keymetrics/pm2-logrotate@d7df97415e:app.js:199-217 |
| It rotates when `size > 0 && size >= SIZE_LIMIT` | keymetrics/pm2-logrotate@d7df97415e:app.js:170 |
| Rotation is copy then truncate: stream `file` to `<base>__<time><ext>` (optionally gzip), then `fs.truncate(file)`; a `ROTATING[file]` guard prevents two copies at once (added in 3.0.1) | keymetrics/pm2-logrotate@d7df97415e:app.js:124-148 |
| Retention deletes archives past `retain`, matched by `<base>__` prefix and extension | keymetrics/pm2-logrotate@d7df97415e:app.js:72-91 |
| It sends no signal and calls no `reloadLogs`; PM2 opens its log streams with `flags: 'a'` (O_APPEND), so writes after truncation land at offset 0 | keymetrics/pm2-logrotate@d7df97415e:app.js (no `reloadLogs`/`sendSignal`); Unitech/pm2@7a7fb4e22e:lib/Utility.js:203 |

Pattern: the limit is read from a module config file (`module_conf.json`) that `pm2 set` writes, handed to a resident rotator through its environment; log paths come from the supervisor's process list, not from any app definition.

### 1.4 systemd `LogsDirectory=` and logrotate

| [FACT] | [SOURCE] |
| :-- | :-- |
| `LogsDirectory=` creates the named directories (with parents) when the unit starts, below `/var/log/` for system units and `$XDG_STATE_HOME/log/` for user units, and sets `$LOGS_DIRECTORY` | systemd/systemd@63511d7283:man/systemd.exec.xml:1568-1572,1612-1615 |
| They are not removed when the unit stops | systemd/systemd@63511d7283:man/systemd.exec.xml:1628-1632 |
| The innermost directory is owned by `User=`/`Group=`, recursively re-chowned if the owner differs; mode from `LogsDirectoryMode=`, default `0755` | systemd/systemd@63511d7283:man/systemd.exec.xml:1634-1643,1722-1728 |
| With `DynamicUser=` the directory lives under `/var/log/private` behind a symlink | systemd/systemd@63511d7283:man/systemd.exec.xml:1649-1657 |
| `LogsDirectoryQuota=` (since v258) sets a project-quota hard limit on the directory, default `off`, and needs `prjquota` on the filesystem; it is a ceiling, not rotation | systemd/systemd@63511d7283:man/systemd.exec.xml:1738-1756 |
| `systemd.exec(5)` mentions no rotation of these directories (`rg -i rotat` over the page returns nothing) | systemd/systemd@63511d7283:man/systemd.exec.xml |
| `StandardOutput=append:path` opens the file in append mode; `file:`/`append:`/`truncate:` paths are opened by the service manager before the executable is invoked | systemd/systemd@63511d7283:man/systemd.exec.xml:3508-3509,3527-3532 |
| logrotate `size N[k|M|G]`: rotate only when bigger than N, regardless of time | logrotate/logrotate@41efb71b76:logrotate.8.in:296-303 |
| `minsize N`: bigger than N and the time interval has passed | logrotate/logrotate@41efb71b76:logrotate.8.in:342-351 |
| `maxsize N`: bigger than N even before the time interval | logrotate/logrotate@41efb71b76:logrotate.8.in:353-361 |
| `rotate count`: keep count rotated files; 0 removes, -1 keeps all; default 0 | logrotate/logrotate@41efb71b76:logrotate.8.in:230-235 |
| `copytruncate`: copy, then truncate the original in place, "for programs that cannot be told to close their logfile"; a small window can lose data; `create` has no effect | logrotate/logrotate@41efb71b76:logrotate.8.in:447-460; implementation `copyTruncate` copies then `ftruncate(fdcurr, 0)` at logrotate.c:1272-1333 |
| Config is `/etc/logrotate.conf`, which by convention `include /etc/logrotate.d`; included files must not be group- or world-writable | logrotate/logrotate@41efb71b76:examples/logrotate.conf:9,21; logrotate.8.in:639-650 |
| Upstream runs it from `logrotate.service` (`Type=oneshot`, `ExecStart=/usr/sbin/logrotate /etc/logrotate.conf`) triggered by `logrotate.timer` (`OnCalendar=daily`, `RandomizedDelaySec=1h`, `Persistent=true`) | logrotate/logrotate@41efb71b76:examples/logrotate.service:7-9; examples/logrotate.timer:5-8 |
| State file default upstream is `/var/lib/logrotate.status`; `-s`/`--state` names another; it is locked during a run; `/dev/null` disables it | logrotate/logrotate@41efb71b76:configure.ac:65,87-100; logrotate.8.in:74-82 |
| Debian builds with `--with-state-file-path=/var/lib/logrotate/status` | salsa.debian.org/debian/logrotate debian/rules:11 |
| State format: first line `logrotate state -- version 2`, then one quoted path per log with ` Y-M-D-h:m:s` of its last rotation | logrotate/logrotate@41efb71b76:logrotate.c:2764,2813 |

Pattern: systemd creates and owns the directory but never rotates; logrotate reads the limit from a per-package drop-in file in `/etc/logrotate.d` that the package installer wrote, and records when each path last rotated in its own state file.

### 1.5 mise (new peer: it writes launchd agents and systemd units)

| [FACT] | [SOURCE] |
| :-- | :-- |
| `mise bootstrap` declares LaunchAgents in `mise.toml`; `stdout_path`/`stderr_path` become `StandardOutPath`/`StandardErrorPath` | jdx/mise@383f858914:crates/mise-config/src/launchd.rs:68-73; docs/bootstrap/launchd.md:33-34 |
| systemd units take `standard_output`/`standard_error` for `StandardOutput=`/`StandardError=` | jdx/mise@383f858914:crates/mise-config/src/systemd.rs:170-175 |
| No rotation or size key in either struct (`rg -c -i 'rotat|truncat|max_size'` returns zero for both) | same files |

Pattern: like Homebrew, the log path is written into the unit and no limit exists.

### 1.6 The patterns in one table

| [PEER] | [LIMIT LIVES IN] | [ROTATOR] | [ROTATOR READS IT FROM] | [MECHANISM] |
| :-- | :-- | :-- | :-- | :-- |
| Homebrew services | nowhere | none | none | none |
| macOS newsyslog | `/etc/newsyslog.d/*.conf`, one line per log | `com.apple.newsyslog`, every hour at :30 | the drop-in file | rename and signal |
| Kamal on Docker | the container's log config, from `deploy.yml` | dockerd (writer) | its own container record | rename and reopen |
| pm2-logrotate | `$PM2_HOME/module_conf.json`, one value for all apps | resident module, every 30 s | environment injected by PM2 from that file | copy and truncate |
| logrotate | `/etc/logrotate.d/<pkg>` written by the package installer | `logrotate.timer`, daily | the drop-in file; state in `/var/lib/logrotate/status` | `copytruncate` or rename |
| systemd `LogsDirectory=` | nowhere (`LogsDirectoryQuota=` is a quota ceiling only) | none | none | none |
| mise bootstrap | nowhere | none | none | none |

## 2. Unknown keys in a unit and in a property list

### 2.1 systemd

systemd/systemd@63511d7283:man/systemd.unit.xml:137-141:

> Unit files may contain additional options on top of those listed here. If systemd encounters an unknown option, it will write a warning log message but continue loading the unit. If an option or section name is prefixed with `X-`, it is ignored completely by systemd. Options within an ignored section do not need the prefix. Applications may use this to include additional information in the unit files. To access those options, applications need to parse the unit files on their own.

- An `X-` key, or any key inside an `[X-…]` section, is accepted with no warning
- systemd does not expose such keys through `systemctl show`; the reader parses the unit file itself (same lines)

### 2.2 launchd

| [FACT] | [SOURCE] |
| :-- | :-- |
| launchd.plist(5) on macOS 27.2.1 says nothing about unknown keys (`man launchd.plist \| rg -i 'unknown\|unrecogni'` returns nothing) | `/usr/share/man/man5/launchd.plist.5` |
| The last open-source launchd logged `Unknown key: %s` at `LOG_WARNING` and continued importing the job | apple-oss-distributions/launchd@49a9c79b29:src/core.c:2590-2593,2734-2741 (also 2726, 2846, 2993, 3041 for typed keys) |
| Installed plists on this Mac carry keys absent from the man page: `SpawnConstraint` (two Microsoft daemons), `Priority` (`/Library/LaunchAgents/com.logitech.LogiRightSight.Agent.plist`); the Logitech agent is not loaded in `gui/501` and the log holds no launchd message about it, so it settles nothing | `plutil -p`, `launchctl print gui/501/...`, `log show --last 3d` |

Unverified: modern launchd (closed source since 10.10) still loads a job with an unknown top-level key. The trial that settles it, as the owning user:

```sh
label=zirbana-trial-unknown-key
plist="$HOME/Library/LaunchAgents/$label.plist"
plutil -create xml1 "$plist"
plutil -insert Label -string "$label" "$plist"
plutil -insert ProgramArguments -array "$plist"
plutil -insert ProgramArguments.0 -string /bin/echo "$plist"
plutil -insert ProgramArguments.1 -string ok "$plist"
plutil -insert RunAtLoad -bool true "$plist"
plutil -insert StandardOutPath -string "/tmp/$label.log" "$plist"
plutil -insert ZirbanaLogLimitBytes -integer 10485760 "$plist"
plutil -insert ZirbanaTend -dictionary "$plist"
plutil -insert ZirbanaTend.keep -integer 4 "$plist"
launchctl bootstrap "gui/$(id -u)" "$plist"; echo "bootstrap exit $?"
launchctl print "gui/$(id -u)/$label" | head -20
cat "/tmp/$label.log"
log show --last 2m --predicate "process == \"launchd\" AND eventMessage CONTAINS \"$label\""
plutil -extract ZirbanaLogLimitBytes raw "$plist"
launchctl bootout "gui/$(id -u)/$label"; rm -f "$plist" "/tmp/$label.log"
```

Pass: bootstrap exits 0, `launchctl print` lists the job, the log file holds `ok`, and `plutil -extract` returns `10485760`. The `log show` line records whether launchd warns.

## 3. How installers place themselves and any periodic job

| [TOOL] | [FIRST INSTALL] | [EXPLICIT UPDATE] | [UPDATE ON ITS OWN RUN] | [PERIODIC JOB OR AGENT] |
| :-- | :-- | :-- | :-- | :-- |
| rustup | `rustup-init` copies itself to `$CARGO_HOME/bin/rustup` and links proxies | `rustup self update` | yes, during `rustup update` unless disabled | none |
| mise | install script moves the binary to `~/.local/bin/mise` | `mise self-update` | only with `self_update.auto = true` (default false), before an eligible interactive command | none for itself |
| uv | cargo-dist shell installer, writes `~/.config/uv/uv-receipt.json` | `uv self update` | no | none |
| Colima | Homebrew or binary | package manager | no | none written by Colima; `brew services start colima` writes Homebrew's agent |

### 3.1 rustup

| [FACT] | [SOURCE] |
| :-- | :-- |
| As `rustup-init`: copy the self exe to `$CARGO_HOME/bin`, hardlink `rustc` etc. to it, update PATH, run the equivalent of `rustup default stable` | rust-lang/rustup@edbc831cec:src/cli/self_update.rs:9-14 |
| The binary picks its mode by argv[0]: `rustup` → `rustup_mode`, `rustup-init*`/`rustup-setup*` → `setup_mode`, else proxy | rust-lang/rustup@edbc831cec:src/bin/rustup-init.rs:96-116 |
| `install_bins` unlinks any old `rustup`, copies the running exe, marks it executable, then `install_proxies` | rust-lang/rustup@edbc831cec:src/cli/self_update.rs:771-785 |
| Proxies are hard links, or symlink-or-hardlink, per tool | rust-lang/rustup@edbc831cec:src/cli/self_update.rs:787-845 |
| `rustup self update`: download `rustup-init` to `$CARGO_HOME/bin/rustup-init`, run it as a self-upgrade, which recopies bins and links | rust-lang/rustup@edbc831cec:src/cli/self_update.rs:16-22,1073-1088,1165-1168 |
| Automatic self-update runs inside `rustup update` when `auto-self-update` is `enable` (default) or `check-only` and `--no-self-update` is absent; disabled when `CI` is set; compile feature `no-self-update` turns it off | rust-lang/rustup@edbc831cec:src/cli/self_update.rs:465-540; src/cli/rustup_mode.rs:1019-1028 |
| No scheduled job: code search of the repository for `launchd`, `LaunchAgents`, `crontab`, `systemctl` returns nothing | `gh api search/code q='<term> repo:rust-lang/rustup'` |

### 3.2 mise

| [FACT] | [SOURCE] |
| :-- | :-- |
| Install script target is `${MISE_INSTALL_PATH:-$HOME/.local/bin/mise}`; it moves the binary there and prints, without writing, the `activate` line for zsh, bash, fish | jdx/mise@383f858914:packaging/standalone/install.envsubst:360,431-450,456-469 |
| `mise self-update` installs the newest stable release from GitHub Releases after verifying its signature, skipping releases younger than `self_update.minimum_release_age` (else 24h); packagers can disable it | jdx/mise@383f858914:docs/cli/self-update.md:12-22 |
| `self_update.auto` defaults to `false`; when on it checks every `self_update.check_duration` (default `7d`) before commands that may use the network, installs without plugins, and reruns the original command with the new binary | jdx/mise@383f858914:settings.toml:3714-3740 |
| Auto-update runs only when enabled, online, not CI, attended, not already re-executed, self-update available, and the command is eligible; it takes a lock at `$CACHE/auto-update` and a marker file `$CACHE/auto-update-last-check` | jdx/mise@383f858914:src/cli/self_update.rs:62-140,233-260 |
| mise writes launchd agents and systemd units only for what a user declares under `mise bootstrap`, never for itself | jdx/mise@383f858914:docs/bootstrap/launchd.md:2,47 |

### 3.3 uv

| [FACT] | [SOURCE] |
| :-- | :-- |
| Installers are generated by cargo-dist 0.32.0 (`installers = ["shell", "powershell"]`), with no separate updater binary (`install-updater = false`), into `$XDG_BIN_HOME/`, `$XDG_DATA_HOME/../bin`, or `~/.local/bin` | astral-sh/uv@e3e7c1eacb:dist-workspace.toml:9,15,67-70 |
| The published 0.13.10 installer writes the receipt to `${XDG_CONFIG_HOME:-$HOME/.config}/uv/uv-receipt.json` unless `UV_DISABLE_UPDATE=1` or `UV_UNMANAGED_INSTALL` is set; `UV_INSTALL_DIR` forces the directory | `curl -sSfL https://github.com/astral-sh/uv/releases/download/0.13.10/uv-installer.sh` lines 56-64,113-115,576,1227 |
| `uv self update` uses axoupdater; with no receipt it assumes a package manager installed uv and refuses | astral-sh/uv@e3e7c1eacb:crates/uv/src/commands/self_update.rs:80-93 |
| It also refuses when the receipt names another executable | astral-sh/uv@e3e7c1eacb:crates/uv/src/commands/self_update.rs:119-139 |
| axoupdater looks for the receipt under `$XDG_CONFIG_HOME/<app>` then `~/.config/<app>` (`%LOCALAPPDATA%\<app>` on Windows) | axodotdev/axoupdater@752f746fb7:axoupdater/src/receipt.rs:121-168 |
| No scheduled job: code search for `launchctl`, `LaunchAgents`, `systemctl` returns nothing | `gh api search/code q='<term> repo:astral-sh/uv'` |

### 3.4 Colima's agent

| [FACT] | [SOURCE] |
| :-- | :-- |
| The Homebrew formula's service: `run [opt_bin/"colima", "start", "-f"]`, `keep_alive successful_exit: true`, `environment_variables PATH: std_service_path_env`, `log_path` and `error_log_path` both `var/"log/colima.log"`, `working_dir Dir.home` | Homebrew/homebrew-core@ecd57bdcde:Formula/c/colima.rb:45-52 |
| `-f` is `--foreground` ("Keep colima in the foreground") | abiosoft/colima@00f6c297e9:cmd/start.go:193 |
| Label: `sh.brew.colima` (legacy `homebrew.mxcl.colima`); file `~/Library/LaunchAgents/sh.brew.colima.plist`; `StandardOutPath` and `StandardErrorPath` both `$(brew --prefix)/var/log/colima.log` | Homebrew/brew@7ef183d10e:Library/Homebrew/service.rb:91-98,628-629; Library/Homebrew/services/system.rb:79-84 |
| `brew services start` runs `launchctl enable gui/<uid>/<label>` then `launchctl bootstrap gui/<uid> <plist>` | Homebrew/brew@7ef183d10e:Library/Homebrew/services/cli.rb:461-467 |
| Colima writes no launchd agent itself: code search for `launchctl` and `LaunchAgents` in abiosoft/colima returns nothing; its own background processes are children started with `colima daemon start <profile>` | abiosoft/colima@00f6c297e9:daemon/daemon.go:93-128 |
| Colima's FAQ names `brew services start colima` as the way to autostart | abiosoft/colima@00f6c297e9:docs/FAQ.md:108-111 |

## 4. Flags for target selection and concurrency

### 4.1 Terraform v1.17.2

| [FLAG] | [SHORT] | [DEFAULT] | [SOURCE] |
| :-- | :-- | :-- | :-- |
| `-parallelism=n` (plan, apply, and other operations) | none | `10` (`DefaultParallelism`) | hashicorp/terraform@ae094fc0ee:internal/command/arguments/extended.go:19-21,278; internal/command/plan.go:303-304; internal/command/apply.go:384-385 |
| `terraform workspace select NAME` | none | `default` workspace | hashicorp/terraform@ae094fc0ee:internal/command/workspace_select.go:128 |
| `workspace select -or-create` | none | `false` | hashicorp/terraform@ae094fc0ee:internal/command/workspace_select.go:134 |
| `TF_WORKSPACE` overrides the selected workspace; ignored by `workspace new` and `workspace delete` | env | unset | hashicorp/terraform@ae094fc0ee:internal/command/meta.go:765-771,795-800 |

### 4.2 Pulumi v3.277.0

| [FLAG] | [SHORT] | [DEFAULT] | [SOURCE] |
| :-- | :-- | :-- | :-- |
| `--stack` | `-s` | current stack | pulumi/pulumi@a95f099fa0:pkg/cmd/pulumi/operations/up.go:789-790 |
| `PULUMI_STACK` overrides the workspace's stack | env | unset | pulumi/pulumi@a95f099fa0:pkg/backend/state/stacks.go:80-81 |
| `--parallel` ("Allow P resource operations to run in parallel at once (1 for no parallelism)") | `-p` | `PULUMI_PARALLEL` if > 0, else `GOMAXPROCS × 4` | pulumi/pulumi@a95f099fa0:pkg/cmd/pulumi/operations/up.go:70-88,876-878; sdk/go/common/env/env.go:145; sdk/go/common/util/env/env.go:127 |
| `--target` / `--exclude` (mutually exclusive), `--target-dependents` | `-t` for target | none | pulumi/pulumi@a95f099fa0:pkg/cmd/pulumi/operations/up.go:822-853 |

### 4.3 Kamal v2.12.0

| [FLAG OR KEY] | [SHORT] | [DEFAULT] | [SOURCE] |
| :-- | :-- | :-- | :-- |
| `--destination` ("staging -> deploy.staging.yml") | `-d` | none | basecamp/kamal@bdefb8945a:lib/kamal/cli/base.rb:27 |
| `--config-file` | `-c` | `config/deploy.yml` | basecamp/kamal@bdefb8945a:lib/kamal/cli/base.rb:26 |
| `--hosts` (comma list, `*` wildcards) | `-h` | all | basecamp/kamal@bdefb8945a:lib/kamal/cli/base.rb:23 |
| `--roles` (comma list, `*` wildcards) | `-r` | all | basecamp/kamal@bdefb8945a:lib/kamal/cli/base.rb:24 |
| `--primary` | `-p` | false | basecamp/kamal@bdefb8945a:lib/kamal/cli/base.rb:22 |
| `boot.limit` (integer or `N%`, at least 1) | config | unset: all hosts at once | basecamp/kamal@bdefb8945a:lib/kamal/configuration/docs/boot.yml:5-11; lib/kamal/configuration/boot.rb:12-20; lib/kamal/cli/app.rb:366 |
| `boot.wait` seconds between groups | config | unset | basecamp/kamal@bdefb8945a:lib/kamal/configuration/boot.rb:22-24; lib/kamal/cli/app.rb:31 |
| `boot.parallel_roles` | config | false | basecamp/kamal@bdefb8945a:lib/kamal/configuration/docs/boot.yml:16-21 |
| `sshkit.max_concurrent_starts` | config | `30` | basecamp/kamal@bdefb8945a:lib/kamal/configuration/sshkit.rb:11-13; lib/kamal/commander.rb:196 |
| No CLI flag for boot concurrency; only `boot:` in config | | | basecamp/kamal@bdefb8945a:lib/kamal/cli/base.rb:17-33 |

### 4.4 Docker Compose v5.8.0

| [FLAG] | [SHORT] | [DEFAULT] | [SOURCE] |
| :-- | :-- | :-- | :-- |
| `--project-name` | `-p` | `COMPOSE_PROJECT_NAME`, else derived from the directory | docker/compose@aee88dcde5:cmd/compose/compose.go:60,261 |
| `--profile` (repeatable) | none | `COMPOSE_PROFILES` applied through compose-go | docker/compose@aee88dcde5:cmd/compose/compose.go:260,469-470 |
| `--env-file` (repeatable) | none | `COMPOSE_ENV_FILES` | docker/compose@aee88dcde5:cmd/compose/compose.go:68,265 |
| `--file` | `-f` | `COMPOSE_FILE`, else `compose.yaml` found upward | docker/compose@aee88dcde5:cmd/compose/compose.go:262,462-465 |
| `--parallel` ("Control max parallelism, -1 for unlimited"), a flag of the top-level `compose` command | none | `-1` | docker/compose@aee88dcde5:cmd/compose/compose.go:639 |
| `COMPOSE_PARALLEL_LIMIT` applies unless `--parallel` was set; a value > 0 becomes `WithMaxConcurrency` | env | unset | docker/compose@aee88dcde5:cmd/compose/compose.go:57-58,555-561,715-733 |
