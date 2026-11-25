# [DECISIONS_TO_WRITE]

Text that returned agents drafted for `DESIGN.md` section 16 on 2026-11-24 while another agent held that file. The directing session numbers each row after the last decision and removes it from this file.

Each section was written on 2026-11-24: images as decisions [506] to [510] with [483] amended, the resolver as [511] and [512] with [172], [176], and [255] amended, Docker as [513] with [204], [214], [218], [221], [223], [248], [400], and [435] amended, and daemons as [514] with [228], [234], [235], [239], [384], [405], [430], and [431] amended.

Left for the shapes' rebuild:
- Vendor instances that state `keep` values equal to the defaults pass, since `Instance.keep` cannot tell stated from left out

## [05]-[PINS]

Written on 2026-11-24 as decision [524], with its facts in `research/phase-06-plan.md` gaps [04.1][15] and [04.1][18] and `research/image-distribution.md` section 04

## [06]-[SHAPES]

Written on 2026-11-24 as decisions [525] and [526], with [160], [236], [383], [386], [387], and section 08.3 row [09] amended

## [07]-[COMMANDS]

Written on 2026-11-24 as decision [536], with [244], [245], [489], and [490] amended

## [08]-[PARTS]

From the rebuild of slices S3 and S4, with its tests in `tests/src/members.rs` and `tests/src/store.rs`:

- Amend decision [265]: the SeaweedFS member runs its image's `server -ip=127.0.0.1 -ip.bind=0.0.0.0 -s3 -s3.port=8333 -volume.preStopSeconds=1 -master.telemetry=false -s3.autoCreateBucket=false -s3.iam.readOnly=false`, the entrypoint's `server` case adding `-dir=/data`, `-master.volumeSizeLimitMB=1024`, and `-volume.max=0` where the command holds none (`docker/entrypoint.sh:116-122` at 4.55); `-s3.allowedOrigins` keeps its `*`, and the engine runs SeaweedFS's lifecycle pass for each instance under decision [467]. Gap [04.3][17] of `research/phase-06-plan.md` says eleven flags where eight remain
- Amend decision [456]: a wanted instance whose store record lacks a secret its member reads, while the part's volume exists, is refused, naming the instance and its volume, and nothing is drawn; with no volume, each lacked secret is drawn and every held one kept
- Amend decision [494]: the auth file holds the password in plain text, each `"` written twice (PgBouncer 1.26.1 `doc/config.md:1643`)
- New: a generated secret is named once, by `Generated` of `types` (`password`, `access-key-id`, `secret-access-key`, `key-encryption-key`); a member's data states which its containers read, the store draws and keeps each by that word in the form decision [286] gives it, and a secret word no member reads is refused where a record is read
- New: a secret printed by `Debug`, in a container's variables, an uploaded file's bytes, or a record, shows nothing, held as `secrecy`'s types
- The pins of valkey, seaweedfs, and rustfs name the GitHub Container Registry and the probe's helper names Quay, each at the digest Docker Hub holds, under decision [524]

## [09]-[TEND]

From the slice of what `tend` owes, with its tests in `tests/src/tend.rs` and its live cases under launchd and systemd:

- Amend decision [236]: a log is rotated by a copy and a truncation, since launchd and systemd each open it once with `O_APPEND` and never again (launchd-842.92.1 `src/core.c:5199-5200`, systemd v262.2 `man/systemd.exec.xml:3508-3532`), keeping four rotated files, `.3` to `.1` each moving up one before the copy, a file rotating once its length passes the limit, and what the daemon writes between the copy's end and the truncation lost, as `logrotate` states of `copytruncate`
- Amend decision [252]: before it reads Docker a sweep trims the engine's folder (own copies no file names, logs it rotates and removes), whatever Docker answers, every failure of both halves reported
- Amend decision [485]: the key is read in the property list's root dictionary alone, and a value that reads as no count above zero states no limit
- Amend decision [487]: the file of a container this sweep removes goes at the next sweep, once no listing holds it
- Amend decision [488]: `plan` names them after the guest as `engine <version>: write|unchanged` and `timer zirbana.tend: load|reload|unchanged`, the copy written by rename at mode 0755 where its bytes differ from the running engine's, and the timer loaded where unloaded and reloaded where loaded with a file of other bytes

## [10]-[GUEST]

From the slice of the guest under Lima alone, with its tests in `tests/src/guest.rs` and its live cases `guest_starts_under_its_home` and `lima_alone_runs_docker`:

