# Peers on the macOS socket path limit

Read 2026-11-24. Sources pinned:

| Project | Release or commit | Date |
| :-- | :-- | :-- |
| lima-vm/lima | v2.3.0 = `800a96b14` | 2026-11-06 |
| abiosoft/colima | v0.10.3 = `00f6c297e` (main `49dfe87ae` is 25 commits ahead, no socket change) | 2026-06-04 |
| podman-container-tools/podman (renamed from containers/podman) | v6.2.1 = `3471162ef` | 2026-11-24 |
| docker/docs (Docker Desktop docs; newest Desktop 4.100.1) | `e9df24235` | 2026-11-24 |
| openssh/openssh-portable | V_10_6_P2 = `d449e662b` | 2026-11-04 |
| golang/go | go1.27.4 = `7b2881024` | 2026-11-10 |
| rancher-sandbox/rancher-desktop | v1.25.0 = `96ff51994` | 2026-11-05 |
| Rust std (local nightly) | rustc 1.102.0-nightly `137d1d494` | 2026-11-22 |
| This Mac | macOS 27.2.1 (26B131), `colima version` v0.10.3 (`00f6c297e`), `limactl version 2.3.0`, OpenSSH_10.6p1, tmux 3.8 | 2026-11-24 |

## 1. The limit on this Mac

