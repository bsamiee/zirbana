# [LIMA_ALONE]

Trial of DEC2 of the Docker access audit, run on 2026-11-24 on an Apple M4 Max Mac of 16 processors and 64 GiB under macOS 27.2.1: Lima alone, with no Colima and no `docker` client on the Mac, runs the engine's Docker, and the engine's choice between Lima alone and Colima. Every run is a case of `live-tests/tests/lima_alone_runs_docker.rs`, named below by its function. Sources are `lima` at `lima-vm/lima@v2.3.0` (commit `800a96b`, Lima's newest on 2026-11-24), `colima` at `abiosoft/colima@v0.10.3`, and `install.sh` at `docker/docker-install@8ad27bd`. About twenty agents shared the Mac, its load averages ran 15 to 204, and each time is a range across runs.

## [01]-[CASE]

Each case fetches `limactl` at `lima.pin` through `zirbana_drivers::fetch::installed` and Docker's install script through `fetched` with its SHA-256 checked, into a home of its own under `/tmp`, with `LIMA_HOME` at `.zirbana/lima` of that home:
- Guest `zirbana-trial-lima` runs at 2 processors and 2 GiB, one guest at a time under nextest group `lima`
- Lima's cache under `~/Library/Caches/lima` held Ubuntu 26.10's server image from `docker_installs_on_linux`, and the image cases set `HOME` to the case's home, so their images arrived cold
- Each case deletes its guest on every path out, and boots its agent out first, its property list in the home
- Owner's Colima profile, `~/.lima`, `~/.docker`, `~/Library/LaunchAgents`, and launchd's jobs read the same before and after every run

Engine's file of the guest, which `engine_written` gives as JSON that Lima reads as YAML:
- `base` names Lima's own image template, and `images` stated in the file come first of the merged images (`pkg/limatmpl/embed.go:201-249`)
- `cpus`, and `memory` as a string of bytes, parsed by `units.RAMInBytes` (`pkg/limayaml/validate.go:112-116`)
- No `mounts` and no containerd
- `data` provision places install script's bytes at `/usr/local/lib/zirbana/install.sh`
- `system` provision runs that script with `--version {{.Param.release}}` on each boot where `dpkg-query` reads `docker-ce` at another release
- `yq` provision sets `SocketUser` of `docker.socket` to the guest's user, as `templates/docker-rootful.yaml:35-38` does
- `portForwards` rule forwards `/var/run/docker.sock` to `{{.Dir}}/sock/docker.sock` (`templates/docker-rootful.yaml:62-64`)

## [02]-[DOCKER]

Lima's own template and the engine's file, each started from Ubuntu 26.10's cached server image (`lima_s_own_docker_template_answers_the_engine_with_the_release_docker_serves_that_day`, `the_pinned_release_answers_the_engine_and_a_published_port_answers_on_the_mac`):

| [INDEX] | [ROUTE]                    | [INSTALLS]                          | [DOCKER] | [FIRST_START] |
| :-----: | :------------------------- | :---------------------------------- | :------- | :------------ |
|  [01]   | Lima's `docker-rootful`    | `curl -fsSL https://get.docker.com` | 29.10.1  | 41 to 272 s   |
|  [02]   | Engine's file              | Pinned script at its pinned release | 29.10.0  | 40 to 273 s   |
|  [03]   | Colima 0.10.3, landed case | Docker in Colima's own image        | 29.5.2   | About 30 s    |

- Lima's template installs Docker's newest release with no pin (`templates/docker-rootful.yaml:28-38`), and Docker released 29.10.1 at 21:49 UTC during the trial
- `zirbana_drivers::docker::reached` answered at the forwarded socket through the engine's API 1.53, the daemon serving up to 1.57
- Container publishing port 80 answered on the Mac at `127.0.0.1` 1.6 to 6 s after it started
- Published ports read nothing at the Mac's own address on `en0` in each image case
- Lima forwards a guest port to `127.0.0.1` unless a rule states `hostIP` (`templates/default.yaml:543-590`), where Colima's rules open `0.0.0.0`
- `limactl list --json` lists no mount of the engine's file
- `~/.docker` holds no context Lima wrote, and Lima needs no `docker` client on the Mac
- Docker 29.10.1 fixes CVE-2026-135844, unbounded reads of user, group, and ID mapping files, with API 1.57 unchanged (its release notes)
- Docker 29.10.1 fixes CVE-2026-135124, a container making a read-only bind mount writable during `docker cp`
- Docker 29.10.1 fixes its default AppArmor profile, which blocked signals between processes of one container on recent Ubuntu

## [03]-[SIZE_AND_RELEASE]

`a_guest_resized_and_raised_by_its_file_keeps_its_volume_and_image` started a guest at Docker 29.9.3 and 2 GiB, made a volume and pulled an image, then changed its file:
- `limactl list --json` reports `cpus`, `memory`, and `disk` in the bytes the file states, running and stopped alike (`pkg/store/instance.go:130-138`), where `colima status` exits 1 for a stopped profile
- Apple's Virtualization framework refused 2147483649 and 2000000000 bytes with "“memorySize” is not a multiple of 1 megabyte"
- Lima passes the file's bytes to Apple as stated (`pkg/driver/vz/vm_darwin.go:379-388`)
- Lima kept the refused value in the file and left the guest stopped, and the host agent writes Apple's reason after `limactl start` returns
- `limactl edit` refuses a running guest (`cmd/limactl/edit.go:68-70`)
- One `limactl edit --set` of `cpus`, `memory` (1610612736), and `param.release` (29.10.0), then `limactl start`, restarted the guest in 37.6 to 55.0 s
- Restarted guest listed 1 processor and 1610612736 bytes, and Docker inside read 1 processor and 1515491328 bytes
- Volume and image made before the change were there after it
- Provision raised Docker to 29.10.0 in place, since cloud-init runs Lima's provisions on every boot
- Docker's repository for Ubuntu 26.10 holds 29.9.1 to 29.10.1, each serving the engine's API 1.53
- Guests run only a release some engine pinned, and none refuses the engine
- Pinned script sleeps 20 seconds before it installs over a `docker` command already present (`install.sh:454-469`)

## [04]-[STARTS_AT_ONCE]

`two_starts_at_once_leave_one_host_agent_and_one_start_that_does_not_end_well` ran a pair of `limactl start` of one stopped guest at once, as did a run by hand:
- Lima's pid file of the host agent kept one guest of one name, the second host agent ending with "another hostagent may already be running"
- One start exited 1 within a second, while the guest came up
- Other start waited past 120 seconds after the guest answered
- Second start deleted and made again the host agent's log that the first start was reading
- Later `limactl stop` of that guest by hand waited its full 3 minutes 10 seconds (`pkg/instance/stop.go:56`)

## [05]-[AGENT]

`limactl start --foreground` executes the host agent in its own process (`pkg/instance/start_unix.go:20-50`), and the `vz` driver runs the guest inside that process. `limactl start` with no `--foreground` starts the host agent under `Setpgid` in no new session and returns once the guest is ready (`pkg/instance/start.go:298-317`, `pkg/executil/opts_others.go:12-15`). Launchd kills a job's process group when the job dies, which `AbandonProcessGroup` disables (`launchd.plist(5)`), and the host agent holds a process group of its own. A start that finds the guest running exits 0 (`cmd/limactl/start.go:626-630`). The host agent takes `SIGINT` and `SIGTERM` as a stop of its guest (`cmd/limactl/hostagent.go:82`), and the `vz` driver waits 30 seconds for the guest to shut itself down (`pkg/driver/vz/vz_driver_darwin.go:535-566`).

What each event left, under the property list `property_list` writes for the daemon `lima` of backend `zirbana-trial-lima`, `ExitTimeOut` at the 10 seconds `keep.stop.within` defaults to (`a_killed_agent_s_guest_is_booted_again_by_its_relaunch`, `an_agent_of_plain_starts_leaves_its_guest_to_its_own_host_agent_and_a_planned_stop_shuts_it_down_in_order`):

| [INDEX] | [AGENT_RUNS]                                  | [EVENT]                         | [GUEST_BOOT]                       | [VOLUME_OF_1_S] |
| :-----: | :-------------------------------------------- | :------------------------------ | :--------------------------------- | :-------------- |
|  [01]   | `limactl start --foreground`, `KeepAlive` off | `launchctl kill SIGKILL`        | New, back in 10.3 to 20.1 s        | Lost, by hand   |
|  [02]   | `limactl start --foreground`, `KeepAlive` off | `bootout`                       | Cut at `ExitTimeOut`, 10.5 to 11 s | Not read        |
|  [03]   | `limactl start`, `restart: 'always'`          | `launchctl kill SIGKILL` of run | Kept, same host agent              | Kept            |
|  [04]   | `limactl start`, `restart: 'always'`          | `kill -KILL` of host agent      | New, back in 19.3 to 21.0 s        | Lost            |
|  [05]   | `limactl start`, `restart: 'always'`          | `bootout`                       | Kept, same host agent              | Kept            |

- Row [02]'s host agent wrote `Received SIGTERM` and `Shutting down VZ` and never `vm state change: stopped`, so launchd's `SIGKILL` cut the guest
- Row [04]'s journal of the boot before ended with Docker's start and a `sudo` session, with no shutdown
- Host agent's death ends a Colima guest the same way, since Colima runs the same host agent
- `limactl stop` took 1.6 to 2.6 s, and `ha.stderr.log` held `vm state change: stopped`
- `journalctl --boot=-1` of the next boot ended with `Received SIGTERM from PID 1 (systemd-shutdow)` and `Journal stopped`
- Reload by `bootout`, `limactl stop`, `limactl edit`, and `bootstrap` started the guest at its edited size with its volumes

## [06]-[IMAGES]

`a_smaller_image_gives_the_pinned_release_with_its_ports_on_loopback_alone`, each image fetched cold into the case's own cache, each guest under `vz` with no mount, Docker 29.10.0, and its published port answering on `127.0.0.1` alone:

| [INDEX] | [IMAGE]                                 | [BYTES]   | [FIRST_START] | [BASE]                          |
| :-----: | :-------------------------------------- | :-------- | :------------ | :------------------------------ |
|  [01]   | Debian 13 `genericcloud`, 20261103-2651 | 337641472 | 204 s         | `template:_images/debian-13`    |
|  [02]   | Ubuntu 26.04 minimal, 20261105          | 402980864 | 316 s         | `template:_images/ubuntu-26.04` |
|  [03]   | Ubuntu 26.10 minimal, 20261019          | 413138944 | 135 s         | `template:_images/ubuntu-26.10` |
|  [04]   | Ubuntu 26.04 server, `docker-rootful`   | 940373504 | Not run cold  | `template:_images/ubuntu-lts`   |
|  [05]   | Ubuntu 26.10 server                     | 976734208 | Not run cold  | `template:_images/ubuntu-26.10` |
|  [06]   | Colima 0.10.3's Docker image            | 332354401 | 30 s, cached  | Colima's own                    |

- First starts include the download and ran at load averages of 97 to 204
- Docker's repository holds 29.10.0 and 29.10.1 for Ubuntu 26.04 and 26.10 and Debian 13, on arm64 and amd64 alike
- Pinned script installs on Debian `trixie` and on Ubuntu 26.04 and 26.10
- Engine pins Debian 13, smallest by 65 MB, in Lima's template form:

```yaml
images:
- location: "https://cloud.debian.org/images/cloud/trixie/20261103-2651/debian-13-genericcloud-amd64-20261103-2651.qcow2"
  arch: "x86_64"
  digest: "sha512:d25999de0770d4cde1be72c299ba3ad94eac7ea8fd4d18f8cc86c69df69337e2e8a91d64465a9bfd8f2a78c566fcbcb0842eacc91c09efdef72d719d9f13b535"
- location: "https://cloud.debian.org/images/cloud/trixie/20261103-2651/debian-13-genericcloud-arm64-20261103-2651.qcow2"
  arch: "aarch64"
  digest: "sha512:5d3ecec46fd29605db4084388a1e2eb82fd19a80202898f962840ea73793261de721e505e3877c829ae86c37fdd2f6c205b0b3b1337a89d0d4b98d9081adc0c2"
```

## [07]-[SOCKET_PATHS]

Lima refuses to create a guest when `<LIMA_HOME>/<name>/ssh.sock.1234567890123456` reaches 104 bytes, and it reads `LIMA_HOME` through its links before that check (`pkg/instance/create.go:41-46`, `pkg/limatype/filenames/filenames.go:102-110`, `pkg/limatype/dirnames/dirnames.go:25-46`). A home is a folder under `/private/tmp` padded to its length, and `limactl create` ran under each layout (`a_home_passes_lima_s_socket_check_by_the_length_of_its_guest_s_folder`):

| [INDEX] | [LIMA_HOME]                   | [GUEST]   | [41_BYTES] | [68_BYTES] | [100_BYTES] | [LONGEST_HOME] |
| :-----: | :---------------------------- | :-------- | :--------- | :--------- | :---------- | :------------- |
|  [01]   | `<home>/.zirbana/lima`        | `zirbana` | Created    | Refused    | Refused     | 55 bytes       |
|  [02]   | `<home>/.zirbana/lima`        | `zb`      | Created    | Refused    | Refused     | 60 bytes       |
|  [03]   | Short folder outside the home | `zirbana` | Created    | Created    | Created     | Any            |
|  [04]   | Short link to row [01]'s      | `zb`      | Not run    | Not run    | Refused     | As row [02]    |

- Homes of 55 bytes under row [01] and 60 under row [02] were created, and 56 and 61 refused
- Homes under `/tmp` are read as `/private/tmp`, 8 bytes longer
- `/Users/<name>` homes of ordinary length fit row [01], and a short folder outside the home needs a persistent path every user can write
- Engine takes row [01] and refuses at planning a Mac home past 55 bytes

## [08]-[COLIMA_BEHAVIORS]

Each behavior of Colima the landed code or a decision reads, and what Lima alone gives in its place:

| [INDEX] | [COLIMA]                                  | [LIMA_ALONE]                                         |
| :-----: | :---------------------------------------- | :--------------------------------------------------- |
|  [01]   | `colima`, `lima`, `docker` client fetched | `limactl` fetched alone                              |
|  [02]   | Docker context in `DOCKER_CONFIG`         | No context written, no `DOCKER_CONFIG`               |
|  [03]   | `--mount none`                            | File states no mount                                 |
|  [04]   | `--activate=false`                        | Nothing to set                                       |
|  [05]   | `--memory` as GiB                         | Bytes, rounded down to whole MiB                     |
|  [06]   | `colima status --json`, exit 1 stopped    | `limactl list --json`, running or stopped            |
|  [07]   | Docker of Colima's image, 29.5.2          | Pinned release through the pinned script             |
|  [08]   | `colima delete` keeping data, then start  | `param.release` edit and restart, raising in place   |
|  [09]   | Saved `colima.yaml`, stop then start      | `limactl edit` of a stopped guest, then start        |
|  [10]   | Agent `colima start --foreground`         | Agent `limactl start`, `KeepAlive` true              |
|  [11]   | Ports on the Mac's `0.0.0.0`              | Ports on `127.0.0.1` alone                           |
|  [12]   | `--binfmt` true, QEMU for `386` and amd64 | No handler for an amd64 program, Rosetta off         |
|  [13]   | Image of 332354401 bytes with Docker      | Debian 13 of 337641472 bytes, then Docker's packages |
|  [14]   | `host.docker.internal` names the Mac      | Mapped to `host.lima.internal` in the file           |

- Colima 0.10.3 runs its own image's `binfmt --install 386,amd64` where `--binfmt` holds its default true (`cmd/start.go:238`, `environment/vm/lima/lima.go:310-319`, `core/core.go:24-43`)
- Lima registers Rosetta's handler alone, where `vmOpts.vz.rosetta.enabled` and `binfmt` hold their default false (`templates/default.yaml:426-433`, `pkg/cidata/cidata.TEMPLATE.d/user-data:23-26`), and the engine's file installs no emulator
- `engine_binary_arrives` ignores its x64 case for Colima's Rosetta, which neither route gives today

## [09]-[CODE_EFFECT]

What Lima alone changes in code at `HEAD`:
- Goes: `crates/drivers/src/docker/colima.pin` and `docker.pin`, `Packed::Member` of `crates/drivers/src/fetch.rs`, the GiB text of `crates/planner/src/colima.rs:61-64`, `Invocation`'s `COLIMA_HOME` and `DOCKER_CONFIG`, `Guest::Replace`, and `Observed::Outdated` with its ping
- Rewritten: `crates/planner/src/colima.rs` (125 lines) as the guest's file and steps, `crates/drivers/src/docker/colima.rs` (133 lines) as `limactl` calls, `tests/src/colima.rs` (340 lines), and `endpoint` of `crates/planner/src/access.rs`
- Added: one render of the guest's file in `planner`, with the install script's bytes as its input, and a refusal of a Mac home past 55 bytes
- Stays: `lima.pin`, the archive unpacked whole, `mebibytes`, `pinned`, and the start lock

## [10]-[SLICE]

Slice a front agent builds, its names taking the word for what each is, the guest:

| [INDEX] | [NAME_AT_HEAD]                          | [NAME_AFTER]                     |
| :-----: | :-------------------------------------- | :------------------------------- |
|  [01]   | Module `colima` of `planner`, `drivers` | Module `guest`                   |
|  [02]   | `colima.rs`, `tests/src/colima.rs`      | `guest.rs`, `tests/src/guest.rs` |
|  [03]   | `PROFILE`, `STATUS`                     | `NAME` (`zirbana`), `LISTED`     |
|  [04]   | Function `colima` of the driver         | Function `limactl`               |
|  [05]   | `colima/start.lock`                     | `lima/start.lock`                |
|  [06]   | Agent `zirbana.colima`, `colima.log`    | Agent `zirbana.lima`, `lima.log` |
|  [07]   | `colima_starts_under_its_home.rs`       | `guest_starts_under_its_home.rs` |

Tests that fail first, each in `tests/src/guest.rs` or `tests/src/access.rs` against `HEAD`:
1. Guest's file states 2147483649 bytes asked as 2147483648, with no GiB text, and every processor and half the memory where `docker` states neither
2. Guest's file names Debian 13 at its digest per architecture, no mount, the release `param` at `access::RELEASE`, and the socket forward
3. Guest's file maps `host.docker.internal` to `host.lima.internal` through `hostResolver.hosts` (decision [256])
4. Stopped guest's `limactl list --json` with another `cpus` is `Guest::Restart`, and a file at another release is `Guest::Restart`
5. Steps of `Guest::Restart` are `stop zirbana`, `edit zirbana --set ...`, and `start zirbana`, under `LIMA_HOME` with no `env_remove`
6. `endpoint(Os::Macos, folder)` is `lima/zirbana/sock/docker.sock`, and `RELEASE` is 29.10.1
7. Mac home of 56 bytes is refused at planning, and one of 55 plans
8. Agent's property list runs `limactl start --tty=false zirbana` with `KeepAlive` true and no `--foreground`

Files in order:
1. `crates/planner/src/guest.rs` with `tests/src/guest.rs`, and `access.rs` with `tests/src/access.rs`
2. `crates/drivers/src/docker/guest.rs`, and `colima.pin` and `docker.pin` deleted
3. `live-tests/tests/guest_starts_under_its_home.rs`, rewritten from `colima_starts_under_its_home.rs`: its stand-in, lock, and observation cases run a stand-in `limactl`, and its fetch cases read `lima.pin`
4. `crates/planner/src/supervisor.rs` and `tests/src/supervisor.rs` for the agent, the slice decision [209] holds owed
5. `live-tests/tests/local_runs_unchanged.rs`, whose drop deletes the guest by `limactl delete --force zirbana`, and the doc comments of the other live cases naming Colima

Live cases:
- `lima_alone_runs_docker.rs` replaces `colima_under_launchd.rs`: its agent cases run the journey of trial [18] on both forms
- `colima_starts_under_its_home.rs` is rewritten, since `lima_alone_runs_docker.rs` drives `limactl` directly and never the driver

What waits on files a rebuild of the binary's commands holds:
- `crates/drivers/src/fetch.rs` loses `Packed::Member` once that rebuild lands
- `crates/planner/src/plan.rs` loses its `Guest::Replace` arm, and `crates/zirbana/src/commands/plan.rs`, `apply.rs`, and `main.rs` call `guest` in place of `colima`
- Module rename lands with those callers in one commit, and steps 1 and 2 above start once that rebuild lands

## [11]-[UNVERIFIED]

- Restart of the Mac, sleep, and wake under the agent of plain starts, settled by the manual steps of `colima_under_launchd.rs` with `limactl` in place of `colima`
- Intel Mac, settled by the same cases on one x86_64 Mac
- Cold first start at low load, settled by the image case on an idle Mac
- Image built for amd64 in the guest, settled by `docker run --platform linux/amd64` of a small image under the engine's file, with and without Debian's `qemu-user-binfmt`
- `host.docker.internal` reaching a Mac process under the engine's file with `hostResolver.hosts`, settled by a container's `curl` to a listener on the Mac
- Launchd's rerun every 10 seconds of a `limactl start` that exits 0, its cost read over an hour of `ps` samples
- Guest made by an older engine's file that names a release Docker's repository no longer holds for its system
