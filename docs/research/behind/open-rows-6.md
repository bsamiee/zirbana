# [OPEN_ROWS_6]

Read at `HEAD` `8b558a5` on 2026-11-24.

Peer facts rest on three files beside this one, each citing `owner/repo@sha:path:line`: `open-rows-6-logs-installers.md`, `open-rows-6-socket-path.md`, and `open-rows-6-image-prune.md`. Trials ran on this Mac against the owner's Colima `default` (Docker 29.5.2), three `docker:*-dind` containers named `zirbana-trial-or6-*`, and one launchd job `zirbana-trial-unknown-key`, all removed with their volumes and images, leaving no launchd override entry. Drafted decision rows use `[new-N]` for their index.

## 1. Open row [162]

**1.1 Where `tend` reads a daemon's log limit** (belongs in `DESIGN.md` 08.5 and section 16, amending [236])
- The limit exists in the document alone: `Logs { max: Size = 50 MB }` at `crates/document/src/local.rs:259-262`. The planner discards it at `planner/src/supervisor.rs:146` and `:198`, and `tend` reads no definition.
- `tend` already reads every supervisor file named `zirbana.` to find the engine copy it names (`crates/drivers/src/tend.rs`, `observed`).
- No peer puts a limit in the unit or plist. logrotate and newsyslog read a drop-in file the installer wrote. pm2-logrotate reads `module_conf.json`. Kamal sets `--log-opt max-size=10m` and Docker rotates. Homebrew, mise and `LogsDirectory=` rotate nothing (`open-rows-6-logs-installers.md` §1).
- systemd ignores `X-` keys and anything inside `[X-…]` sections (`systemd@63511d7283:man/systemd.unit.xml:137-141`).
- Trial on macOS 27.2.1: launchd loaded and ran a plist holding the unknown key `ZirbanaLogsMax` (`runs = 1`, exit 0). `launchctl print` showed `properties = partial import`.
- Gap: `tend` sweeps user scope only, so a system-scope daemon's log on this computer has no rotator.

> | [new-1] | A daemon's log limit is written into its own supervisor file, as `LogsMaxSize=<bytes>` in a section `[X-Zirbana]` of its unit and as the integer key `ZirbanaLogsMaxSize` of its property list, and `tend` reads it from each file of a supervisor folder named under `zirbana.` and rotates that daemon's `logs/<name>.log` past it | `tend` reads no definition and already reads those files, the file is compared byte for byte so a changed limit is drift `apply` rewrites, systemd ignores an `X-` section (v262.2 `man/systemd.unit.xml:137-141`), launchd on macOS 27.2.1 loaded and ran a property list holding an unknown key (trial, 2026-11-24), and logrotate and newsyslog read the limit from a file the installer wrote beside the job (open row [162], 2026-11-24) |

**1.2 Logs a removed daemon leaves.** A `Remove` deletes only the supervisor's files (row [161]). systemd keeps `LogsDirectory=` after the unit stops (`man/systemd.exec.xml:1628-1632`), and no peer removes a log.

> | [new-2] | `tend` removes `logs/<name>.log` and its `.1` to `.4` once no file of its scope's supervisor folders names `<name>` | Decision [241] already sweeps what no job names, a removal deletes only supervisor files, and no peer removes a log, so the sweep is the one reader of both (open row [162], 2026-11-24) |

The alternative is to keep removed daemons' logs until a person deletes them.

**1.3 Deadline files of containers that are gone** (also `dangling.md` 6.05). `Sweep` has no deadline field (`planner/src/tend.rs`).

> | [new-3] | After its removals a sweep removes each file of `deadlines/` whose name no container it listed as expiring holds; a file earlier than its container's label stays in force, and an object labelled `zirbana.session` with no `zirbana.engine` is kept | A recreate writes the deadline then in force as its label (decision [226]), so no deadline is lost, a stale file would hand a later container of that name an old deadline, and the engine writes both labels on every session object (decision [248]) (open row [162], 2026-11-24) |

