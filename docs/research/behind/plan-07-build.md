# Build route facts, 2026-11-24

Open row [120]. Sources: `moby@docker-v29.10.1`, `buildkit@v0.35.1`, `buildx@v0.39.1` (shallow clones under `src/`), crates under `~/.cargo/registry/src` and `crates-src/`. Runs: Colima's Docker 29.5.2 at API 1.54, embedded BuildKit v0.30.0, git 2.56.1, cargo-deny 0.21.0. Every object was named `zirbana-trial-build-…` and removed. Docker's image set and volume count (26) matched the counts taken before. Colima, `~/.lima`, `~/.ssh`, Docker's settings, and launchd were not touched.

## 1. Docker's BuildKit on its own socket

1. The newest Engine is `docker-v29.10.1`, published 2026-11-24T21:49:50Z (`gh api repos/moby/moby/releases`). Its predecessor is 29.10.0 of 2026-11-16, and no `docker-v30*` tag exists (`git ls-remote`). It serves API 1.57 with a minimum of 1.40 (`moby@docker-v29.10.1 daemon/config/config.go:64,69`) and vendors BuildKit v0.35.1 (`go.mod:67`). BuildKit v0.35.1 and buildx v0.39.1 were both released 2026-11-19.
2. The route is no path. The HTTP server enables HTTP/1, HTTP/2, and unencrypted HTTP/2 (`daemon/command/daemon.go:345-348`) and registers BuildKit's controller on a gRPC server (`:356-357`, `daemon/internal/builder-next/builder.go:149-151` → `control.go:188-189`). Each request with `ProtoMajor == 2` and a `Content-Type` that starts `application/grpc` goes to that server, and every other request goes to the REST mux (`daemon/command/httphandler.go:38-47`). The REST mux alone carries a `/v1.xx` prefix, so no API version gates the route. The release that serves it is 29.2.0 (`research/behind/docker-api-150-newest.md` 4.1).
3. `Control.Session` is served on that same gRPC server (`vendor/github.com/moby/buildkit/control/control.go:628-640`). The deprecated `/grpc` route (an HTTP/1.1 `Upgrade: h2c`) and `/session` route are still registered at 29.10.1 (`daemon.go:855,864`; `daemon/server/router/grpc/grpc_routes.go:41-49`).
4. A session is needed only for a secret, for a local context or Dockerfile, and for registry credentials. From the dockerui source:
   - A Git `context` makes the Git checkout both the context and the Dockerfile (`buildkit@v0.35.1 frontend/dockerui/context.go:95-107`)
   - `dockerfilekey` forces a local Dockerfile read through the session (`:81-84`, `config.go:342-380`)
   - Frontend inputs, which are LLB definitions sent in `SolveRequest.frontend_inputs`, supply the Dockerfile and context with no session (`context.go:150-165`)
5. Run: a Rust probe sent one `Control.Solve` over gRPC on Colima's socket, h2c with prior knowledge and no session. It used `bollard-buildkit-proto` 0.9.2 with a `tonic` 0.14.9 channel over a `UnixStream` connector. `ListWorkers` answered the `containerd` worker. The solve sent:
   - the Dockerfile inline as frontend input `dockerfile`, a one-op `Mkfile` definition
   - `FROM scratch AS src; ADD ${SOURCE} /` with `SOURCE=git://host.lima.internal:9419/mono?ref=refs/zirbana/snapshots/<tree>&checksum=<commit>`
   - a `RUN --mount=type=cache`
   - exporter `moby` with `name`

   It answered `containerimage.digest` `sha256:81eacb44…`, the tagged image ran, and solves took 3.43 s and then 2.37 s. A wrong checksum was refused in 1.24 s with `expected checksum to match a542b5be…, got 222106ae…`. `RUN --mount=type=secret` was refused in 1.53 s with `no active sessions`. No image was tagged for either refusal (`grpcprobe/src/main.rs`).
