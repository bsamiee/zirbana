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

From the rebuild of the binary's commands, with its tests in `crates/zirbana/tests` and its live cases:

- Amend decision [244]: runs its own binary again as `zirbana session serve` with null standard input, its standard output a pipe from which `attach` reads one JSON-RPC line, `listening` once it binds or the error that stopped it, reporting to `logs/session.log`
- Amend decision [245]: a second `serve` that fails the lock writes no line and exits; `attach` reads that line within 5 seconds and connects, starting `serve` again where no line came and no socket answers within those 5 seconds; a connection closed before its answer takes one more try; and `serve` removes its socket file before it exits idle
- Amend decision [490]: `plan` of a named environment prints where each thing runs as `placed` places it, `apply` of one is refused by name as an unavailable service until the machine step, and an environment the document lacks is refused naming those it holds
- `plan` installs and starts nothing: where Docker does not answer, its containers read `planned once Docker answers`, and a backend with no container starts no guest and installs no Docker (decision [208])
- A change whose files hold a `.timer` is loaded by `daemon-reload` and `enable --now` of the timer, reloaded by `restart` of it, and removed by `disable --now`, never its service, as decision [489] states, shown on systemd 255 to 262

## [08]-[PARTS]

From the rebuild of slices S3 and S4, with its tests in `tests/src/members.rs` and `tests/src/store.rs`:

- Amend decision [265]: the SeaweedFS member runs its image's `server -ip=127.0.0.1 -ip.bind=0.0.0.0 -s3 -s3.port=8333 -volume.preStopSeconds=1 -master.telemetry=false -s3.autoCreateBucket=false -s3.iam.readOnly=false`, the entrypoint's `server` case adding `-dir=/data`, `-master.volumeSizeLimitMB=1024`, and `-volume.max=0` where the command holds none (`docker/entrypoint.sh:116-122` at 4.55); `-s3.allowedOrigins` keeps its `*`, and the engine runs SeaweedFS's lifecycle pass for each instance under decision [467]. Gap [04.3][17] of `research/phase-06-plan.md` says eleven flags where eight remain
- Amend decision [456]: a wanted instance whose store record lacks a secret its member reads, while the part's volume exists, is refused, naming the instance and its volume, and nothing is drawn; with no volume, each lacked secret is drawn and every held one kept
- Amend decision [494]: the auth file holds the password in plain text, each `"` written twice (PgBouncer 1.26.1 `doc/config.md:1643`)
- New: a generated secret is named once, by `Generated` of `types` (`password`, `access-key-id`, `secret-access-key`, `key-encryption-key`); a member's data states which its containers read, the store draws and keeps each by that word in the form decision [286] gives it, and a secret word no member reads is refused where a record is read
- New: a secret printed by `Debug`, in a container's variables, an uploaded file's bytes, or a record, shows nothing, held as `secrecy`'s types
- The pins of valkey, seaweedfs, and rustfs name the GitHub Container Registry and the probe's helper names Quay, each at the digest Docker Hub holds, under decision [524]
