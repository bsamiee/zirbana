# [DOCKER_ACCESS]

Facts on how the engine comes to hold a Docker it can reach on a Linux developer computer with none, and as which user it reaches Docker on a deployed machine, read on 2026-11-24. It covers rootful Docker with the `docker` group, rootless Docker, a Linux guest through Colima or Lima, a Docker a computer already has, no install, and the socket over SSH, each read from source and tried on real Linux. It extends `research/this-computer.md` sections 04, 05, 11 [07] to [09], and 12 [18], and repeats none of them. Spec lines are `FILE:line`, where `SHAPE`, `DESIGN`, `BRIEF`, `ARCH`, and `STANDARD` are the files of `docs`. Sources outside the repository are `<owner>/<repo>@<tag>:<path>:<line>`, and the short names are:
- `install.sh` and `rootless.sh`: `get.docker.com` and `get.docker.com/rootless` on 2026-11-24, both carrying `SCRIPT_COMMIT_SHA` `8ad27bd` of `docker/docker-install`
- `setuptool` and `launcher`: `dockerd-rootless-setuptool.sh` and `dockerd-rootless.sh` of Docker 29.10.0, from `docker-rootless-extras-29.10.0.tgz`
- `docs`: `docker/docs` at `81ece3a` of 2026-11-23, paths under `content/manuals/`
- `moby`, `cli`: `moby/moby` at `docker-v29.10.0` and `docker/cli` at `v29.10.0`
- `systemd`: `systemd/systemd` at `v262.2`
- `T1` to `T9`: trials of section 02, each on Lima 2.3.0 guests of Ubuntu 26.10 (kernel 7.3.0, systemd 261.3, OpenSSH 10.5p1, cgroup v2) on an Apple M4 Max with nested virtualization

Peers were read at their newest tags by research agents, and the doc pages of Rancher Desktop and Docker Desktop from their source repositories. This file records facts and decides nothing: no row picks an arrangement, closes `STANDARD.md` section 08 row [22], or proposes a type.

## [01]-[LINES_AT_ISSUE]

| [INDEX] | [LINE]           | [SAYS]                                                                                                             |
| :-----: | :--------------- | :----------------------------------------------------------------------------------------------------------------- |
|  [01]   | BRIEF:251        | On a Linux developer computer with no Docker the engine installs it with Docker's own script, asking for sudo once |
|  [02]   | DESIGN 07.1      | Same, as a rule of section 07.1                                                                                    |
|  [03]   | DESIGN 07.2      | Docker reaches a machine by the convenience script at a pinned version, as Kamal, Coolify, Dokploy, and Uncloud do |
|  [04]   | DESIGN 07.2      | `ssh({ host, user })` requires a user with passwordless sudo, since the baseline writes system units               |
|  [05]   | DESIGN 07.1 [01] | The Linux endpoint is `unix:///var/run/docker.sock`                                                                |
|  [06]   | SHAPE:264, 267   | Docker works on Linux with no `local` row, and the `user` of `ssh` holds passwordless sudo                         |
|  [07]   | STANDARD:189     | Open row [22]: the script adds no user to the `docker` group, so "sudo once" does not reach the socket             |
|  [08]   | DESIGN 07.2      | One reverse proxy instance holds a machine's ports 80 and 443                                                      |
|  [09]   | DESIGN 08.3 [07] | A daemon's `limits` hold `memory` and `cpus`, and section 07.1 row [04] gives containers limits by default         |

## [02]-[TRIALS]

| [INDEX] | [TRIAL]                  | [WHAT_RAN]                                                                                                             | [RESULT]                                                                                                        |
| :-----: | :----------------------- | :--------------------------------------------------------------------------------------------------------------------- | :-------------------------------------------------------------------------------------------------------------- |
|  [01]   | Rootful install          | `sh install.sh --version 29.10.0` as a user with passwordless sudo                                                     | 52 s; socket `srw-rw---- root docker`; user in no new group; `docker version` denied                            |
|  [02]   | Group, when it applies   | `sudo usermod -aG docker $USER`, then the same shell, `sg`, `sudo -u $USER`, a multiplexed SSH, and a new SSH          | Section 03.2                                                                                                    |
|  [03]   | Socket stream over SSH   | `ssh -O forward -L <sock>:/var/run/docker.sock` on a connection opened before `usermod`, and on one opened after       | Old connection refused, `sshd-session: connect to /var/run/docker.sock ... Permission denied`; new one `200 OK` |
|  [04]   | Socket owned by the user | Drop-in `[Socket] SocketUser=<user>` under `/etc/systemd/system/docker.socket.d/`, restart of `docker.socket`          | Socket `<user>:docker`, and a shell started before it reaches Docker                                            |
|  [05]   | Sudo on an exec channel  | `printf 'GET /_ping ...' \| ssh <host> 'sudo -n docker system dial-stdio'` from a user outside the group               | `HTTP/1.0 200 OK`                                                                                               |
|  [06]   | Rootless install         | `sh rootless.sh` as a plain user on a fresh guest, each refusal met with the root step it printed                      | Section 04.1                                                                                                    |
|  [07]   | Rootful against rootless | One probe script against each daemon, run as its user                                                                  | Section 04.3                                                                                                    |
|  [08]   | Rootless at boot         | `--restart always` container, linger off, guest stopped and started, `journalctl -b`                                   | `user@501.service` started 0.1 s after the first SSH session opened, and not before                             |
|  [09]   | Colima on a Linux host   | `colima-Linux-aarch64` 0.10.3, Lima 2.3.0, static `docker` 29.10.0, in a guest with `/dev/kvm`, as a user without sudo | Section 05.1                                                                                                    |