6. A definition sent with an empty `metadata` map is refused with `invalid nil input definition to definition op`. `Definition.IsNil` is `m == nil || m.Metadata == nil` (`buildkit@v0.35.1 solver/pb/ops.go:5-7`), and proto3 sends no empty map, so each definition carries at least one `OpMetadata` entry. Run: the probe failed until one was added.
7. buildx v0.39.1's `docker` driver still dials `/grpc` with `h2c` and dials sessions over `/session` (`buildx@v0.39.1 driver/docker/driver.go:63-75`). Native gRPC pull requests docker/buildx#3369 and #3780 are both open and unmerged (`gh api`). This corrects the claim in `docker-api-150-newest.md` 4.1 that buildx's docker driver "takes the same route": on a daemon that drops `/grpc`, buildx v0.39.1 would fail.

## 2. Rust BuildKit clients, and the bans

`cargo deny check` was run in a copy of HEAD with one member `crates/probe` added per candidate. bollard and hyper were also tried through `crates/drivers` to remove two artifacts: a wrapper ban and a `workspace-duplicate`. Logs are in `deny/*.log`. HEAD alone passes.

| Crate | Newest, date | Dials | Pulls | Bans |
|:--|:--|:--|:--|:--|
| `bollard` | 0.21.1, 2026-08-16. No prerelease. `master` `b12ebd0` is 0.22.0, unreleased | `/grpc` and `/session` with `Upgrade: h2c` (`bollard-0.21.1 src/grpc/mod.rs:913-920`, `grpc/driver/moby.rs:66-73`). `master` is the same (`src/grpc/mod.rs:1959-1966`), and no open pull request adds native h2c | `tonic` 0.14.9, `prost` 0.14.6, `axum` 0.8.9, `tower` 0.5.3, `h2` 0.4.21 | `buildkit_providerless`: anyhow alone (prost-derive). It still needs `time` or `chrono` to compile (`build-input.md` 17) |
| `bollard-next` (fork) | 0.22.1, 2026-10-27 | `/grpc` and `/session` (`src/grpc/mod.rs:1966-1973`, `grpc/driver/moby.rs:76-83`) | same | anyhow; `io-lifetimes` 2.0.4 (fs-set-times 0.20.3) / 3.0.1 (cap-fs-ext 4.0.3); `windows-sys` 0.52.0 / 0.61.2; `base64` |
| `bollard-buildkit-proto` | 0.9.2, 2026-10-18 | none of its own | `tonic` 0.14 with default features (router, axum 0.8.9), `tonic-prost`, `prost` 0.14 | anyhow alone |
| `bollard-llb` | 0.1.0, 2026-10-12 | none | `prost` | anyhow; `sha2` 0.10.9 (bollard-llb) / 0.11.1 (zirbana-drivers), and `digest`, `block-buffer`, `crypto-common`, `cpufeatures` |
| `buildkit-client`, `bkit` (same source) | 0.1.4 and 0.1.3, 2025-11-10 | TCP `Endpoint::connect` alone (`client.rs:29-38`) | `tonic` 0.12.3, `prost` 0.13.5, `tower` 0.4.13 and 0.5.3 | anyhow, `openssl-sys` 0.9.118, `reqwest` 0.12.28, and 12 duplicate pairs |
| `buildkit-rs` | 0.1.0, 2023-04-11 | — | `tonic` 0.8.3, `hyper` 0.14 | advisories FAILED, 25 duplicates |
| `buildkit-proto` | 0.2.0, 2020-03-04 | — | `tonic` 0.1.1, `tokio` 0.2 | advisories FAILED, 26 duplicates |
| `wfe-buildkit-protos` | 1.11.4, 2026-09-22 | — | tonic 0.14 | anyhow; `prettyplease` 0.2.37 (tonic-build) / 0.3.0 (prost-build); `hashbrown` |
| `moby-buildkit-v1` | absent on crates.io (404) | | | |
| `tonic` 0.14.9 (2026-10-29) + `tonic-prost` 0.14.9 + `prost` 0.14.6 (2026-11-12), `channel`+`codegen` | — | — | `h2` 0.4.21, `tower` 0.5.3, `hyper` 1.13.0, no axum | anyhow alone |
| same, `codegen` alone, with `hyper` `http2` in `drivers` | — | — | no tower, no axum | anyhow alone |

8. Every prost-based crate fails on one pair: `anyhow 1.0.105 ← prost-derive 0.14.6` (`deny/tonic-channel.log:9-14`, `prost-derive-0.14.6/Cargo.toml [dependencies.anyhow] 1.0.1`). A `derive` feature is required by generated messages. Passing it needs `{ crate = "anyhow", wrappers = ["prost-derive"] }`.
9. With that one exception, `bollard-buildkit-proto` 0.9.2 + `tonic` + `prost` adds no second version of any crate beside HEAD's graph, and neither `time` nor `chrono` (runs above).