| Fact | Source |
| :-- | :-- |
| `char sun_path[104];  /* [XSI] path name (gag) */` | `$(xcrun --show-sdk-path)/usr/include/sys/un.h:79` |
| `SUN_LEN(su)` = `sizeof(*(su)) - sizeof((su)->sun_path) + strlen((su)->sun_path)` | `sys/un.h:101-102` |
| unix(4): "UNIX-domain addresses are variable-length filesystem pathnames of at most 104 characters" | `man 4 unix`, lines 17-18 |
| bind(2) on macOS lists no path-length error for AF_UNIX; `ENAMETOOLONG` only for `NAME_MAX`/`PATH_MAX` | `man 2 bind`, lines 77-79 |
| Rust std refuses when `bytes.len() >= addr.sun_path.len()` (104), message `"path must be shorter than SUN_LEN"`, kind `InvalidInput`, so the longest accepted path is 103 bytes | `library/std/src/os/unix/net/addr.rs:41-44` (nightly 2026-11-22) |
| Go refuses `n >= len(sa.raw.Path)` with `EINVAL`, printed as `bind: invalid argument` | `golang/go@7b2881024:src/syscall/syscall_bsd.go:188-193` |
| Go's text seen in a peer issue: `dial unixgram ... -> /var/folders/.../T/podman/8d0cf5f89c6b-gvproxy.sock: bind: invalid argument` | podman-container-tools/podman#22360 (2024-04-12) |
| All peers count bytes of the path without the NUL: the rule is `len(path) <= 103` | Lima, Rust, Go, OpenSSH rows below |
| `$HOME` on this Mac is 19 bytes (the owner's home); `~/.zirbana` does not exist yet | `printf %s "$HOME" \| wc -c`; `ls` |

## 2. Lima v2.3.0

### 2.1 Constant and the sockets it guards

| Item | Source |
| :-- | :-- |
| `const UnixPathMax = 104` on macOS (build tag `!linux && !windows`); 108 on Linux and Windows | `lima-vm/lima@800a96b14:pkg/osutil/osutil_others.go:13-14`; `osutil_linux.go:11-12`; `osutil_windows.go:17-18` |
| `LongestSock = SSHSock + ".1234567890123456"`, i.e. `ssh.sock.` plus 16 bytes (25 bytes), because ssh appends 16 random characters on first create; comment cites unix(4) and "must be less than 104 characters" | `pkg/limatype/filenames/filenames.go:102-110` |
| Instance-dir sockets: `qmp.sock`, `serial.sock`, `serialp.sock`, `serialv.sock`, `ssh.sock`, `virtiofsd-%d.sock`, `vz-block-device.%d.sock`, `ga.sock`, `ha.sock`, `swtpm.sock`; relative forwarded sockets go under `<instDir>/sock/` | `filenames.go:49-88` |
| `ssh.sock` is the longest; every other fixed instance socket is covered by the `LongestSock` check | `filenames.go:102-110` |

### 2.2 Each check, where it runs, what it says

| Socket | Check | Message | Runs at | Source |
| :-- | :-- | :-- | :-- | :-- |
| `<LIMA_HOME>/<inst>/ssh.sock.<16>` (stand-in for all instance sockets) | `len(maxSockName) >= osutil.UnixPathMax` | ``instance name %#q too long: %#q must be less than UNIX_PATH_MAX=%d characters, but is %d`` | `instance.Create`, called by `limactl create` and by `limactl start` when the instance does not exist | `pkg/instance/create.go:41-46`; `cmd/limactl/start.go:367,571,592` |
| Same, on clone | same rule | same message with new name | `limactl clone` | `pkg/instance/clone.go:53-55` |
| `<instDir>/ssh.sock` (ControlPath) | `len(controlSock) >= osutil.UnixPathMax` | ``socket path %#q is too long: >= UNIX_PATH_MAX=%d`` | every ssh use (`SSHOpts`): start, shell, copy | `pkg/sshutil/sshutil.go:603-607` |
| `portForwards[i].hostSocket` (Colima's `docker.sock`, `containerd.sock`) | `len(rule.HostSocket) >= osutil.UnixPathMax` | ``field `portForwards[%d].hostSocket` must be less than UNIX_PATH_MAX=%d characters, but is %d`` | `limayaml.Validate`, called in `instance.Create` and again in `loadOrCreateInstance` for start | `pkg/limayaml/validate.go:353,417-420`; `pkg/instance/create.go:60,100`; `cmd/limactl/start.go:400` |
| Relative `hostSocket` | made absolute as `<instDir>/sock/<name>` before the check | n/a | FillDefault | `pkg/limayaml/defaults.go:1077-1079` |
| usernet sockets `<LIMA_HOME>/_networks/<name>/<name>_<type>.sock` | `len(sockPath) >= osutil.UnixPathMax` | ``usernet socket path %#q too long: must be less than UNIX_PATH_MAX=%d characters, but is %d`` | network setup | `pkg/networks/usernet/config.go:36-45`; leases variant `:108-110` |
| vz block device sockets | `len(...) >= osutil.UnixPathMax` | ``socketPath %q must be less than UNIX_PATH_MAX=%d characters, but is %d`` | vz driver | `pkg/blockdevice/block_device_darwin.go:186-187,344-345` |
| External driver `<instDir>/<driver>.drv.sock` | no check; name kept short by comment | n/a | external driver start | `pkg/driver/external/server/server.go:156-160` |

### 2.3 Forwarded host sockets at bind time

| Fact | Source |
| :-- | :-- |
| Default port forwarder is gRPC, not ssh, since v1.1.0-beta.0; `LIMA_SSH_PORT_FORWARDER=true` switches back | `pkg/hostagent/hostagent.go:1053-1069` |
| gRPC forwarder binds a host socket inside a 0700 staging dir `<dir>/.<random>/s` then renames it into place; staging name length `min(UnixPathMax-1-len(dir)-len("//s"), 7)` | `pkg/portfwd/listener.go:263-310` |
| When fewer than 2 bytes remain, it binds in place and chmods 0600 at once, so a path at 103 bytes still binds | `pkg/portfwd/listener.go:276-287` |
| Pseudo-loopback forwarder (privileged ports) uses `os.MkdirTemp("/tmp", "lima-psl-<ip>-<port>-")` + `/sock`, removed on close | `pkg/hostagent/port_darwin.go:62-66,78-80` |
| No other Lima socket uses `/tmp` or `$TMPDIR`; `os.TempDir()` appears only as a template variable `TempDir` | `pkg/limayaml/defaults.go:1009-1024` (Sourcegraph search of `os.TempDir\|TMPDIR\|"/tmp` over non-test Go) |

### 2.4 `LIMA_HOME`

| Fact | Source |
| :-- | :-- |
| `LimaDir()` = `$LIMA_HOME`, else `~/.lima`; comment: "We do not use `~/Library/Application Support/Lima` on macOS. We use `~/.lima` so that we can have enough space for the length of the socket path, which can be only 104 characters on macOS." | `pkg/limatype/dirnames/dirnames.go:17-33` |
| `LimaDir()` resolves symlinks with `filepath.EvalSymlinks` when the dir exists; the resolved path is what is measured | `dirnames.go:34-45` |
| Purpose of the symlink resolution: "allows the user to replace the directory with a symlink in case the path is too long" (a long `LIMA_HOME` that is a symlink to a short real dir passes; a short symlink to a long dir fails) | lima-vm/lima#335 (closed 2021-10-15) |
| No automatic fallback to a shorter dir; no hash shortening. Maintainers chose shorter fixed names over a hash for usernet sockets ("keeping the NETWORK name is useful to identify the socket") | lima-vm/lima#1678, fixed by #1699 (2023-07-31) |
| `_config`, `_networks`, `_disks`, `_templates` are plain subdirs of `LIMA_HOME`; none is a short-path trick, and there is no `_ssh` dir | `filenames.go:12-19`; `dirnames.go:48-80` |

## 3. Colima v0.10.3

### 3.1 Placement

| Path | Value | Source |
| :-- | :-- | :-- |
| Base dir | `$COLIMA_HOME` only if that dir already exists (`os.Stat`), else `~/.colima` if present, else `$XDG_CONFIG_HOME/colima`, else on macOS `~/.colima` | `abiosoft/colima@00f6c297e:config/files.go:50-89` |
| Profile dir | `<base>/<ShortName>`; ShortName is the profile name with any `colima-` prefix stripped, `default` for the default | `config/profile.go:20-38,55-65` |
| Docker socket | `<base>/<profile>/docker.sock` | `environment/container/docker/context.go:11-12` |
| Legacy docker socket (default profile only) | `<base>/docker.sock` | `context.go:13-15`; `environment/vm/lima/yaml.go:242-249` |
| containerd socket | `<base>/<profile>/containerd.sock`, forwarded alongside docker.sock in the docker runtime | `environment/container/containerd/containerd.go:23-27`; `yaml.go:236-240` |
| Incus socket | `<base>/<profile>/incus.sock` | `environment/container/incus/incus.go:34-35` |
| vmnet socket | `<base>/<profile>/daemon/vmnet.sock` | `daemon/process/process.go:31`; `daemon/process/vmnet/vmnet.go:154-163` |
| Lima home | `$LIMA_HOME` if set, else `<base>/_lima` | `config/files.go:129-141` |
| Lima instance | `<limaHome>/colima-<profile>` (ID `colima-` + name) | `config/profile.go:35,67-70` |
| Colima passes `LIMA_HOME=<limaHome>` to every `limactl` it runs | `environment/vm/lima/lima.go:29-36`; `limautil/limautil.go:24` |
| Sockets are Lima `portForwards` with `HostSocket` set; Colima binds none itself | `yaml.go:226-240` |
| VM start is `limactl start --tty=false <conf>` (new) or `limactl start <id>` (existing) | `environment/vm/lima/lima.go:117,184` |

### 3.2 Length handling

| Fact | Source |
| :-- | :-- |
| Colima has no length check and no shortening: no `UnixPathMax`, `104`, or "too long" in any `.go` file at v0.10.3 or main | Sourcegraph regex over `abiosoft/colima` at both refs |
| Refusal comes from Lima, at `limactl start`, surfaced by Colima as `FATA error starting vm: error at 'creating and starting': exit status 1` | abiosoft/colima#1036 |
| Issue #1036 (open since 2024-06-02): `~/.colima` symlinked to a long dotfiles path; Lima printed ``instance name "colima" too long: ".../.colima/_lima/colima/ssh.sock.1234567890123456" must be less than UNIX_PATH_MAX=104 characters, but is 121``; workaround: set `LIMA_HOME` to a short path (`~/.colima_lima`) | abiosoft/colima#1036 |
| No issue found for `SUN_LEN`, "path must be shorter", "sun_path", "socket path too long" | `gh search issues --repo abiosoft/colima` |

### 3.3 Budget for `COLIMA_HOME=<home>/.zirbana/colima`, profile `zirbana`

Rule: `len(home) + len(suffix) <= 103`.

| Socket | Suffix after `<home>` | Bytes | Largest home | Who refuses |
| :-- | :-- | :-: | :-: | :-- |
| Lima instance stand-in | `/.zirbana/colima/_lima/colima-zirbana/ssh.sock.1234567890123456` | 63 | 40 | Lima `instance.Create` (§2.2 row 1) |
| Lima `ha.sock` | `/.zirbana/colima/_lima/colima-zirbana/ha.sock` | 45 | 58 | covered by row above |
| vmnet (only with vmnet networking) | `/.zirbana/colima/zirbana/daemon/vmnet.sock` | 42 | 61 | no check (Unverified: which error) |
| containerd forward | `/.zirbana/colima/zirbana/containerd.sock` | 40 | 63 | Lima `Validate` hostSocket |
| docker forward | `/.zirbana/colima/zirbana/docker.sock` | 36 | 67 | Lima `Validate` hostSocket |

- The binding limit is Lima's instance check at 40 bytes of home, not the 67 of `docker.sock`, unless `LIMA_HOME` is set apart from `COLIMA_HOME` (`config/files.go:131-134`).
- Lima measures `LIMA_HOME` after resolving symlinks (`dirnames.go:41`); Colima's `HostSocket` strings come from the unresolved `COLIMA_HOME` (`context.go:12`, `config/files.go:53-55`), so a short symlinked `COLIMA_HOME` shortens the forwarded sockets but not the instance dir.
- Unverified: whether a short symlink path used as `hostSocket` binds through to the long real dir on macOS. A `limactl start` with `COLIMA_HOME` a short symlink to a long dir and `LIMA_HOME` short would settle it.

## 4. Docker Desktop for Mac (closed source; newest 4.100.1, 2026-11-23)

| Fact | Source |
| :-- | :-- |
| Engine socket is `/Users/<user>/.docker/run/docker.sock`; CLI context `desktop-linux` points there | `docker/docs@e9df24235:content/manuals/desktop/setup/install/mac-permission-requirements.md:44` |
| `/var/run/docker.sock` is an optional symlink to it, made by a launchd startup task (`ln -s -f /Users/<user>/.docker/run/docker.sock /var/run/docker.sock`) because "`/var/run` is mounted as a tmpfs, its content is deleted on restart" | `mac-permission-requirements.md:42-44`; `settings.md:340` |
| 4.13.0 (2022-10-19): "By default Docker will not create the /var/run/docker.sock symlink on the host and use the docker-desktop CLI context instead." | `content/manuals/desktop/release-notes.md:4885-4887,4944` |
| 4.13.1 (2022-10-31): symlink added back by default; fixes docker/for-mac#6529 | `release-notes.md:4860-4862,4878` |
| Reason given for the move to `~/.docker/run`: "migrating the sockets to user-owned directories rather than root-owned directories (like /var/run)" and "we're trying to get away from people hard-coding it" — privilege, not length | docker/for-mac#6529, comments by nicks 2022-10-21 |
| 2016-2018 sockets lived in `~/Library/Containers/com.docker.docker/Data/` with short names `s40`, `s51`, `s60`, `vms/0/00000002.000005f4` | docker/for-mac#747; #2759 |
| 2018: long home failed with `Failed to listen on ".../Library/Containers/com.docker.docker/Data/vms/0/..."`; Docker staff: "Unix socket path for the VM is too long. It's a limitation of the macOS system... consider to move your home back to / or create a new user", later "This limitation is now solved" | docker/for-mac#2759 (guillaumerose, 2018-04-03 and 2018-07-30) |
| 4.82.0 (2026-07-13), Mac and Linux: "Fixed an issue where Docker Desktop failed to start for users with long home directory paths that caused Unix socket paths to exceed OS length limits." | `release-notes.md:931-933,961,981` |
| Unverified: where 4.82.0+ puts internal sockets for a long home, and why sockets left `~/Library/Containers/...`. Settled by running 4.100.1 under a long-home user and listing its sockets with `lsof -U`. Docker Desktop is not installed on this Mac (`/Applications/Docker.app` and `~/.docker/run` absent). |
| Observed on this Mac: `mount` lists no filesystem at `/var/run` or `/private/tmp`, which contradicts the docs' "tmpfs" wording; boot-time clearing of `/var/run` is Unverified here | `mount` output |

## 5. Podman machine v6.2.1 (`pkg/machine`, macOS)

| Fact | Source |
| :-- | :-- |
| Runtime dir on macOS = `$TMPDIR`, else `/tmp`; machine runtime dir = `<that>/podman` | `podman-container-tools/podman@3471162ef:pkg/machine/env/dir_darwin.go:5-11`; `pkg/machine/env/dir.go:40-46,71-80` |
| API socket `<rt>/podman/<name>-api.sock`, gvproxy `<rt>/podman/<name>-gvproxy.sock`, ready `<rt>/podman/<name>.sock` | `pkg/machine/vmconfigs/sockets_darwin.go:9-22`; `vmconfigs/machine.go:266-288` |
| `const MaxSocketPathLength int = 103` | `pkg/machine/define/vmfile.go:14` |
| Over 103 bytes, Podman creates a symlink `$HOME/.podman/<socket name>` pointing at the long path and uses the symlink path (`GetPath` returns it) | `define/vmfile.go:85-116,24-31` |
| Every darwin socket passes its own name as the symlink, so the fallback is always armed; Linux/Windows pass `nil` | `sockets_darwin.go:11,16,21`; `vmconfigs/sockets.go:12,20` |
| Origin: "machine refactor 3: add symlinks for sockets", "to avoid errors on macos, we use symlinks to long socket names" | podman PR #13750 (merged 2022-04-06) |
| Optional user-global link `~/.local/share/containers/podman/machine/podman.sock` -> machine socket, and `/var/run/docker.sock` -> that, via `podman-mac-helper` | `pkg/machine/shim/networking_unix.go:37-105` |
| e2e note: "On macOS, an error will occur if the path length of `$TMPDIR` is longer than 22 characters" (test dirs nest deeper) | `pkg/machine/e2e/README.md:72-74`; issue #22360 |
| Default socket on this Mac would be `/var/folders/n8/pwpmtq9n06sf8lg8d56gmd1h0000gn/T/podman/podman-machine-default-api.sock` (87 bytes: `filepath.Join` drops the trailing slash of `$TMPDIR`, 48 + 39) | computed; `echo $TMPDIR` |
| Unverified: whether `bind()` on macOS through an existing dangling symlink succeeds (gvproxy listens at the symlink path). A bind trial on a dangling symlink would settle it. |

## 6. Other tools

| Tool | Pattern | Source |
| :-- | :-- | :-- |
| OpenSSH ControlPath | refuses: ``fatal("ControlPath too long ('%s' >= %u bytes)")`` when `strlcpy` into `sun_path` truncates | `openssh/openssh-portable@d449e662b:mux.c:2396-2399` |
| OpenSSH ControlMaster | binds `<ControlPath>.<16 random>` first, then `link()`s to the final name; `char rbuf[16+1]` (this is the 17 bytes Lima reserves) | `mux.c:1324,1335-1348,1376` |
| OpenSSH stream-local forward (`-L sock:sock`) | ``error_f("path \"%s\" too long for Unix domain socket")`` | `misc.c:2014,2021-2023` |
| OpenSSH `%C` | "Hash of %l%h%p%r%j"; ssh_config recommends ControlPath include `%h %p %r` "(or alternatively %C)" — a fixed-length hash in place of variable fields | `man ssh_config` lines 416-427, 1442 |
| tmux | sockets in `$TMUX_TMPDIR/tmux-<UID>/` or `/tmp/tmux-<UID>/`, dir created by tmux and "must not be world readable, writable or executable" | `man tmux` lines 76-84, 4945-4947 |
| Rancher Desktop | Lima home `~/Library/Application Support/rancher-desktop/lima` (long) with instance name `0`; Docker socket forwarded to the short `~/.rd/docker.sock` | `rancher-sandbox/rancher-desktop@96ff51994:src/go/rdctl/pkg/paths/paths_darwin.go:32-39`; `pkg/rancher-desktop/backend/lima.ts:275,772-783` |
| Lima's own choice | `~/.lima` rather than `~/Library/Application Support/Lima` for socket room | `dirnames.go:22-24` |
| Podman rootlessport (Linux) | worked around 108-byte limit by opening the socket through a shorter path ("use a workaround to open the socket path") | podman PR #11391 (merged 2021-09-01) |
| Unverified: the Nix daemon pattern was not read (`/nix/var/nix/daemon-socket/socket` is a fixed root path, not under home); `bindat`/`connectat` are not declared in the public macOS SDK `sys/socket.h` (`rg` found nothing), so a dir-fd-relative bind is not a public option on macOS | `rg bindat $(xcrun --show-sdk-path)/usr/include` |

## 7. macOS temporary dirs (for a shorter folder)

| Fact | Source |
| :-- | :-- |
| `$TMPDIR` = `getconf DARWIN_USER_TEMP_DIR` = `/var/folders/n8/pwpmtq9n06sf8lg8d56gmd1h0000gn/T/` (49 bytes with the trailing slash) | `echo $TMPDIR`; `getconf DARWIN_USER_TEMP_DIR` |
| Per user: mode `drwx------`, owner the user | `ls -ld "$TMPDIR"` |
| `_CS_DARWIN_USER_TEMP_DIR`: "created if it does not already exist... access permissions of 0700... files in this location may be cleaned (removed) by the system if they are not accessed in 3 days" | `man confstr` lines 43-51 |
| Cleaner: `com.apple.bsd.dirhelper` runs `/usr/libexec/dirhelper` daily at 03:35 with `CLEAN_FILES_OLDER_THAN_DAYS=3` | `/System/Library/LaunchDaemons/com.apple.bsd.dirhelper.plist` |
| `dirhelper` has a `-machineBoot` mode and a "Cleanup At Startup" string | `strings /usr/libexec/dirhelper` |
| Unverified: whether `-machineBoot` empties `T/` at each boot and whether the 3-day sweep deletes socket files. A reboot with a marker socket and file in `$TMPDIR` would settle both. |
| `/tmp` = `/private/tmp`, `drwxrwxrwt` root (shared by all users, sticky) | `ls -ld /private/tmp` |
| `/tmp` cleaner: `com.apple.tmp_cleaner` daily at 00:00 runs `find ... -type f` with `-atime/-mtime/-ctime +3` and deletes empty dirs older than 3 days; sockets are not `-type f`, so the sweep leaves them | `/System/Library/LaunchDaemons/com.apple.tmp_cleaner.plist`; `strings /usr/libexec/tmp_cleaner` lines 1-31 |
| Unverified: whether `/private/tmp` is emptied at boot on macOS 27. |
| A process started outside a login session may lack `$TMPDIR`; Podman then falls back to `/tmp` | `dir_darwin.go:6-9` |

## 8. The two options, as facts

### 8.1 Refuse at planning

| Point | Fact |
| :-- | :-- |
| Rule peers apply | byte length of the full path without NUL `>= 104` is refused (Lima `>= UnixPathMax`, Rust `>= sun_path.len()`, Go `>= len(Path)`, OpenSSH `>= sizeof(sun_path)`); Podman states it as `> 103` |
| What peers name | Lima names the instance, the full longest path, the limit name `UNIX_PATH_MAX`, the limit, and the actual length (`create.go:44`); the field and length for a forward (`validate.go:418`); OpenSSH names the path and the byte limit (`mux.c:2398`) |
| What peers measure | Lima measures a stand-in path (`ssh.sock` + 17 bytes) once at create, not each socket (`filenames.go:110`, `create.go:42-43`), and the resolved `LIMA_HOME` (`dirnames.go:41`) |
| When | Lima at `limactl create`/`start` before any file is written (`create.go:43-49`), again on each ssh use (`sshutil.go:605`) |
| For this engine's layout | the binding term is Lima's: `len(home) + 63 <= 103`, home at most 40 bytes, while `docker.sock` alone allows 67 (§3.3) |
| Remedy peers give | set a shorter `LIMA_HOME` (Colima #1036), replace the dir with a symlink to a short dir (Lima #335), or move home / make a new user (Docker 2018, #2759) |

### 8.2 Keep sockets under a shorter folder

| Peer | Folder | Unique per user | Unique per instance | Survives reboot |
| :-- | :-- | :-- | :-- | :-- |
| Podman | `$TMPDIR/podman/` (fallback `/tmp/podman/`) | `$TMPDIR` is per user, 0700 | machine name in the file name | Unverified (§7); Podman recreates sockets at each `machine start` |
| Podman fallback | `~/.podman/<name>` symlink when > 103 bytes | under home | name | yes (home) |
| Lima psl | `/tmp/lima-psl-<ip>-<port>-<random>/sock` | random suffix from `MkdirTemp` (0700) | ip and port | removed on close; not meant to |
| tmux | `/tmp/tmux-<UID>/` or `$TMUX_TMPDIR/tmux-<UID>/` | UID in the dir name, 0700 enforced | socket name (`-L`) | sockets survive the `/tmp` sweep (§7) |
| OpenSSH | user-chosen, `%C` hash keeps the name fixed-length | user's dir choice | hash of `%l%h%p%r%j` | user's dir choice |
| Docker Desktop | `~/.docker/run/` | under home | one engine | yes; `/var/run` link recreated by launchd task |
| Rancher Desktop | `~/.rd/docker.sock` | under home | one instance | yes |
| Lima | `~/.lima` default, chosen as the short home dir | under home | instance name | yes |

- A folder in `$TMPDIR` has a fixed length on this Mac (48 bytes plus `/`), unrelated to the home path; one under home (`~/.x`) still grows with home.
- `$TMPDIR` and `/tmp` sockets are rebound by their owners at each start in every peer above; none keeps a socket path across reboot as state. Podman keeps the path itself in its machine config only as a derived value (`vmfile.go` `Path`/`Symlink` fields, `json:"symlink,omitempty"`).
- Moving only Colima's forwarded sockets does not move Lima's instance dir: that needs `LIMA_HOME` set to the short folder too (`config/files.go:131-134`), and Lima then keeps disks and images there as well (`dirnames.go:66-73`).