- Amend decision [208]: runs `limactl start --name zirbana --tty=false -` with the engine's file on standard input where no guest was made, and `limactl start --tty=false zirbana` where one is stopped, on the first command of each boot that needs Docker
- Amend decision [209]: its output in `logs/zirbana.lima.log`, the rule of every job, which decisions [485] and [486] read, and `PATH` of `<folder>/bin:/usr/bin:/bin:/usr/sbin:/sbin`
- Amend decision [256], its reason: under Lima a container reached a Mac listener on `127.0.0.1` as on `0.0.0.0` through `hostResolver.hosts` (trial, 2026-11-24)
- Amend decision [440]: under the agent of `start: 'login'` the agent is booted out before any step of the guest, and the daemons' plan loads it again
- Amend decision [516], its reason: an amd64 program exits 255 with `exec format error`, and the guest registers Debian's `python3.13` handler alone
- An engine-own job is named `zirbana.<word>`: the timer `zirbana.tend` and the guest's agent `zirbana.lima`, through one function, where a consumer's daemon is named by its backend, environment, and id
- A planned restart of the guest prints `container <name>: restart` for every running container of any project before the engine's rows (decision [515])

## [11]-[DEFINITION]

From the rebuild of the definition's run, with its tests in `crates/cli/tests/emit.rs` and `packages/python/zirbana/tests`:

- Amend decision [517], appended: the folder goes, with whatever the definition wrote into it, once the run ends
- Amend decision [518]: the runtime found on `PATH`, with `NODE_OPTIONS` removed for Node and `PYTHONSAFEPATH` for Python, the one setting of each runtime that keeps its runner from reading the definition as its writer runs it, and Node's warnings, the one a `package.json` with no `type` draws included, reaching stderr as `node backend.ts` prints them
- Amend decision [520]: each runner imports the definition as a module, so `import.meta.main` is false and `__name__` is the file's stem, writing no bytecode beside it, and a throw while it evaluates is reported after stdout and stderr drain, ending with status 1: in Python as `python backend.py` reports it, through `sys.excepthook` from the writer's first frame, and in Node as `console.error` prints the error, since Node's own report of an uncaught throw stops at 64 KiB on a macOS pipe
- Amend decision [522]: the TypeScript kernel's position of a record is the first frame outside the declaring package whose file is a path, read off a stack the kernel holds behind a function, so a writer's log of the record formats none
- `research/definition-run.md` near line 170: `util.getCallSites` measured 5.7 to 40 microseconds at frame counts 3 to 10, where the file says 416.57

## [12]-[IMAGE]

From the trial of the PostgreSQL member's image, with its cases in `live-tests/tests/postgres_image_holds_its_extensions.rs` and `live-tests/tests/member_image_reaches_one_digest.rs`, nine passing on arm64 macOS on 2026-11-24:

- Amend decision [443]: the list is every name `pg_available_extension_versions` gives, 55 in the built image, since `pg_available_extensions` also gives `postgis-3`, `postgis_raster-3`, `postgis_sfcgal-3`, and `postgis_topology-3`, which no database creates; gap [04.1][05] of `research/phase-06-plan.md` counts 58
- Amend decision [482]: a container is created from `sha256:<platform manifest digest>` on the containerd image store and from `sha256:<config digest>` on the graph-driver store, each store refusing the other's text, so the pin holds both digests per platform; the pin also holds the `SOURCE_DATE_EPOCH` of its release, since a local build reaches the published digest under that epoch alone
- The pin's drafted form, one file read by `image`, `major`, and `planner::docker::part`: the two repository names at `:19`, `index sha256:<digest>`, `epoch <seconds>`, and one line per platform of its manifest digest and config digest
- `creatable(name)` over `include_str!("postgres.extensions")` replaces `UNINSTALLABLE` in `catalog`, and the resolver's test at `crates/resolver/src/parts.rs` becomes `!creatable(extension)`
- Gap [04.1][17] of `research/phase-06-plan.md`: every package of PGDG origin is pinned, the ten dependencies included, since PGDG's archive has no dated view; the archive answers HTTPS alone, so the snapshot's `ca-certificates` is installed first; Debian's snapshot date is read from the base image's own sources
- Gap [04.1][07] of `research/phase-06-plan.md` and `research/image-distribution.md` near lines 74 and 219 to 223: amd64 under emulation builds, twice to one digest in 103 to 139 s, and the four unverified items there are settled within one day
- Decision [397] against decision [482]: a quiet `/build` sends the head of its answer when the build ends, so a build from nothing passes the driver's 120 s limit under emulation, and came within 30 s of it on arm64; the trial's transport waits 600 s
- Sizes: 263 MB compressed on arm64 where the stock image is 168 MB, about 95 MB of it new to a computer that holds `postgres:19`, with PostGIS and GDAL 232 MiB of the unpacked growth
