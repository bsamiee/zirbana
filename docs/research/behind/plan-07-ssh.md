# SSH to a machine with russh, and bollard over its channel

Read 2026-11-24. `RU:` is `russh-0.65.4/`, `SFTP:` is `russh-sftp-4.0.0/`, `UT:` is `russh-util-0.52.0/`, `SK:` is `ssh-key-0.7.0-rc.12/`, `BO:` is `bollard-0.21.1/`, each under `~/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/`. `run` is `trial-run2.txt` in this folder (probe `trial/src/main.rs`), `deny` the cargo-deny 0.21.0 runs over `ws/` (HEAD export plus member `crates/probe-ssh`). Rows confirm, correct, or extend `docs/research/one-machine.md` 03.3 and are not repeated from it.

## Releases

1. Newest on crates.io: `russh` 0.65.4 (2026-11-21), `russh-sftp` 4.0.0 (2026-11-21), `russh-config` 0.65.3 (2026-11-21), `russh-cryptovec` 0.62.0 (2026-07-02), `russh-util` 0.52.0 (2025-04-24); no prerelease above any of them. `russh-keys` stops at 0.50.0-beta.7 (2025-01-08): keys live in `russh::keys` (`RU:src/keys/mod.rs:78`). Source: crates.io versions API.
2. `russh` pins `ssh-key = "=0.7.0-rc.12"`, a prerelease, exactly (`RU:Cargo.toml:369-370`).

## Members

3. `client::connect(config, addrs, handler)` dials TCP and sets `nodelay`; `connect_stream` takes any `AsyncRead + AsyncWrite + Unpin + Send` (`RU:src/client/mod.rs:1189-1205`, `:1209-1215`). No connect timeout exists in `Config`; the trial wrapped `connect` in `tokio::time::timeout` (run).
4. `Config` keeps `inactivity_timeout` None, `keepalive_interval` None, `keepalive_max` 3, `nodelay` false by default (`RU:src/client/mod.rs:2777-2787`, `:2790-2809`); `Handle::send_keepalive(want_reply)` (`:1082`).
5. `Handler::check_server_key(&PublicKeyOrCertificate)` returns false by default (`RU:src/client/mod.rs:2846-2851`); the enum is `PublicKey { key, hash_alg } | Certificate` (`RU:src/cert.rs:12-18`).
6. Correction for a host-key check: `ssh_key::PublicKey` derives `PartialEq` over key data and comment (`SK:src/public.rs:94-107`), so a key read from a `.pub` file with a comment never equals the wire key. Compare `key.key_data()` (`SK:src/public.rs:374`). Run: `check_known_hosts_path` with the commented key gave `Err(KeyChanged { line: 1 })`, with the same key and no comment `Ok(true)`.
7. `russh::keys::known_hosts` reads a known_hosts file: exact `host` or `[host]:port` and hashed `|1|` entries (`RU:src/keys/known_hosts.rs:77-81`, `:109-128`); no wildcard, negation, `@cert-authority`, or `@revoked`, and fields split on one space (`:92`). A recorded key of the same algorithm that differs is `Error::KeyChanged` (`:31-37`).
8. Key file: `load_secret_key(path, password)` (`RU:src/keys/mod.rs:251`), then `authenticate_publickey(user, PrivateKeyWithHashAlg::new(Arc<key>, None))` (`RU:src/client/mod.rs:494`; hash ignored for non-RSA, `RU:src/keys/key.rs:95-103`). Run: true, 0.022 s.
9. Agent: `AgentClient::connect_env()` reads `SSH_AUTH_SOCK` (`RU:src/keys/agent/client.rs:75-88`), `request_identities` (`:290`), then `authenticate_publickey_with(user, public, None, &mut agent)` (`RU:src/client/mod.rs:536`), the agent being a `Signer` (`RU:src/auth.rs:255`). Run with an agent of this folder holding the trial key: true, 0.426 s including a second connect.
10. Exec: `channel_open_session`, `Channel::exec(want_reply, cmd)` (`RU:src/channels/mod.rs:542`), `wait()` yielding `ChannelMsg::Data`, `ExtendedData { ext: 1 }` (stderr), `ExitStatus` (`:657`, `:95`). Run: `echo out; echo err >&2; exit 7` gave exit 7 and both streams.
11. `channel_open_direct_streamlocal(path)` (`RU:src/client/mod.rs:913`); `Channel::into_stream()` gives `ChannelStream<Msg>` (`RU:src/channels/mod.rs:663`) implementing tokio `AsyncRead` and `AsyncWrite` (`RU:src/channels/channel_stream.rs:28`, `:41`); it is `Unpin + Send + 'static` by compile of the trial, and dropping it closes the channel (`ChannelCloseOnDrop`, `:16`).
12. `tcpip_forward(address, 0)` returns the port sshd bound (`RU:src/client/mod.rs:935-958`), `cancel_tcpip_forward` (`:961`). Each forwarded connection calls `Handler::server_channel_open_forwarded_tcpip(channel, connected, port, originator, port, reply: ChannelOpenHandle, session)` (`:2960-2975`); the handler calls `reply.accept().await` and serves `channel.into_stream()`, dropping `reply` rejects (`RU:src/lib_inner.rs:596-606`). The default accepts and drops the channel.
13. SFTP: `channel.request_subsystem(true, "sftp")` (`RU:src/channels/mod.rs:552`), `SftpSession::new(channel.into_stream())` (`SFTP:src/client/session.rs:39`). A mode at creation: `open_with_flags_and_attributes(path, CREATE|TRUNCATE|WRITE, FileAttributes { permissions: Some(0o640), .. })` (`:126`); `write(path, data)` is create, write, close with no mode (`:167-171`). No atomic write: `posix_rename` (`posix-rename@openssh.com`, replaces the target, `Ok(false)` where unsupported, `:279-294`) or `rename` (`:230`) is a second call. Run: mode 0640 held under umask 0022, `posix_rename` supported on OpenSSH 10.3p1. `Config::request_timeout_secs` 10 by default (`SFTP:src/client/mod.rs:43`, `:53`).
14. Settles one-machine.md 09's SFTP row: as the non-root `deploy`, an SFTP write to `/etc/unit.service` answered `Permission denied` (run), so root-owned files need an exec channel with `sudo` or a root login.