## 3. gix

10. `gix` 0.91.0, 2026-11-22, is the newest release (crates.io API).
11. The fewest features are `default-features = false, features = ["status", "sha1"]`. `status` brings `dirwalk`, `attributes` (with `gix-filter` and `gix-pathspec`), `index`, and `blob-diff` (`gix-0.91.0/Cargo.toml [features]`). Run: `gixprobe` compiled at exactly those features.
12. The probe's members are:
    - `gix::open`
    - `head_commit`
    - `filter_pipeline(None)` → `worktree_file_to_object(rela_path, &index)` (`gix-0.91.0 src/filter.rs:159`)
    - `tree_index_status(&head_tree, &index, None, TrackRenames::Disabled, cb)` with no pathspec (`src/status/tree_index.rs:41-52`)
    - `status(Discard).untracked_files(Files).index_worktree_rewrites(None).into_index_worktree_iter(pathspecs)` (`src/status/index_worktree.rs:635`)
    - `edit_tree(head_tree).upsert/remove/write` (`src/repository/object.rs:19`)
    - `commit_as(…, "refs/zirbana/snapshots/<tree>", …, tree, [HEAD])`, which writes the commit and the ref together (`object.rs:334`), or `reference(name, HEAD, PreviousValue::Any, …)` for a clean tree
13. Run: the probe ran on a repository holding a modified file, an untracked file, an ignored `*.log` file, an index change inside the pathspec, an index change outside it, and a worktree change outside it, with pathspec `apps`. It wrote tree `a4597e9c…`. That equals `git add -A -- apps` on a copied index followed by `write-tree`, and `.git/index`'s hash did not change. The first form, `status().into_iter(patterns)`, applied the pathspec to the tree-index half too, dropped the staged `root.txt`, and gave `f65871d7…`. Only the split form matches `DESIGN.md` 09.1.
14. Bans: gix fails by itself. The same duplicates appear in a standalone crate (`cargo tree -d`), so they are not an interaction with HEAD:
    - `hashbrown` 0.14.5 (dashmap 6.2.1 ← gix-tempfile 27.0.0), 0.16.1 (clru 0.6.3 ← gix-pack 0.78.0), and 0.17.2 (gix-hashtable 0.19.0)
    - `parking_lot` 0.12.5 (prodash 31.0.1 ← gix-utils 0.5.3) and 0.13.0 (gix-hashtable)
    - `lock_api` 0.4.14 / 0.5.0, `parking_lot_core` 0.9.12 / 0.10.0, `redox_syscall` 0.5.18 / 0.9.5

    No gix feature removes them: gix-tempfile enables dashmap's default, and gix-lock enables prodash's default (`cargo tree -e features`). Newer releases do not help: prodash 31.0.1 and clru 0.6.3 are newest, and dashmap 7.0.0-rc2 is a prerelease not yet taken.

## 4. Trials

15. Snapshot repository: `trial/repos/mono`, tree `a542b5be…`, commit `222106ae…`, ref `refs/zirbana/snapshots/<tree>`. `git daemon` served it on 127.0.0.1:9419, and the guest reached `host.lima.internal:9419`.
16. Route (a), quiet `/v1.53/build?version=2&q=1&remote=git://host.lima.internal:9419/mono%23refs/zirbana/snapshots/<tree>` with an empty body, built the `Dockerfile` committed in the snapshot with a cache mount. It answered `{"stream":"sha256:81eacb44…"}` in 0.92 s, then 0.55 s cached. It cannot take an inline Dockerfile: `remote` becomes the frontend's `context` (`moby builder-next/builder.go:327-336`), the Git context supplies the Dockerfile, and `/build` cannot set `dockerfilekey` (`build-input.md` 13). The quiet route with an inline Dockerfile stays the `ADD ${SOURCE}` form already in the live case.
17. Route (b), `docker buildx build --builder colima --progress=quiet --secret id=token,src=… -f - git://…#refs/zirbana/snapshots/<tree>`, took the Dockerfile on stdin and served a Git context, the secret, and a cache mount. The cache mount was shared with routes (a) and gRPC, and `/runs` read 2. Its first build took 5.40 s with Id `sha256:4bce8cc5…`. Its second took 0.56 s, all cached, with Id `sha256:b9f50093…`. The Id changes per build because buildx attaches a provenance attestation by default on the containerd store.
18. Route gRPC (row 5) and route (a) made the same image Id, `81eacb44…`. Their final-stage layers and config are equal, and `COPY` keys are content-based.
19. Registry: `registry:3` ran as `zirbana-trial-build-registry` on `127.0.0.1:5055`. `docker push 127.0.0.1:5055/zirbana-trial-build-app:1` gave `digest: sha256:81eacb44…` in 0.22 s, with `Docker-Content-Digest` the same and media type `application/vnd.docker.distribution.manifest.v2+json`. Every tag was then removed and the image `Deleted`. `docker pull …@sha256:81eacb44…` took 0.18 s, its Id and `RepoDigests` equal the pushed digest, and it ran. The Mac also reached the registry at 127.0.0.1:5055 through Lima's port forward.