**1.4 Who installs the timer and the engine's own copy.** None of the peers installs a periodic job for itself:
- rustup updates itself inside `rustup update` (`self_update.rs:465-540`).
- mise updates itself only when `self_update.auto` is on, and it is false by default (`settings.toml:3714-3740`).
- uv updates only on `uv self update`, using its receipt (`self_update.rs:80-93`).
- Colima's agent `sh.brew.colima` comes from `brew services start colima` (`colima.rb:45-52`).

> | [new-4] | `apply` of `local` installs the engine's own copy at `engine/<version>/zirbana` and the files of the `tend` timer wherever either differs from what it writes, each a change `plan` names, the copy before the timer that runs it, and a machine's baseline does the same as a system timer | No delivery by hand (`BRIEF.md` 04), `apply` already writes supervisor files and the copy a unit names (decision [241]), and no peer installs a periodic job unasked (open row [162], 2026-11-24) |

Owner question: should `up` and `session serve` also install the timer?
- **`apply` only:** a project that only runs tests gets no sweep of a crashed session's fixtures.
- **`apply` and `up`:** a developer's first `up` adds a user agent or user timer.
- **Every command that reaches Docker:** the first test run on any computer adds one.

**1.5 Loading the systemd timer.** The driver builds `<name>.service` for every step (`drivers/src/supervisor.rs:176-182`). `timer()` writes that service with no `[Install]` section (`planner/src/supervisor.rs:394-395`). `enable` on such a unit returns 0 after a notice (`systemctl-enable.c:265-266`, `:407`). The result is one sweep and an inactive timer.

> | [new-5] | On Linux the supervisor driver loads `tend` by `daemon-reload` and `enable --now zirbana.tend.timer`, reloads it by `daemon-reload` and `restart zirbana.tend.timer`, and removes it by `disable --now zirbana.tend.timer`; it never enables or restarts the `.service` the timer starts | `systemctl enable` of a unit with no `[Install]` exits 0 with a notice, so the `.service` steps run one sweep and leave the timer inactive (systemd v262.2) (open row [162], 2026-11-24) |

Trial for `systemd_keeps_a_unit.rs`: write `timer(Os::Linux, Scope::User, …)` and run its `Load`. Then assert that `is-enabled zirbana.tend.timer` prints `enabled`, `is-active` prints `active`, and `list-timers` lists it. It fails at `HEAD`.

**1.6 Bare program looked up on `PATH`.** Decisions [232], [383], [419] and [441] already settle every rule. Only the code is missing (`dangling.md` 1.02, 5.03), and it belongs to the daemons rebuild.

**1.7 `plan` naming the containers a guest change stops.** `plan.rs` drops container steps on `Guest::Replace` and names none on `Restart`, against [210] and [429]. On a replacement the guest's Docker refuses the engine's API version.

> | [new-6] | A planned restart of the guest names each running container of its Docker from the engine's own listing, and a planned replacement names them from `colima ssh --profile zirbana -- docker ps --format '{{.Names}}'`, since that Docker refuses the engine's version | Decisions [210] and [429] promise the names, a restart stops every container, and decision [200] forbids a request at an older version (open row [162], 2026-11-24) |

**1.8 Flags.** Peers use:
- Terraform: `TF_WORKSPACE` for the target, `-parallelism=10` for the bound.
- Pulumi: `-s`/`--stack`, and `-p`/`--parallel` defaulting to 4 × CPUs.
- Kamal: `-d`/`--destination`; the bound is set only in config, as `boot.limit`.
- Compose: `-p`, `--profile` and `--env-file`, and `--parallel` defaulting to -1.

`SHAPE.md` §04 rows [01] and [02] already state `[environment]` as a positional argument.

> | [new-7] | `plan` and `apply` take the environment as their one positional argument, `local` where none is given | `SHAPE.md` 04 states `[environment]` as optional, and `local` is the one environment every definition holds (open row [162], 2026-11-24) |

Owner question on the bound, which is processors today under [407]: no flag, `--parallel <n>` as Pulumi and Compose spell it, or `--parallelism <n>` as Terraform spells it.