## Crypto features

15. `russh` default features are `flate2`, `aws-lc-rs`, `rsa` (`RU:Cargo.toml:39-43`); `ring` and `aws-lc-rs` are separate features (`:38`, `:46`), and with neither it stops at `compile_error!` (`RU:src/lib.rs:90-93`). With both, `aws-lc-rs` wins (`RU:src/cipher/mod.rs:26`, `:33`).
16. `aws-lc-rs` is `>= 1.16.2` with `alloc` and `aws-lc-sys` (`RU:Cargo.toml:166-173`), so it unifies with the workspace's 1.19.0 and `aws-lc-sys` 0.47.0 (HEAD `Cargo.lock`).

## Bans

17. deny, `russh` `default-features = false, features = ["aws-lc-rs"]`, `russh-sftp` `default-features = false`, over every target (the repository's `deny.toml` holds no `[graph] targets`): bans and advisories FAIL on `chrono` 0.4.45 alone, path `chrono <- russh-util 0.52.0 <- russh 0.65.4`, banned (`deny.toml:45`) and RUSTSEC-2026-0543 unmaintained. That `chrono` is a `wasm32` dependency alone (`UT:Cargo.toml:48`). No duplicate, license, or source failure.
18. Same, with `cargo deny -t` for each of the five targets of `rust-toolchain.toml`: advisories, bans, licenses, sources all ok. `-t x86_64-pc-windows-msvc` alone: ok.
19. `["aws-lc-rs", "rsa"]`, `["aws-lc-rs", "flate2"]`, and default features: same as rows 17 and 18 (fail all-targets on `chrono`, pass on the five).
20. `["ring"]`: on the five targets bans fail on `getrandom` 0.2.17 (`ring` 0.17.14) beside 0.4.3 (`crypto-bigint` 0.7.11 under `russh`'s curves); over all targets also `windows-sys` 0.52.0 (`ring`) beside 0.61.2 (`errno`, `rustix`, `tokio`), and `chrono`. `ring` cannot enter.
21. Crates added on top of the workspace by the passing set: 81 on `aarch64-apple-darwin`, 82 on `x86_64-unknown-linux-musl` (`curve25519-dalek-derive`), beside the member itself (`cargo tree`, `probe-*.txt` against `ws-*.txt`). Among them `ssh-key` (prerelease), `p256`/`p384`/`p521`, `ml-kem`, `nix`, `dashmap`, `delegate`, `enum_dispatch`, `scrypt`, `argon2`, `md5`, `sha1`. `russh-sftp` names `jiff`, no `chrono` (`SFTP:Cargo.toml:69`); `async-trait` optional and off.

## Trial (run, Colima's Docker 29.5.2 hosting `docker:29.10.0-dind` with OpenSSH 10.3p1 as the machine, user `deploy` in group `docker`, sshd on 127.0.0.1)

22. connect, kex, and host key read from the container: 0.084 s; the same with a wrong expected key: refused, 0.087 s.
23. Key-file auth 0.022 s; `docker version` by exec: `29.10.0 1.57`, groups `deploy docker`, 0.085 s.
24. Direct-streamlocal to `/var/run/docker.sock`, hyper HTTP/1: `GET /_ping` 200 `OK` 0.007 s; `GET /v1.53/version` 200 0.015 s.
25. `bollard` 0.21.1 through the drivers transport with `UnixStream::connect` replaced by `channel_open_direct_streamlocal(...).into_stream()`: ping 0.004 s, version 0.012 s, pull `busybox@sha256:80e38f9a…` from Docker Hub 7.29 s, then create, start, attached exec (an upgraded connection), wait (exit 0), logs, remove: 3.55 s (1 s of it the container's sleep).
26. h2c with prior knowledge over the same channel: `POST /moby.buildkit.v1.Control/ListWorkers` answered 200, `grpc-status: 0`, 761 bytes, 0.159 s. This settles the second unverified row of `docker-api-150-newest.md` 07 for a `russh` channel.
27. Remote forward: `tcpip_forward("127.0.0.1", 0)` returned 43901 under `GatewayPorts no`; the machine's `docker pull -q 127.0.0.1:43901/trial/busybox:1` reached a `registry:3.1.2` on the Mac through the handler, two forwarded channels, exit 0, digest `sha256:073a8274…`, 0.439 s, with no `insecure-registries` set. Layers were already held from row 25, so the bytes moved were manifests and config. Cancel 0.015 s.
28. With `AllowStreamLocalForwarding no`: direct-streamlocal answered `Failed to open channel (ConnectFailed)`; exec `docker system dial-stdio` plus `into_stream` served `GET /_ping` 200 (0.063 s) and `/v1.53/version` 200 (0.147 s).
29. Defaults of `sshd -T` with each distribution's own `sshd_config`: Debian 13 (OpenSSH 10.0p2) and Ubuntu 26.04 (10.2p1) `allowtcpforwarding yes`, `allowstreamlocalforwarding yes`, `gatewayports no`; Alpine (10.3p1) `allowtcpforwarding no` from its shipped `sshd_config:92` and `allowstreamlocalforwarding yes`. Streamlocal forwarding is allowed for a non-root user by default on all three.
30. Whole trial 12.65 s, 7.3 s of it the Hub pull.

## bollard

31. `crates/drivers/src/docker.rs` `reached` needs only its stream changed: `CustomTransport` wants `Fn(BollardRequest) -> Future<Output = Result<Response<Incoming>, Error>> + Send + 'static` (`BO:src/docker.rs:136-140`); the closure holds an `Arc<Handle<_>>`, maps `russh::Error` with `io::Error::other`, and keeps the URI rewrite, `Host`, `http1::handshake`, and `with_upgrades` as written (run, row 25). One request is one channel, as decision 395 is one connection.

## Unverified

32. A remote-forward pull that moves whole layers, and its throughput over one connection (trial [23] scale), was not run.
33. A rented or Lima guest with systemd, `sudo`, and the group change of a new connection (trial [21]) was not run; the machine was a container.
34. `russh-config` 0.65.3 was not read in source.
35. Behavior of keepalive on a dead peer (`keepalive_max` reached) was not provoked.
36. Build cache of the trial image's `docker build` stays in Colima's builder; `docker builder prune` would also remove the owner's own cache, so it was left.