## [03]-[ROOTFUL]

### [03.1]-[THE_PRIVILEGED_STEP]

What Docker's install script does beyond `research/this-computer.md` section 04:

| [INDEX] | [SUBJECT]            | [FACT]                                                                                                                            | [SOURCE]                                           |
| :-----: | :------------------- | :-------------------------------------------------------------------------------------------------------------------------------- | :------------------------------------------------- |
|  [01]   | Elevation            | Not root: every command runs through `sudo -E sh -c`, else `su -c`, else exits                                                    | `install.sh:472-487`                               |
|  [02]   | One password         | Commands share sudo's timestamp, so one password serves a run shorter than sudo's `timestamp_timeout`                             | `install.sh:477`, T1                               |
|  [03]   | Distributions        | `ubuntu`, `debian`, `raspbian`, `centos`, `rhel`, `fedora`, `alma`, `rocky`, `oracle`; any other exits "Unsupported distribution" | `install.sh:509-562`, `:593`, `:680-813`           |
|  [04]   | What stays           | An apt or dnf repository file and Docker's signing key, so a later system upgrade raises Docker                                   | `install.sh:601-612`                               |
|  [05]   | No hold              | No `apt-mark hold`, preference, or `versionlock` is written; `apt-mark showhold` printed nothing after a pinned install           | `install.sh`, searched; T1                         |
|  [06]   | Packages             | `docker-ce`, `docker-ce-cli`, `containerd.io`, compose, buildx, model plugin, and `docker-ce-rootless-extras`                     | `install.sh:650-663`                               |
|  [07]   | Existing `docker`    | Warns and sleeps 20 s, then installs over it                                                                                      | `install.sh:454-470`                               |
|  [08]   | Socket unit          | `docker.socket` holds `/run/docker.sock` at `SocketMode=0660`, `SocketUser=root`, `SocketGroup=docker`                            | `moby contrib/init/systemd/docker.socket:7-10`     |
|  [09]   | Daemon flag          | `-G, --group` names the socket's group, `docker` by default                                                                       | `moby daemon/command/config_unix.go:20`            |
|  [10]   | Docker's guidance    | Create the group, `usermod -aG docker $USER`, "log out and log back in", or `newgrp docker`, and a VM "may" need a restart        | `docs engine/install/linux-postinstall.md:53-70`   |
|  [11]   | Group password route | Keep the user out, set a group password, and start a Docker shell with `newgrp`                                                   | `docs engine/install/linux-postinstall.md:106-128` |

### [03.2]-[WHEN_MEMBERSHIP_APPLIES]

A process holds the groups its login gave it, and `usermod` changes `/etc/group` alone (T2, T3):

| [INDEX] | [PROCESS]                                                           | [REACHES_THE_SOCKET] | [NOTE]                                                |
| :-----: | :------------------------------------------------------------------ | :------------------- | :---------------------------------------------------- |
|  [01]   | Shell that ran `usermod`, and its children                          | No                   | `id -nG` lacks `docker`                               |
|  [02]   | `sg docker -c '<command>'` from that shell                          | Yes                  | No password, since the user is now a member           |
|  [03]   | `sg docker -c 'docker system dial-stdio'` as a stream               | Yes                  | `_ping` answered `200 OK`                             |
|  [04]   | `sudo -u $USER <command>`                                           | Yes                  | `initgroups` reads `/etc/group` again, and needs sudo |
|  [05]   | New SSH channel on a multiplexed connection opened before `usermod` | No                   | ControlMaster keeps the old session                   |
|  [06]   | `direct-streamlocal` channel on a connection opened before it       | No                   | sshd opens the socket as the session, refused         |
|  [07]   | New SSH connection                                                  | Yes                  | A new login, no restart of the guest                  |
|  [08]   | Socket owned by the user through `SocketUser=`                      | Yes, at once         | T4: no group change, one user alone                   |

- `sg` belongs to `util-linux-extra` on Ubuntu 26.10 (`dpkg -S /usr/bin/sg`)
- A graphical login keeps its groups until its user logs out, since terminals inherit them; no trial ran a desktop session
- Lima's `docker-rootful` template takes route [08]: it sets `SocketUser` of `docker.socket` to the guest user (`lima-vm/lima@v2.3.0:templates/docker-rootful.yaml:36-38`)

### [03.3]-[ROOT_EQUIVALENCE]

| [INDEX] | [FACT]                                                                                                               | [SOURCE]                                                 |
| :-----: | :------------------------------------------------------------------------------------------------------------------- | :------------------------------------------------------- |
|  [01]   | "The `docker` group grants root-level privileges to the user"                                                        | `docs engine/install/linux-postinstall.md:37`            |
|  [02]   | A group password "doesn't reduce the root-level privileges granted after access is authorized"                       | `docs engine/install/linux-postinstall.md:115`           |
|  [03]   | Only trusted users control the daemon, since a container can mount the host's `/` at `/host`                         | `docs engine/security/_index.md:89-98`                   |
|  [04]   | The install script closes with "Access to the remote API on a privileged Docker daemon is equivalent to root access" | `install.sh:382-384`                                     |
|  [05]   | Rootless or a virtual machine is Docker's stated route to stronger isolation                                         | `docs engine/install/linux-postinstall.md:43-44`, `:121` |

