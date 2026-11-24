# [DECISIONS_TO_WRITE]

Text that returned agents drafted for `DESIGN.md` section 16 on 2026-11-24 while another agent held that file. The directing session numbers each row after the last decision and removes it from this file.

## [01]-[IMAGES]

From the investigation of ownership and signing, with its facts in `research/image-distribution.md` sections 04 and 05:

- The member's image is signed at each release by keyless cosign, `cosign sign --recursive` on the index digest in the GitHub Container Registry, and `regctl image copy --referrers` carries the signature to Docker Hub, with no key, notation signature, or GitHub artifact attestation, amending decision [483]. Reason: Fulcio writes one certificate form for private and public repositories, and its fields add only the workflow file, ids, and visibility to what the image's name and provenance publish; a key without a log verified only under `--insecure-ignore-tlog`, notation needs a trust policy per verifier, GitHub's attestations need Enterprise Cloud, and `imagetools create` copied no signature from a registry without the referrers API
- The release workflow sets `provenance: mode=max` and `sbom: true` explicitly. Reason: `build-push-action` gives a private repository `mode=min,inline-only=true`; `mode=max` adds build arguments, the Dockerfile, and its steps, which the engine already distributes (decision [482]), and `mode=min` already names the repository, commit, and run
- The engine checks no signature or attestation and pulls and creates by the pinned platform manifest digest alone. Reason: containerd refuses bytes whose hash differs from the descriptor, the pin is part of the engine's release, and a check would add a Sigstore crate, a registry read beside Docker, and a trust root to prove what the pin proves
- The pin names `ghcr.io/bsamiee/zirbana-postgres` and `docker.io/bsamiee/zirbana-postgres`, in `postgres.pin` alone, until the owner names an organization before phase [08]. Reason: personal namespaces hold a public image of a private repository, a Docker Hub organization costs at least $30 a month, and a copy keeps every digest, so an owner change edits the pin's repository lines alone
- No application to Docker-Sponsored Open Source is made. Reason: it requires publicly accessible source, and decision [482]'s order reaches Docker Hub only when the GitHub Container Registry fails

Lines of other documents:
- `STANDARD.md` open row [174] becomes: trial [38] owes package versions pinned across two days, amd64, a create by `sha256:` on Docker's older image store, and Docker Hub's enforced window, read from the watcher's record; answered at phase [08], and the case of trial [38] before S1
- Plan gap [04.1][14] takes the first three rows above, marked `fact`; plan gap [04.1][15]'s reason "needs an OSI license the repository lacks" is false, since the license is MIT and the program wants public source; ledger concern [10] of plan section 02.2 closes as not needed
- Docker Hub's limit, measured on 2026-11-24: an anonymous address read `100;w=3600`, one pull counted per two `GET`s of a manifest, the 429 held no `retry-after`, and the account read `200;w=3600`

## [02]-[RESOLVER]

From the rebuild of the resolver and catalog, with its tests in `tests/src/placement.rs`:

- Amend decision [172]: an instance takes `keep`, and a hosted or embedded form refuses its `keep`, `on`, and `major`
- New: a second instance of one member that states no `serves` is refused at planning, naming the instance and `serves`; a share two instances' `serves` take alike is refused as `Duplicate` of that share by both; and an instance naming a shared queue takes it before one naming an app that passes it
- Amend decision [176]: a stated route at a derived route's zone, apex, and every path replaces it, and two derived routes at one address, or a derived one whose zone and subdomain another environment routes, are refused as decision [161] refuses stated ones
- Two processes of `local` that state one port are refused as `Duplicate` of that port, under decision [255], which needs no new row
- The RustFS member sets `RUSTFS_CHECK_UPDATE=false` in its container, entering with slice S3's member records
- `postgres.pin` names the stock image at the tag's digest of 2026-11-24 until slice S1 builds this repository's image, under decision [201]
- A vendor instance that states `keep` values equal to the defaults passes, since `Instance.keep` cannot tell stated from left out: for the shapes' rebuild

## [03]-[DOCKER]

From the rebuild of the Docker plan, driver, and executor, with its tests in `tests/src/docker.rs` and its live cases:

