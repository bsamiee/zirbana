BASE: `a2fe3f0`. I wrote own.patch by replaying my edits on that HEAD, and it applies to a fresh export: `SCRATCH/agents/front-07-s10/own.patch`. An app image built on this Mac now reaches lucky by digest through the tunnel and runs there. Both live cases pass, and so does every check on a fresh export of HEAD with the patch applied.

**1. What a consumer can do now**
- `docker::registry::served(&Docker)` starts the tunnelled registry `zirbana.registry`. It is pinned, published on 127.0.0.1 at a port Docker draws, keeps a named volume, and answers once `GET /v2/` returns 200.
- `pushed(...)` pushes an image id under a temporary tag, removes the tag, and reads the manifest back. It answers `Digests<String>`: the manifest digest as the SHA-256 of its bytes, and the config digest it names.
- `planner::docker::tunnelled(...)` gives the image a machine pulls: `127.0.0.1:<port>/<backend>/<app>@<manifest>`, held under the digest its store uses (manifest under containerd, config under a graph driver). A create that names that id names no port.
- A daemon that pulls no plain HTTP from loopback is refused with `Untunnelled`, naming `insecure-registries` and `127.0.0.0/8` (gap 04.10 [04]).
- **Live:** `registry_reaches_a_machine::an_image_built_here_runs_on_a_machine...` passed on lucky (2.6 s pull, file read back). `...a_docker_listing_insecure_registries...` passed on two `docker:29.10.0-dind` daemons, one with no setting and one with `--insecure-registry`.

**2. Capabilities, before → after**
- Registry, push and pull by digest: absent → whole.
- Refusal of a daemon without loopback: absent → whole.
- Builds for the machine's platform: absent → whole.
- Pruning old release images (gap [03]): absent and not built. No decision states `keep.json`, its writer belongs to S5/S13, and the system-scope `tend` on a machine is still owed.

**3. Items added**
- `Daemon.loopback`, set by `daemon()` from `/info`'s `InsecureRegistryCIDRs`.
- `Untunnelled` and `DriverError::Untunnelled`; the CLI exits with `Config` for it.
- `Digests<D = &'static str>`, made generic so one type holds both pinned and pushed digests.
- `docker/registry.rs` with `registry.pin`.
- `solve::App.platform`.

**4. Choices the decisions did not state**
- **Platform fault in S9's landed solve:** an image built here was arm64 and lucky (amd64) could not start it (exit 255). I fixed it as you said, by exact edits beside the `bases` rebuild. The solve now sends the frontend `platform`, and pulls each base for the target platform and the daemon's own. The solve's other callers now pass their builder's platform.
- **Pushback on gap [04]:** I read `/info`'s registry config instead of `/etc/docker/daemon.json`. It also covers `--insecure-registry` flags and older releases, which is how Moby decides (`daemon/pkg/registry/config.go:142-184`).
- **Pin:** `ghcr.io/distribution/distribution:3.1.2@sha256:d106962e…`, the project's own GHCR image under decision [524], not the library `registry:3.1.2`.

**5. What later slices read:** S13 reads `served`, `pushed` and `tunnelled`, and creates app containers from `image.name`. S5 reads `Daemon.loopback` at planning.

**6. `[FRONT]` cell:** "Open: slices S1, S2, S3, S6, S7, S8, S9, and S10 landed (S10: the tunnelled registry served and pushed by `docker::registry`, an app image planned by `planner::docker::tunnelled` and built for its machine's platform, a Docker without loopback refused, trial 06's registry half a case of `live`); owed: gap 04.10 [03]'s pruning of old images, S7's port kept per repository, S8's uv and .NET closures, and every other slice"

**Breaks:** 7 rows in `SCRATCH/agents/front-07-s10/breaks.tsv`, all new tests, all red: three planner breaks, plus no platform, wrong manifest bytes, a registry never matching its pin, and an empty insecure list read as loopback.

**Checks** (fresh export of HEAD with own.patch): `cargo metadata --locked` 0, fmt 0, workspace clippy 0, dylint 0, doc 0, nextest 0 (2417 passed). No TypeScript or Python changed. Shared rows: `.config/nextest.toml` (one override), and `mod` lines in `tests/src/lib.rs` and `live.rs`.

**Amends**
- Decision [214]: "an app image is hashed as the `sha256:<digest>` its store names it by, naming no registry or port".
- Gap 04.10 [01]: the pin text above.
- Gap 04.10 [04]: "refused at planning from `/info`'s `InsecureRegistryCIDRs` lacking 127.0.0.1".

**Machines and leftovers**
- I removed every object I made, here and on lucky, and ran no prune.
- Here: images pulled and removed were `distribution:3.1.2` and `busybox:1.37.0`. `docker:29.10.0-dind` was already held. Colima, `~/.lima`, `~/.docker`, `~/.ssh` and launchd are unchanged by me.
- Lucky: it holds about 380 MB of build cache from my run of S9's machine case, which only a prune removes. `node:26.13.1-slim` and `static-web-server` on lucky came from another agent.
- **Checkout differs from own.patch:** in the checkout, `solve.rs` and the three live callers also carry the `bases` field. own.patch, written on HEAD, has no `bases`.
- `ssh_reaches_docker_on_a_machine`'s hand-run registry case is now covered by the new live case. It could go, but I did not delete it (it is not mine).

Unverified: a push from a graph-driver store and a pull onto a graph-driver machine. Settled by the first case against a daemon on a graph driver.