## [04]-[ROOTLESS]

### [04.1]-[SETUP]

Steps on a fresh Ubuntu 26.10 guest (T6), in the order the scripts refused:

| [INDEX] | [STEP]                                                                                 | [AS] | [WHY]                                                                                                                               | [SOURCE]                                                                                                     |
| :-----: | :------------------------------------------------------------------------------------- | :--- | :---------------------------------------------------------------------------------------------------------------------------------- | :----------------------------------------------------------------------------------------------------------- |
|  [01]   | `apt-get install uidmap`                                                               | Root | `newuidmap` and `newgidmap` absent from the cloud image                                                                             | `rootless.sh:145-155`, T6                                                                                    |
|  [02]   | `modprobe nf_tables`                                                                   | Root | Module not loaded; `SKIP_IPTABLES=1` or `--skip-iptables` passes `--iptables=false` instead                                         | `setuptool:152-213`, T6                                                                                      |
|  [03]   | `<user>:100000:65536` into `/etc/subuid` and `/etc/subgid`                             | Root | The guest's user had no range, though `login.defs` sets `SUB_UID_COUNT 65536`                                                       | `rootless.sh:230-241`, T6                                                                                    |
|  [04]   | AppArmor profile for `~/bin/rootlesskit`, then `systemctl restart apparmor`            | Root | `kernel.apparmor_restrict_unprivileged_userns = 1`; Ubuntu's profile covers `/usr/bin/rootlesskit` alone                            | `/etc/apparmor.d/rootlesskit`, `docs engine/security/rootless/troubleshoot.md:14-43`, T6                     |
|  [05]   | Download of `docker-29.10.0.tgz` and `docker-rootless-extras-29.10.0.tgz` into `~/bin` | User | Static binaries, each with a `.sha256` beside it at `download.docker.com/linux/static/stable/<arch>/`                               | `rootless.sh:259-277`, T6                                                                                    |
|  [06]   | `dockerd-rootless-setuptool.sh install`                                                | User | Writes `~/.config/systemd/user/docker.service`, enables it, creates context `rootless`, and runs `docker context use rootless`      | `setuptool:330-392`, `:450-458`, T6                                                                          |
|  [07]   | `loginctl enable-linger`                                                               | User | polkit's `set-self-linger` is `allow_any yes` upstream, and it ran without sudo; Docker's pages write `sudo loginctl enable-linger` | `systemd src/login/org.freedesktop.login1.policy:127-133`, `docs engine/security/rootless/tips.md:23-27`, T6 |
|  [08]   | `Delegate=cpu cpuset io memory pids` drop-in for `user@.service`                       | Root | Only for `cpuset` and `io` on systemd 261, which delegates `cpu memory pids` by itself                                              | `docs engine/security/rootless/tips.md:148-176`, T7                                                          |
|  [09]   | `net.ipv4.ip_unprivileged_port_start`, or `CAP_NET_BIND_SERVICE` on `rootlesskit`      | Root | Only to publish a port under 1024                                                                                                   | `docs engine/security/rootless/tips.md:125-136`, T7                                                          |

- `rootless.sh` pins Docker by its own commit, as `STABLE_LATEST="29.10.0"`, and takes no `--version` (`rootless.sh:23-35`)
- Both scripts refuse root, and refuse while a writable `/var/run/docker.sock` exists unless forced (`rootless.sh:92-115`, `setuptool:55-95`)
- Installing `docker-ce-rootless-extras` from the repository places `rootlesskit` under `/usr/bin`, where Ubuntu's profile already applies (`docs engine/security/rootless/troubleshoot.md:16-20`)
- A system-wide unit of rootless Docker "is not supported, even with the `User=` directive" (`docs engine/security/rootless/tips.md:30-31`)
- Over SSH, a rootless daemon is reached when `DOCKER_HOST` is set on the remote (`docs engine/security/rootless/tips.md:107-116`)

### [04.2]-[WHERE_IT_SITS]

| [INDEX] | [THING]           | [ROOTFUL]                                             | [ROOTLESS]                                                                               | [SOURCE]                                       |
| :-----: | :---------------- | :---------------------------------------------------- | :--------------------------------------------------------------------------------------- | :--------------------------------------------- |
|  [01]   | Socket            | `/run/docker.sock`                                    | `$XDG_RUNTIME_DIR/docker.sock`, mode `srw-rw---T`, owned by the user                     | T1, T6                                         |
|  [02]   | Data              | `/var/lib/docker`                                     | `~/.local/share/docker`, never on NFS                                                    | T7, `docs engine/security/rootless/tips.md:53` |
|  [03]   | Supervisor        | System `docker.service`, boot                         | User `docker.service`, `Type=notify`, `Delegate=yes`, `KillMode=mixed`, `default.target` | T6                                             |
|  [04]   | Start at boot     | Always                                                | Only with lingering; without it the user manager starts at the first login               | T8, `systemd man/loginctl.xml:189-195`         |
|  [05]   | `SecurityOptions` | `name=apparmor`, `name=seccomp`, `name=cgroupns`      | `name=seccomp`, `name=rootless`, `name=cgroupns`                                         | `moby daemon/info.go:219-220`, T7              |
|  [06]   | Network driver    | Bridge, `iptables`                                    | RootlessKit 3.3.0: `slirp4netns`, else `pasta`, else `vpnkit`, else `gvisor-tap-vsock`   | `launcher:13-18`, `:122-146`                   |
|  [07]   | Port driver       | `docker-proxy` and `iptables`                         | `builtin`, or `implicit` under `pasta`                                                   | `launcher:17-18`                               |
|  [08]   | Host loopback     | Reached through `host-gateway` when a server binds it | Refused: `DOCKERD_ROOTLESS_ROOTLESSKIT_DISABLE_HOST_LOOPBACK` defaults to true           | `launcher:23-24`, `:170-171`                   |