## 2. Open row [163]: long homes on a Mac (`DESIGN.md` [205], `planner/src/colima.rs:67`)

- Trial on this Mac: Rust std binds and connects a 103-byte path. It refuses 104 bytes with `path must be shorter than SUN_LEN`, and Python refuses with `AF_UNIX path too long`. The header holds `sun_path[104]` (`sys/un.h:79`).
- The engine's `docker.sock` path has a 36-byte suffix, so a home of 67 bytes passes.
- **Lima's create check is the binding one.** It tests `<LIMA_HOME>/colima-zirbana/ssh.sock` plus 17 spare bytes (`lima@800a96b14:pkg/instance/create.go:41-46`), with `LIMA_HOME = <home>/.zirbana/colima/_lima`. Any home over about 40 bytes therefore fails at `limactl start`, with a message naming the path, `UNIX_PATH_MAX=104` and the length.
- Lima resolves symlinks in `LIMA_HOME`. Colima has no check of its own (issue #1036) and uses `COLIMA_HOME` only if that folder already exists (`config/files.go:53-55`).
- **Podman** keeps its sockets in `$TMPDIR/podman/` and links `~/.podman/<name>` once a path passes 103 bytes (`MaxSocketPathLength = 103`).
- **Docker Desktop** uses `~/.docker/run/docker.sock`, for ownership reasons.
- On this Mac `$TMPDIR` is per user and 48 bytes, and its files can be cleared after 3 days unused.

Options. Each changes what a consumer sees only for a home over about 40 bytes:
- **Refuse at planning:** `Refusal::Value` names the home and the limit. Nothing moves and [205] stays whole.
- **Set `LIMA_HOME` apart from `COLIMA_HOME`, under a short folder:** the 40-byte limit goes away and 67 stays for `docker.sock`. This amends [205].
- **Move all sockets to `$TMPDIR` as Podman does:** the folder is per user, but it is cleaned, and it amends [205].

Test: a `tests/src` row for each length rule, and a `live-tests` case that starts Colima under a 41-byte home.

## 3. Open row [74]

| Project@commit | Library | Binary package |
| :-- | :-- | :-- |
| `typst/typst@4dd1e4cab324` | `crates/typst/Cargo.toml:2` `typst`, 0.15.1 | `crates/typst-cli/Cargo.toml:2` `typst-cli`, `:15-17` `[[bin]] name = "typst"` |
| `bytecodealliance/wasmtime@d49635a71351` | `crates/wasmtime/Cargo.toml:2` `wasmtime`, 51.0.0 | root `Cargo.toml:2` `wasmtime-cli`, `:54-56` `[[bin]] name = "wasmtime"` |
| `launchbadge/sqlx@c7f014b89731` | root `Cargo.toml:47` `sqlx`, 0.9.1 | `sqlx-cli/Cargo.toml:2`, `:19-21` `[[bin]] name = "sqlx"` |
| `diesel-rs/diesel@f354e0668881` | `diesel/Cargo.toml:2` `diesel`, 2.4.0 | `diesel_cli/Cargo.toml:2`, `:30-32` `[[bin]] name = "diesel"` |
| `biomejs/biome@caaa90bc8307` | none on crates.io | `crates/biome_cli/Cargo.toml:2`, `:12` `publish = false`, `:16-18` `[[bin]] name = "biome"` |

> | [new-8] | The engine's binary package is `zirbana-cli` in `crates/cli`, with `[[bin]] name = "zirbana"`, and `crates/zirbana` holds the development package `zirbana` of decision [393] | Typst, Wasmtime, SQLx, and Diesel publish the library under the product's name and the command line from `<product>-cli` with a `[[bin]]` of the product's name (manifests read 2026-11-24), and this repository's folders drop the `zirbana-` prefix (open row [74], 2026-11-24) |

Two things follow. The binary's tests move with the package, since `CARGO_BIN_EXE_zirbana` is set only for the package that owns the binary (ledger [33]). `deny.toml` wrappers that name `zirbana` change to `zirbana-cli`.

## 4. Logging, `shlex`, `http-body-util`

Newest versions: `tracing` 0.1.44, `tracing-subscriber` 0.3.23, `clap-verbosity-flag` 3.0.4, `shlex` 2.0.1, `http-body-util` 0.1.5. None has a newer prerelease.

**Deny check in an exported copy** (`open-rows-6/trial`):
- Rows added: `tracing` at `std`, `tracing-subscriber` at `fmt` and `env-filter`, `clap-verbosity-flag` at `tracing`, `shlex` at `std`, and `http-body-util` with no features, each with `default-features = false`.
- The lockfile gained seven rows: `clap-verbosity-flag`, `lazy_static`, `matchers`, `sharded-slab`, `thread_local`, `tracing-subscriber` and `valuable`. `shlex` and `http-body-util` added none.
- `cargo deny check bans licenses sources` printed `bans ok, licenses ok, sources ok`. This settles the `Unverified:` line in `crates-and-language.md` §14.

**Members read from source:**
- `Verbosity<L>` provides global, mutually exclusive `-v` and `-q` (`clap-verbosity-flag-3.0.4/src/lib.rs:126-149`), and `tracing_level_filter()` returns the level (`:205`).
- `EnvFilter::builder().with_env_var` is at `builder.rs:132`, and the default variable is `RUST_LOG` (`env/mod.rs:249`).

**The `main` sketch**, built and run as `open-rows-6/logprobe`. It prints WARN by default, INFO at `-v`, DEBUG at `-vv`, and nothing at `-q`:

```rust
#[derive(Debug, Parser)]
struct Cli { #[command(subcommand)] command: Command, #[command(flatten)] verbosity: Verbosity<WarnLevel> }
tracing_subscriber::fmt()
    .with_env_filter(EnvFilter::builder().with_env_var("ZIRBANA_LOG").with_default_directive(cli.verbosity.tracing_level_filter().into()).from_env_lossy())
    .with_writer(io::stderr)
    .init();
```

- The `error:` line in `main.rs` stays a `writeln!` to stderr. The lints that refuse prints are `Cargo.toml:184-185` (`print_stdout`, `print_stderr`), not `clippy.toml` as `crates-and-language.md` §10 says.
- When the variable is set, its directives replace `-v`'s level for every target they do not name.

**`shlex` 2.0.1:** `shlex::bytes::try_join` (`bytes.rs:451`) leaves bare words bare, double-quotes a word holding `'`, and refuses NUL (`lib.rs:119-130`). Eighteen hostile words round-tripped byte for byte through macOS `/bin/sh`, Debian trixie's dash and busybox ash. The words included `'`, `$`, backticks, `$(id)`, `${HOME}`, `\`, `"`, the empty word, a newline, a glob, `~`, `#`, `!`, a leading `-` and `\xff\xfe`.

**Drafted ledger rows for `STANDARD.md` §03:**

> | [45] | Events, levels, and verbosity of the engine's commands | `tracing`, `tracing-subscriber`, `clap-verbosity-flag` | Named, phase 5: `tracing` 0.1.44 at `std`, already built through `hyper-util`, `tracing-subscriber` 0.3.23 at `fmt` and `env-filter` writing to stderr, and `clap-verbosity-flag` 3.0.4 at `tracing` with its default `log` off, for seven lockfile rows and no second version; `tracing-appender` and the subscriber's `local-time` cannot enter, since each needs `time` |
>
> | [46] | Shell words of a command line | `shlex` | Named, phase 5: 2.0.1 at `std`, in the lockfile through `cc`, for the `sg docker -c` line of decision [204], where `bytes::try_join` round-trips every word but NUL through macOS `/bin/sh`, dash, and busybox ash |

- Append to row [35]: `, and http-body-util 0.1.5 with no feature for BodyExt::frame, in bollard's tree`.
- Amend [204]: "each word as `shlex` quotes it, a bare word bare and NUL refused". `tests/src/access.rs:78` changes with it.
- Owner question on the variable name. `RUST_LOG` is what uv and Turso read, so a consumer's own setting also reaches the engine. `ZIRBANA_LOG` stays apart under the `ZIRBANA_` prefix of `BRIEF.md` decision [45].

## 5. `behind/` lists

Findings held by the running rebuilds were skipped.

**Questions for the directing session (`crates-and-language.md` §9):**
- **`itertools`:** it adds two crates for `format`, `join` and `all_equal`, or the code keeps nightly `iter_intersperse`.
- **`camino`:** it refuses a non-UTF-8 home where `Path::display` silently drops bytes today. It removes no lines.

**`dangling.md` items:**
- **7.02:** serde's derive accepts `{"completed": null}` for a unit variant. Amend [442]: "and the core accepts a unit variant written as one key holding `null`, as serde's derive reads it".
- **7.03:** `Retry` lacks `dead` (`worker/src/decisions.rs:22-29`). Amend [96]: "the core holds `dead` once a binding decodes it, in phase [W3]; until then the memory store keeps spent work as `dead: 'keep'`".
- **11.01, owner question on trimming Valkey streams.** Valkey 9.2.0 (2026-11-19) added `XACKDEL <key> <group> [KEEPREF|DELREF|ACKED]` and `XDELEX` (`xackdel.json` `since 9.2.0`; `t_stream.c:3669-3716`), while `XADD` and `XTRIM` trim only by `MAXLEN`, `MINID` and `LIMIT` (`:922-965`).
  - No trim: the stream fills its instance under `noeviction` and sends fail.
  - `stream({ retention })`: entries are dropped by age whether or not they were acknowledged.
  - `XACKDEL … ACKED`: an entry is deleted once every group acknowledges it, and the consumer writes nothing extra.
- **11.02** (`DESIGN.md` [254]): a local volume's labels cannot change after creation, since `PUT /volumes/{name}` updates only cluster volumes. Two options: the engine picks the port before creating the volume, or it keeps the port in a file of its own folder.
- **11.03** (`DESIGN.md` 09.2): under the containerd store, a locally built image's ID equals its manifest digest. I saw this on 29.5.2 and 29.10.0. Under a graph driver the ID is the config digest.
- **11.11:** `fs_err::File::lock` blocks until the lock is free (`fs-err-3.3.2/src/file.rs:185`). Amend [415]: "through `File::lock` on a blocking task, so a second command wakes at release".
- **12.04:** Traefik v3.8.0 and v3.7.20 were released 2026-11-23, which makes `ARCHITECTURE.md:566` stale.
- **13.03** (ledger [24]): two candidate bucket crates fail `deny.toml`, so a `hyper`-based client is what is left.
  - `object_store` 0.14.2 needs `chrono` with no option to drop it, brings `quick-xml` 0.41 beside the ledger's 0.42, and needs `reqwest` for `aws`.
  - `opendal` 0.59.5 needs `jiff` ^0.2 through `opendal-core`, and its default transport is `reqwest`.
- **14.07, owner question:** the registry answers 404 for `@zirbana/worker` and `zirbana`, and the npm org page answers 403 to a reader with no login, so whether the scope is claimed is unknown. Claim it now, or risk losing it before release.
- **14.08, owner question:** Colima v0.10.3 offers `--vz-rosetta` (`cmd/start.go:222`), and the engine starts `vz` without it (`planner/src/colima.rs:65`). With Rosetta, amd64 images and .NET x64 run through Rosetta. Without it, they run under QEMU or not at all.
- **14.09, owner question:** whether one prose pass removes about 320 lines that open with an article.

## 6. Docker API trials

| Claim | Result |
| :-- | :-- |
| W4 IPv6 `host-gateway` (29.10.0 dind, `--ipv6 --fixed-cidr-v6 fd00:1::/64`, server on `0.0.0.0:8080`) | `/etc/hosts` holds both `172.18.0.1` and `fd00:1::1` on every network. On an IPv4-only user bridge, glibc `ahosts` returns IPv4 only; curl tries IPv6, fails at once and falls back; busybox wget and bash `/dev/tcp` reach IPv4. On the IPv6 default bridge, IPv6 comes first, curl's IPv6 attempt is refused and it falls back. Every client tested got through. A client that tries only the first address fails on a network with IPv6. |
| C2 warnings for phase 06 bodies (labelled volume mount, `PortBindings` with `HostPort ""`, host-gateway) | `Warnings: []` on 29.10.0 containerd, 29.10.0 overlay2 and 29.5.2 |
| C1 image mount | 29.10.0 gives no warning and works under both containerd and the graph driver. 29.5.2 warns `Image mount is an experimental feature` and works. |
| 4.4 JSON logs at `/v1.54` | Same `{"Line","Source","Timestamp"}` lines and `application/x-ndjson` on 29.5.2 and 29.10.0. `/v1.53` stays multiplexed. |
| 4.1 full gRPC build (buildctl v0.35.1, local context plus secret) | Succeeds on 29.5.2 and 29.10.0. Under containerd, an unqualified `name=` is not found afterwards; `docker.io/library/<n>:latest` and `type=moby` are. |
| h2c through SSH (OpenSSH `-L` to Colima's socket) | `HTTP/2 200`, `grpc-status: 0`. This is the same channel type a `russh` forward opens. |
| `tonic` 0.14.9 and `bollard-buildkit-proto` 0.9.2 in an exported copy | 20 new rows, no second version. The only ban is `anyhow`, pulled in by `prost-derive`. |
| buildx v0.39.1 | Uses only `/grpc` and `/session` (`driver/docker/driver.go:63-72`), with no fallback. Pull request #3780 and issue #3369 are still open. |
| Docker 30 | No tag exists. 29.10.1 is the newest release and serves API 1.57. |

**Finding 4.5, owner question: should `tend` remove release images on machines?**

Peer defaults:
- **Kamal:** every deploy prunes, keeping images for the newest 5 containers.
- **Coolify:** daily, keeps images in use plus the 2 newest unused per app, and removes every other unused image.
- **Dokku:** prunes on every deploy and keeps no earlier release.
- **Dokploy:** runs `image prune --all` nightly.
- **Uncloud:** removes nothing.

Options:
- **Remove nothing:** a machine's disk fills with releases.
- **Keep images in use plus N releases** (a field or a fixed N): rollback still works.
- **Remove every unused image:** rollback needs a pull.

`ImageSummary.containers` (counted from API 1.51) supports the listing.

## 7. Governing lines contradicted

- `ARCHITECTURE.md:560`, `DESIGN.md:1421` and `:1631`, `crates/planner/src/access.rs` and `live-tests` pin 29.10.0, where 29.10.1 is newest. The Mac client archive's SHA-256 changes with the pin.
- `ARCHITECTURE.md:566` names Traefik rc.3 and v3.7.19.
- `STANDARD.md:82` (ledger row [24]) names `object_store`, which cannot enter.
- `STANDARD.md:200` (row [74]) asks for two more projects, and four are read above.
- `DESIGN.md` [204] states single quotes on every word.
- `DESIGN.md` [415] names `try_lock`.
- `DESIGN.md` [205] and row [163] give the limit as 67 bytes of home, where Lima's check makes it about 40.
- `behind/docker-api-150-newest.md` §01 and §05 call 29.10.0 the newest release.

## 8. Unverified

- What launchd's `partial import` property means: settled by `launchctl print` of the same job with and without the unknown key.
- Whether `docker create <n>@sha256:<id>` resolves a local, never-pushed image: one create in dind.
- W3 under systemd, C1 on the repository's own image, `bollard` 0.22, and Docker 30: settled by a Lima Ubuntu guest running 29.10.1, T4 of `docker-api-144-149.md` once that image exists, the release of `bollard` 0.22, and a `docker-v30*` tag.
- From `open-rows-6-socket-path.md`: binding a socket at a dangling symlink, whether `$TMPDIR` or `/tmp` is emptied at boot, and where Docker Desktop 4.82 and later puts sockets for a long home.