- Amend decision [214]: with `labels`, `host_config.restart_policy`, and each resource Moby's update applies at the API version the engine names cleared (`moby daemon/container/container_unix.go:244-335`), the five per-device blkio lists among the fixed until the engine names 1.55; a resource Docker fixes at create, `init` and `ulimits` among them, stays in the hash, and the image is hashed as its row writes it. Open row [173] of `STANDARD.md` then takes the image's hash to its platform manifest digest
- Amend decision [204]: with its own arguments, each quoted for a POSIX shell by `shlex`, once
- Amend decision [248]: removes by its session label and its engine's version label, containers by force with their anonymous volumes, then networks, then volumes, each object tried whatever another answered, the whole tried up to 10 times one second apart, an older daemon's refusal at once
- Amend decision [435]: a wanted container name or the project's network name held by an object without its `zirbana.project` fails `plan`, which decision [478] states for the network
- Amend decision [221]: waits on `healthy` until `within` ends, and fails at once as exited where the container stops with no restart under way
- Amend decisions [223] and [400]: the helper's image is pulled by `plan`'s `Pull` at its pin's digest
- Section 07.1: a create's warnings are printed to the engine's stderr and fail nothing
- A resource a row states and Docker holds otherwise is an update in place beside the wanted restart policy, with `MemorySwap` beside any `Memory`, and a held resource the row leaves unset stays a recreate: amend decision [218]
- A reference with neither tag nor digest pulls `latest` alone

## [04]-[DAEMONS]

From the rebuild of the daemon plan and the supervisor driver, with its tests in `tests/src/supervisor.rs` and its live cases under launchd and under systemd 255 to 262:

- Section 08.2 row [01], launchd: domain and folder for boot against login, with `RunAtLoad` always; `'manual'`: its property list sits in the engine's `daemons` folder, which no domain loads at login or boot, and a start is `bootstrap` of that path, with no `enable` or `disable`
- Section 08.2 row [01], systemd: `reenable` under `WantedBy=`, and no `[Install]` section for `'manual'`, so `reenable` leaves it unlinked; decision [480] already removes lingering
- Section 08.2 row [04], systemd: `Type=notify` with `TimeoutStartSec=60` for `'notify'`, else probed by the engine
- Section 08.2, the `KeepAlive` note: launchd's `KeepAlive` implies `RunAtLoad`, so `start: 'manual'` on a Mac keeps its list outside the folders launchd loads, and a start is `bootstrap` of that list
- Section 08.2, the start-limit note: a count includes manual starts, and the driver runs `reset-failed` before it restarts a loaded unit
- Section 08.4 row [05], which line 752 contradicts today: on launchd `bootout`, a wait of at most the job's `ExitTimeOut`, then `enable` and `bootstrap` for a list in the supervisor's folder, or `bootstrap` alone for one in the engine's; on systemd `revert`, `daemon-reload`, `reenable`, `reset-failed` where the unit is loaded, then `restart`
- Amend decision [234]: an update runs `bootout` again while it exits 0 or 36, for at most the `ExitTimeOut` its list on disk states and a second more, takes 3 and 113 as gone, then runs `bootstrap`, after `enable` for a list in the supervisor's folder
- Amend decision [235]: a unit that a drop-in under the engine's folder changes, as `systemctl edit` writes, is read as holding other bytes, and its reload runs `systemctl revert` first
- Amend decision [239]: the environment file and a property list at mode 0600, and a unit, which holds no variable, at 0644
- Amend decision [384]: a program's line break and carriage return are written as `\n` and `\r` as an argument's are, an environment value keeps them raw inside double quotes, as systemd 255 and 262 keep them, and a path or user directive doubles `%` and refuses a line break
- Amend decision [405]: from the engine's `daemons` folder on a Mac, with no `enable`
- Amend decision [430]: each change carries its scope, and a removal of the wanted daemon's own scope comes before its change, which then plans from an unloaded job
- Amend decision [431]: a `Remove` in the scope whose supervisor lists it, with no held file, and on systemd with the link `enable` made, which a dangling link would otherwise keep loaded, since `disable` of a unit whose file is gone exits 1 on systemd 255 and leaves the link
- Amend decision [228]: a container with no `zirbana.time` label, or whose sample lacks a network's received bytes, records nothing
- The `tend` timer runs at low priority: `LowPriorityIO` and `Nice` 1 on a Mac, `Nice=1` and `IOSchedulingClass=idle` on Linux