### [04.3]-[BEHAVIOR_AGAINST_ROOTFUL]

One probe against each daemon (T7), both Docker 29.10.0 on the same kernel; the rootless daemon ran `gvisor-tap-vsock` unless a row names `pasta`:

| [INDEX] | [BEHAVIOR]                                            | [ROOTFUL]                        | [ROOTLESS]                                                                       |
| :-----: | :---------------------------------------------------- | :------------------------------- | :------------------------------------------------------------------------------- |
|  [01]   | `-p 80:8080`                                          | Runs                             | Refused: "cannot expose privileged port 80 ... (currently 1024)"                 |
|  [02]   | `-p 8080:8080` from the host                          | Reached                          | Reached                                                                          |
|  [03]   | `--memory 64m --cpus 0.5 --pids-limit 50`             | `67108864`, `50000 100000`, `50` | Same values, and memory enforced (exit 137)                                      |
|  [04]   | `--cpuset-cpus 0`                                     | Applied                          | Warning "Cpuset discarded", and the container runs, exit 0                       |
|  [05]   | `--blkio-weight`, `--device-read-bps`                 | Applied                          | Warning "discarded", and the container runs                                      |
|  [06]   | `--log-driver local`                                  | Works                            | Works                                                                            |
|  [07]   | User network, name lookup between containers          | Works                            | Works                                                                            |
|  [08]   | Container to a host server on `127.0.0.1`             | Refused                          | Refused                                                                          |
|  [09]   | Container to the host's own address                   | Reached                          | Reached                                                                          |
|  [10]   | Client address a published port sees, from the LAN    | Client's own                     | `172.17.0.1` under `builtin`; client's own under `pasta` with `implicit`         |
|  [11]   | `--network host`, port reached from the host          | Yes                              | Yes, with `DETACH_NETNS` true by default                                         |
|  [12]   | File a container's root writes to a bind mount        | Owner `0` on the host            | Owner is the user                                                                |
|  [13]   | File a container's uid 1000 writes to a bind mount    | Owner `1000`                     | Owner `100999`, from the subordinate range                                       |
|  [14]   | Uid 1000 writing into the user's own folder           | Refused                          | Allowed                                                                          |
|  [15]   | `always` and `unless-stopped` across a daemon restart | Restarted                        | Restarted                                                                        |
|  [16]   | `ping` from a container                               | Works                            | Works                                                                            |
|  [17]   | BuildKit build with a cache mount                     | Works                            | Works, BuildKit 0.35.0; the static tarball holds no `buildx` or `compose` plugin |
|  [18]   | `--privileged`, `--cap-add NET_ADMIN`                 | Works                            | Works, inside the user namespace                                                 |
|  [19]   | 512 MiB through a published port                      | 2.2 s                            | 2.4 s                                                                            |
|  [20]   | 512 MiB a container fetches from the host's address   | 1.1 s                            | 6.6 s; 4.7 s under `pasta`                                                       |
|  [21]   | 512 MiB fetched under `--network host`                | 0.49 s                           | 0.49 s                                                                           |

- Rows [19] to [21] are one run each on one guest; the launcher's own table marks every network driver but `lxc-user-nic` as slow and every `builtin` port driver as fast (`launcher:36-52`)
- Docker lists AppArmor, checkpoint, overlay networks, and SCTP ports as unsupported under rootless, and cgroup limits need cgroup v2 with systemd (`docs engine/security/rootless/troubleshoot.md:65-84`)
- Docker's page states only `memory` and `pids` are "typically" delegated, where systemd 261 delegated `cpu` too (`docs engine/security/rootless/tips.md:148`, T7)
- Source addresses need RootlessKit 3.0 and a disabled userland proxy under `builtin` (`launcher:52`)

## [05]-[A_GUEST_ON_LINUX]

### [05.1]-[COLIMA_AND_LIMA]