## 5. Removing old images

20. `GET /images/json` writes `Containers: -1` below 1.51 (`moby@docker-v29.10.1 daemon/server/router/image/image_routes.go:521,539-540`). Run: `/v1.50` read -1 and `/v1.51` read 1 for an image a created container uses. It read 0 for an image used only as an image mount by another container: the count ignores image mounts.
21. `DELETE /images/{name}` without `force` answered 409 in two cases (`daemon/containerd/image_delete.go:144-182`, mounts at `:159-164`):
    - a created container: `conflict: unable to delete … (must be forced) - container b3e5431ff187 is using its referenced image 8ae346207fd5`
    - an image-mount user: the same 409 naming that container

    With `force=1` on an image a running container uses, it answered 200 `Untagged` alone. The content stayed as a dangling image with `Containers: 2`.
22. `POST /images/prune` accepts the filters `dangling`, `label`, `label!`, and `until` (`daemon/containerd/image_prune.go:28-31`). `dangling=false` considers every image (`:50`, `:116`). The in-use check reads only each container's `ImageID` and `Config.Image`, never its `MountPoints` (`:158-213`).
23. Run: a prune with `{"dangling":["false"],"label":["zirbana-trial-build=1"],"until":["2030-01-01T00:00:00Z"]}` gave these results:
    - It deleted an unused labelled image
    - It deleted the image that a stopped container mounted with `type=image`, which `DELETE` had refused
    - It kept the image a container ran
    - The mounting container still started and exited 0
    - A new `--mount type=image` of the deleted digest failed

## 6. PostgreSQL upgrade by image mount

24. `Mounts[].Type = "image"` needs API 1.48: below it the daemon answers `Mount type "Image" needs API v1.48 or newer` (`daemon/server/router/container/container_routes.go:725-728`). The "Image mount is an experimental feature" warning is at `moby@docker-v29.5.2 daemon/container.go:267` and is gone at 29.10.1, where `rg experimental daemon/container.go` finds nothing.
25. Run: `pg_upgrade --link --jobs 2` ran in `postgres:19` (`sha256:4ae330eb…`, 19.0-2.pgdg13+1) with `usr/lib/postgresql/18` and `usr/share/postgresql/18` mounted from `postgres:18` (`sha256:c6993038…`) by `image-subpath`, over one volume at `/var/lib/postgresql`. It upgraded an 18 cluster of 1000 rows, and 19.0 answered `count(*)` 1000. The container took 7.5 s. Nine of the new cluster's 902 data files had more than one link, both data folders sat on one device, and the old cluster's `pg_control` became `pg_control.old`.

## 7. Unverified

- A session served over `Control.Session` on the socket, with a secret provider and file sync: the case to write is the probe of row 5 opening `Control.Session` with the `X-Docker-Expose-Session-*` headers and serving `moby.buildkit.secrets.v1.Secrets` inside the stream
- h2c with prior knowledge through a `russh` forward of a machine's socket
- `FROM` an image the store does not hold, over the gRPC route with no session
- Docker 29.10.1 itself; every run here was on 29.5.2 with BuildKit v0.30.0
- Whether a prune leaves a running upgrade container's mount intact (only a stopped container was tried)