| [INDEX] | [SUBJECT]         | [FACT]                                                                                                                                               | [SOURCE]                                                                                           |
| :-----: | :---------------- | :--------------------------------------------------------------------------------------------------------------------------------------------------- | :------------------------------------------------------------------------------------------------- |
|  [01]   | Linux host        | Colima states "macOS (and Linux)"; on Linux the VM type is QEMU alone, and `--vm-type` and `--network-address` exist on macOS alone                  | `abiosoft/colima@v0.10.3:README.md:3`, `environment/vm/lima/yaml.go:28-33`, `cmd/start.go:211-219` |
|  [02]   | Host programs     | `lima`, the `docker` client, and `qemu-img`; a missing one prints "run 'brew install ...'"                                                           | `colima util/qemu.go:9-12`, `environment/host/host.go:185-198`                                     |
|  [03]   | Assets            | `colima-Linux-aarch64` and `colima-Linux-x86_64`, each with `.sha256sum`; `lima-2.3.0-Linux-aarch64.tar.gz`                                          | Release assets, T9                                                                                 |
|  [04]   | QEMU              | Lima ships none on Linux; T9 installed `qemu-system-arm`, `qemu-utils`, and `qemu-efi-aarch64` as root                                               | `lima-vm/lima@v2.3.0:website/content/en/docs/installation/_index.md:5-13`, T9                      |
|  [05]   | KVM               | Lima checks only that `/dev/kvm` exists, and without it falls back to TCG with "Expect very poor performance"                                        | `lima pkg/driver/qemu/qemu.go:1283-1288`                                                           |
|  [06]   | `/dev/kvm` access | systemd defaults it to `0666`; a build with another mode tags it `uaccess`, so a local seat's user gets an ACL; Ubuntu ships `0660` with that tag    | `systemd meson_options.txt:348`, `meson.build:943-945`, `rules.d/70-uaccess.rules.in:55-58`, T9    |
|  [07]   | Over SSH or in CI | No seat, so `kvm` group or a mode change; Lima's CI runs `chown $SUDO_USER /dev/kvm` since `usermod -aG kvm` "does not take effect"                  | `lima hack/install-qemu.sh:13-15`                                                                  |
|  [08]   | Root              | `limactl` refuses to run as root, and asks sudoers only for shared, host, or bridged networks                                                        | `lima cmd/limactl/main.go:36-37`, `cmd/limactl/sudoers.go:35-37`                                   |
|  [09]   | First start       | 2 min 14 s under nested virtualization, disk image download included                                                                                 | T9                                                                                                 |
|  [10]   | Guest Docker      | 29.5.2, the version in Colima's own image, where the newest release is 29.10.0                                                                       | T9                                                                                                 |
|  [11]   | Socket            | `$COLIMA_HOME/default/docker.sock`, mode `srw-------`, owned by the user                                                                             | T9                                                                                                 |
|  [12]   | Ports             | `-p 8080` reached from the host; `-p 80` created the container and no host listener                                                                  | T9                                                                                                 |
|  [13]   | Limits            | `--memory`, `--cpus`, and `--cpuset-cpus` applied inside the guest                                                                                   | T9                                                                                                 |
|  [14]   | Mounts            | `sshfs` on Linux; a file the container's root wrote appeared as the guest user's uid on the host                                                     | T9                                                                                                 |
|  [15]   | Temporary file    | `colima start` writes `/tmp/colima.yaml`, and a second user on one computer failed with "permission denied" until it was removed or `TMPDIR` was set | T9                                                                                                 |
|  [16]   | Home under Lima   | A host home that ends in `.guest` is Lima's reserved guest home, and Colima refused to mount it                                                      | T9                                                                                                 |
|  [17]   | Lima templates    | `docker` runs rootless Docker in the guest and forwards `/run/user/<uid>/docker.sock`; `docker-rootful` forwards `/var/run/docker.sock`              | `lima templates/docker.yaml:28-51`, `:70-77`, `templates/docker-rootful.yaml:62-69`                |

### [05.2]-[PACKAGED_GUESTS]

| [INDEX] | [PRODUCT]                | [ON_LINUX]                                                                               | [PRIVILEGED_STEP]                                                             | [SOURCE]                                                                                                                                            |
| :-----: | :----------------------- | :--------------------------------------------------------------------------------------- | :---------------------------------------------------------------------------- | :-------------------------------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | Rancher Desktop 1.25.0   | Lima guest, socket `~/.rd/docker.sock`, context `rancher-desktop`, x86_64 alone          | Package install, `usermod -a -G kvm`, an optional `/var/run/docker.sock` link | `rancher-sandbox/rancher-desktop@v1.25.0:pkg/rancher-desktop/backend/lima.ts:441-449`, `:1105-1118`, docs `getting-started/installation.md:158-192` |
|  [02]   | Docker Desktop for Linux | VM, context `desktop-linux`, socket `~/.docker/desktop/docker.sock`, GNOME, KDE, or MATE | Package install and `usermod -aG kvm`                                         | `docs desktop/setup/install/linux/_index.md:29`, `:81-94`, `:139-160`                                                                               |
|  [03]   | Docker Desktop license   | Paid subscription above 250 employees or 10 million US dollars of revenue                | None                                                                          | `docs desktop/setup/install/linux/_index.md:21-23`                                                                                                  |
|  [04]   | Docker Desktop, rootless | Refused by its FAQ, which cites `CAP_SYS_ADMIN` in user namespaces                       | None                                                                          | `docs desktop/troubleshoot-and-support/faqs/linuxfaqs.md:31`                                                                                        |

## [06]-[A_DOCKER_ALREADY_THERE]

### [06.1]-[FINDING_IT]

How Docker's own client chooses an endpoint, and what marks each daemon:

| [INDEX] | [SUBJECT]        | [FACT]                                                                                                                                  | [SOURCE]                                                                        |
| :-----: | :--------------- | :-------------------------------------------------------------------------------------------------------------------------------------- | :------------------------------------------------------------------------------ |
|  [01]   | Context order    | `--context`, then `--host` or `DOCKER_HOST` as `default`, then `DOCKER_CONTEXT`, then `currentContext` of `config.json`, then `default` | `cli cli/command/cli.go:456-474`                                                |
|  [02]   | Context store    | `~/.docker/contexts/meta/<sha256 of the name>/meta.json`, under `DOCKER_CONFIG` where set                                               | `cli cli/context/store/store.go:531-533`, `metadatastore.go:21-42`              |
|  [03]   | Rootless mark    | `SecurityOptions` holds `name=rootless`                                                                                                 | `moby daemon/info.go:219-220`                                                   |
|  [04]   | Desktop mark     | `OperatingSystem` reads `Docker Desktop`                                                                                                | `testcontainers/testcontainers-go@v0.45.0:internal/core/docker_host.go:195-240` |
|  [05]   | `bollard`        | Reads `DOCKER_HOST` and no context                                                                                                      | `research/crates.md:387-388`                                                    |
|  [06]   | Contexts written | Colima writes context `colima`, the rootless setup tool `rootless` and switches to it, Docker Desktop `desktop-linux`                   | `research/this-computer.md` section 05 [06], T6, row [05.2] [02]                |

How peers find a daemon:

| [INDEX] | [PEER]                     | [ORDER]                                                                                                                           | [WITH_NONE]                                                                      | [ROOTLESS]                                                                                                                  | [SOURCE]                                                                                                  |
| :-----: | :------------------------- | :-------------------------------------------------------------------------------------------------------------------------------- | :------------------------------------------------------------------------------- | :-------------------------------------------------------------------------------------------------------------------------- | :-------------------------------------------------------------------------------------------------------- |
|  [01]   | testcontainers-go 0.45.0   | `tc.host`, `DOCKER_HOST`, a Go context value, `/var/run/docker.sock`, `docker.host`, then rootless paths; each must answer `Info` | `ErrSocketNotFound`                                                              | `$XDG_RUNTIME_DIR/docker.sock`, `~/.docker/run/docker.sock`, `~/.docker/desktop/docker.sock`, `/run/user/<uid>/docker.sock` | `internal/core/docker_host.go:62-75`, `:142-174`, `docker_rootless.go:42-150`                             |
|  [02]   | testcontainers-java 2.0.5  | Property, environment, configured strategy, then by priority: rootless 81 above Unix socket 80                                    | "Could not find a valid Docker environment"                                      | Same paths but Desktop's                                                                                                    | `core/.../DockerClientProviderStrategy.java:238-276`, `RootlessDockerClientProviderStrategy.java:31-82`   |
|  [03]   | DDEV 1.25.6                | Docker CLI's own loading: `DOCKER_HOST`, `DOCKER_CONTEXT`, current context                                                        | "Could not connect to Docker. Please ensure Docker is installed and running."    | Detects `name=rootless`, changes ownership handling and host address                                                        | `pkg/dockerutil/docker_manager.go:59-137`, `providers.go:104-141`, `cmd/ddev/cmd/root.go:105-116`         |
|  [04]   | Supabase CLI 4.0.0-next.49 | `DOCKER_HOST`, else `docker context show`; then Podman                                                                            | "docker: command not found (podman also not found)"                              | Podman alone                                                                                                                | `packages/stack/src/runtime/Container.ts:274-370`, `apps/cli/src/command-internal/container-cli.ts:44-45` |
|  [05]   | Dagger 0.21.12             | `docker`, Apple `container`, `podman`, `finch`, `nerdctl`, by CLI on `PATH`                                                       | `driver for scheme "image" was not available`                                    | None; its engine runs `--privileged`                                                                                        | `engine/client/drivers/container.go:26-75`, `:290-293`, `driver.go:64-73`                                 |
|  [06]   | Aspire 17.0.0, DCP 0.27.5  | `ASPIRE_CONTAINER_RUNTIME`, else docker, podman, WSLc probed by `container ls`                                                    | Warning "No container runtime detected", no failure by default                   | None                                                                                                                        | `src/Shared/ContainerRuntimeDetector.cs:15-98`, `ContainerRuntimeResolver.cs:85-104`                      |
|  [07]   | minikube 1.39.0            | Docker driver over the CLI                                                                                                        | "Install Docker"; "permission denied" suggests `usermod -aG docker` and `newgrp` | Detects `name=rootless`, needs kernel 5.11                                                                                  | `pkg/drivers/kic/oci/info.go:67-74`, `pkg/minikube/registry/drvs/docker/docker.go:154-155`, `:338-339`    |
|  [08]   | kind 0.33.0                | docker, then nerdctl, then podman, falling back to docker                                                                         | "failed to get docker info"                                                      | Detects `name=rootless`, refuses without cgroup v2 or delegation                                                            | `pkg/cluster/provider.go:90-128`, `pkg/cluster/internal/create/create.go:244-255`                         |

None of the eight installs Docker. DDEV's Linux page recommends Docker CE with `usermod -aG docker` and lists rootless Docker as supported (`ddev/ddev@v1.25.6:docs/content/users/install/docker-installation.md:157-326`).

### [06.2]-[CI]

| [INDEX] | [FACT]                                                                                                          | [SOURCE]                                                                              |
| :-----: | :-------------------------------------------------------------------------------------------------------------- | :------------------------------------------------------------------------------------ |
|  [01]   | GitHub's `ubuntu-24.04` image holds Docker Client and Server 28.0.4, Buildx 0.39.1, and Compose 2.38.2          | `actions/runner-images@ubuntu24/20261122.23:images/ubuntu/Ubuntu2404-Readme.md:73-77` |
|  [02]   | Docker 28.0.4 serves API 1.48                                                                                   | `moby/moby@v28.0.4:api/common.go:6`                                                   |
|  [03]   | The image renumbers the `docker` group, links `/run/docker.sock` as `root docker 0770`, and enables the service | `images/ubuntu/scripts/build/install-docker.sh:73-86`                                 |

## [07]-[NO_INSTALL]

A refusal that names what to run is the form of every developer-side peer in section 06 table [02] but Aspire, which warns and continues. None names a command of its own: each names a product to install (Docker, Docker Desktop, Podman) or a group to join.

## [08]-[ON_A_DEPLOYED_MACHINE]

### [08.1]-[SSH_SESSION]

- sshd opens a `direct-streamlocal` socket as the session's user with the groups fixed at its login, so a connection opened before a group change is refused at the socket (T3)
- `docker -H ssh://` runs `docker system dial-stdio` on the remote as the SSH user, and a URL path adds `--host=unix://<path>` (`cli cli/connhelper/connhelper.go:55-66`)
- A user with passwordless sudo outside the group reaches the socket through `sudo -n docker system dial-stdio` on an exec channel (T5)
- Rootless Docker over SSH needs `DOCKER_HOST` set on the remote (section 04.1)

### [08.2]-[PEERS]

| [INDEX] | [PEER]         | [DEFAULT_USER]      | [PRIVILEGED_STEP]                                                                                                | [HOW_THE_USER_REACHES_DOCKER]                                                                                                 | [AFTER_A_GROUP_CHANGE]                                                                                         | [SOURCE]                                                                                                                                |
| :-----: | :------------- | :------------------ | :--------------------------------------------------------------------------------------------------------------- | :---------------------------------------------------------------------------------------------------------------------------- | :------------------------------------------------------------------------------------------------------------- | :-------------------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | Kamal 2.12.0   | `root`              | `kamal server bootstrap`: get.docker.com, then `sudo -n usermod -aG docker "$USER"` when neither root nor member | Bare `docker`, so the group                                                                                                   | `kill -HUP $PPID` ends the SSH session, so the next command logs in again                                      | `basecamp/kamal@v2.12.0:lib/kamal/configuration/ssh.rb:14-15`, `lib/kamal/cli/server.rb:37-56`, `lib/kamal/commands/docker.rb:17-36`    |
|  [02]   | Coolify 4.7.6  | `root`              | Every command                                                                                                    | `sudo` before each line of every remote command; non-root is "experimental"                                                   | None needed                                                                                                    | `coollabsio/coolify@v4.7.6:bootstrap/helpers/sudo.php:66-153`, `remoteProcess.php:39-40`, docs `non-root-user.mdx:8`, `:143-153`        |
|  [03]   | Dokploy 0.31.4 | `root`              | Setup script with `$SUDO_CMD`, `--version 28.5.0`, `usermod -aG docker` last                                     | Dockerode over SSH: `docker system dial-stdio` as the user, so the group                                                      | Each later call opens a new SSH connection                                                                     | `Dokploy/dokploy@v0.31.4:packages/server/src/setup/server-setup.ts:140-160`, `:655`, `:822-837`, `utils/servers/remote-docker.ts:12-22` |
|  [04]   | Uncloud 0.22.0 | None; examples root | `install.sh` as root: get.docker.com, an `uncloud` group, `gpasswd --add <user> uncloud`                         | A root `uncloudd` reaches `docker.sock`; the user reaches `uncloud.sock` (`root:uncloud 0660`) by `dial-stdio` or streamlocal | New SSH connection, and the ControlMaster closed, "to make the user's addition to the uncloud group effective" | `psviderski/uncloud@v0.22.0:scripts/install.sh:143-157`, `:285-327`, `internal/cli/cli.go:562-608`                                      |

- No peer supports rootless Docker on a machine: Kamal's code and docs hold no mention, Dokploy always runs Swarm and overlay networks that rootless refuses, and Coolify's and Uncloud's issues hold no implementing change (section 11)
- Every peer requires root or passwordless sudo for its install step

## [09]-[WHAT_EACH_ARRANGEMENT_SHOWS]

What a person, a CI runner, and a team meet under each arrangement, and what this repository keeps, from the trials and sources above:

| [INDEX] | [ARRANGEMENT]                  | [FIRST_UP_ON_FRESH_LINUX]                                                                 | [CI_RUNNER]                                               | [MIXED_TEAM]                                                                      | [REPOSITORY_KEEPS]                                                                    |
| :-----: | :----------------------------- | :---------------------------------------------------------------------------------------- | :-------------------------------------------------------- | :-------------------------------------------------------------------------------- | :------------------------------------------------------------------------------------ |
|  [01]   | Rootful, `docker` group        | One sudo password, about a minute, then access through `sg` or a new login (section 03.2) | Docker 28.0.4 already there, socket group `docker`        | Mac in Colima, Linux rootful, one daemon kind on every Linux                      | The script and its pin, a group step, a check of process groups against `/etc/group`  |
|  [02]   | Rootful, `SocketUser=` drop-in | One sudo password, access at once in the same process                                     | Same as [01]                                              | Same as [01]; a second account on one computer has no access                      | A drop-in file and its removal                                                        |
|  [03]   | Rootless                       | Up to four root steps on Ubuntu (uidmap, module, ranges, AppArmor), then a user daemon    | Daemon already rootful; rootless would be a second daemon | Ports under 1024, cpuset and io limits, and client addresses differ from machines | Detection of `name=rootless`, a refusal per unsupported value, `DOCKER_HOST` per user |
|  [04]   | Colima or Lima guest           | QEMU packages as root, `/dev/kvm` access, a two-minute first start                        | KVM on the runner, a VM inside the runner                 | One guest form on Mac and Linux, Docker at Colima's image version                 | Linux assets of `colima` and `lima`, a QEMU dependency the engine fetches none of     |
|  [05]   | Existing Docker                | Nothing installed; the engine reads `DOCKER_HOST` and contexts                            | Uses the runner's daemon, API 1.48                        | Whatever each person runs: rootful, rootless, Desktop, Colima                     | Context and rootless-path discovery, and a refusal for a daemon older than its API    |
|  [06]   | No install, refusal            | A message naming what to run                                                              | Same as [05]                                              | Same as [05]                                                                      | One refusal                                                                           |

## [10]-[CONTRADICTIONS]

| [INDEX] | [SUBJECT]              | [SPEC_SAYS]                                                                                       | [SOURCE_SHOWS]                                                                                                                       | [SPEC_LINE]                    | [SOURCE_LINE]                                        |
| :-----: | :--------------------- | :------------------------------------------------------------------------------------------------ | :----------------------------------------------------------------------------------------------------------------------------------- | :----------------------------- | :--------------------------------------------------- |
|  [01]   | Supported Linux        | Developer computers run "macOS on Apple silicon or Linux", and the script installs Docker on them | The script installs on nine distribution families and exits "Unsupported distribution" on any other                                  | BRIEF:158, 251, DESIGN 16 [43] | `install.sh:509-562`, `:807-813`                     |
|  [02]   | Pinned version         | "at a pinned version"                                                                             | The pin holds at install alone: the script leaves Docker's repository and no hold, so a system upgrade raises it                     | BRIEF:251, DESIGN 07.1, 07.2   | `install.sh:601-612`, T1                             |
|  [03]   | Sudo once              | "asking for sudo once"                                                                            | The script's commands share one sudo timestamp, and access then needs a group or socket owner and a new session                      | BRIEF:251, DESIGN 07.1         | Sections 03.1, 03.2                                  |
|  [04]   | Linux endpoint         | `unix:///var/run/docker.sock` on Linux                                                            | Rootless sits at `$XDG_RUNTIME_DIR/docker.sock`, Docker Desktop at `~/.docker/desktop/docker.sock`, Colima under its home            | DESIGN 07.1 [01]               | Sections 04.2, 05.2                                  |
|  [05]   | Same on every computer | "One container declaration runs unchanged on Linux, under Colima, and on a deployed machine"      | A rootless daemon refuses ports under 1024, discards cpuset and io limits with a warning, and hides client addresses under `builtin` | DESIGN 07.1, BRIEF:54          | Section 04.3 rows [01], [04], [05], [10]             |
|  [06]   | Colima's ports         | Colima runs the Mac's guest, and a declaration runs unchanged                                     | Colima on Linux created a `-p 80` container with no host listener                                                                    | DESIGN 07.1                    | T9                                                   |
|  [07]   | Docker's VM note       | None in the specs; Docker's page says a VM "may" need a restart                                   | A new SSH login applied the group with no restart                                                                                    | None                           | `docs engine/install/linux-postinstall.md:64-65`, T2 |
|  [08]   | Lingering              | Docker's pages write `sudo loginctl enable-linger`                                                | systemd's polkit default lets a user enable its own lingering, and it ran without sudo                                               | None                           | `systemd org.freedesktop.login1.policy:127-133`, T6  |

## [11]-[UNVERIFIED]

- Unverified: whether a graphical desktop session gains the `docker` group without logging out, settled by `usermod -aG docker` on a GNOME login and `id -nG` in a new terminal
- Unverified: whether a desktop installer's first user has `/etc/subuid` and `/etc/subgid` ranges on Ubuntu, Fedora, and Debian, settled by `grep $USER /etc/subuid` on each fresh install
- Unverified: whether Fedora and Debian 13 need any root step for rootless beyond `uidmap`, settled by T6 on each
- Unverified: whether the `runner` user of a GitHub-hosted runner is in the `docker` group, settled by a workflow step running `id`
- Unverified: whether `/dev/kvm` is present and open to `runner` on standard GitHub-hosted Linux runners, settled by a workflow step running `ls -l /dev/kvm`
- Unverified: Colima's first start on bare-metal Linux, since T9 ran under nested virtualization, settled by T9 on a physical Linux computer
- Unverified: whether `sg` exists on every supported distribution, settled by `command -v sg` on Arch, Fedora, Debian, and openSUSE
- Unverified: why Coolify closed issue #2387 on rootless Docker, settled by `gh api repos/coollabsio/coolify/issues/2387/timeline`
- Unverified: whether Kamal's SSHKit reconnects on the command after its `kill -HUP`, settled by reading `capistrano/sshkit` `lib/sshkit/backends/connection_pool.rb` at its newest tag
- Unverified: whether Dokploy's Dockerode client reuses one SSH connection across calls, settled by reading the callers of `getRemoteDocker` at `v0.31.4`
- Unverified: Docker Desktop for Linux's current release and whether it asks for sudo after install, settled by `content/manuals/desktop/release-notes.md` of `docker/docs`
- Unverified: whether Lima on a Linux host binds a host port under 1024 for a guest port, settled by `limactl start template:docker`, `docker run -p 80:80`, and `ss -ltnp`
