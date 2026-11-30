# [TEST_ARCHITECTURE]

How twelve comparable projects lay out and select their tests, read on 2026-11-29 from a shallow clone of each repository's default branch at the commit section 01 names. Four are infrastructure engines (OpenTofu, Pulumi, Alchemy, Aspire) and eight are Rust workspaces or crates of similar weight (Omicron, Restate, Temporal's `sdk-core`, uv, Biome, Bollard, kube-rs, testcontainers-rs). Every cell names its source as a path inside that project's repository at the commit section 01 states, with a line number where one line settles the fact. Counts come from `rg -l` and `fd` over the clone, so each counts files, not tests. Zirbana's gate (`mise run gate`, `docs/STANDARD.md` section 01) runs `cargo insta test` under nextest, `pytest`, `tsc --build` over fixtures, and a metrics test, so this survey asks how these projects split the same kinds of test. It records facts and designs no layout.

## [01]-[SOURCES]

| [INDEX] | [KEY]    | [REPOSITORY]                       | [COMMIT_DATE] | [LANGUAGES_UNDER_TEST]                 |
| :-----: | :------- | :--------------------------------- | :------------ | :------------------------------------- |
|  [01]   | TOFU     | `opentofu/opentofu`                | 2026-11-27    | Go                                     |
|  [02]   | PULUMI   | `pulumi/pulumi`                    | 2026-11-27    | Go, TypeScript, Python                 |
|  [03]   | ALCHEMY  | `alchemy-run/alchemy`              | 2026-11-28    | TypeScript                             |
|  [04]   | ASPIRE   | `microsoft/aspire`                 | 2026-11-29    | C#, TypeScript, Python, Go, Java, Rust |
|  [05]   | OMICRON  | `oxidecomputer/omicron`            | 2026-11-29    | Rust                                   |
|  [06]   | RESTATE  | `restatedev/restate`               | 2026-11-29    | Rust                                   |
|  [07]   | TEMPORAL | `temporalio/sdk-core`              | 2026-11-26    | Rust, C bridge                         |
|  [08]   | UV       | `astral-sh/uv`                     | 2026-11-29    | Rust                                   |
|  [09]   | BIOME    | `biomejs/biome`                    | 2026-11-30    | Rust, TypeScript                       |
|  [10]   | BOLLARD  | `fussybeaver/bollard`              | 2026-11-29    | Rust                                   |
|  [11]   | KUBE     | `kube-rs/kube`                     | 2026-11-26    | Rust                                   |
|  [12]   | TC       | `testcontainers/testcontainers-rs` | 2026-10-25    | Rust                                   |

[COMMIT]:
- TOFU: `b71d43c2b4cbb781189feb3bd8d4df5aece1924d`
- PULUMI: `dd1fa72bba9c8c294644914226a22b745d8a9247`
- ALCHEMY: `449ba5c01d34686a6ecf0c3438007ee238b58ecc`
- ASPIRE: `865f72b830b5f3680e6af1a67cd5d6dc4f94b2ac`
- OMICRON: `0e39fae915f189ab6ee5c3343411a712d98e7591`
- RESTATE: `74b8c87cd8cd15fdfc28b20fc75212504d585548`
- TEMPORAL: `f6a8f66484fb9eb2353d94d0174bc570085295ec`
- UV: `2bb590d95c7df940359a2c094f33751a2e307d52`
- BIOME: `ba79b0a875ff053a0625c5cf2bbcd3118acb5fb2`
- BOLLARD: `18aaad086e1ff2cd1c4c8d748ac3d1fff17746b6`
- KUBE: `45bb874b3737d43dca7e4bd61cef85e5614a1f1d`
- TC: `86982cd11e59228fab8507dfd1a3422490518ba6`

## [02]-[UNIT_TESTS]

Where tests that need no outside system live, and how the project's own tests are split into compiled units:

| [INDEX] | [KEY]    | [ONE_WORKSPACE_TEST_PACKAGE]                                                                          |
| :-----: | :------- | :---------------------------------------------------------------------------------------------------- |
|  [01]   | TOFU     | None                                                                                                  |
|  [02]   | PULUMI   | `tests/` for CLI integration only, beside per-package unit tests                                      |
|  [03]   | ALCHEMY  | `packages/integration-tests` for every provider suite                                                 |
|  [04]   | ASPIRE   | None                                                                                                  |
|  [05]   | OMICRON  | None for ordinary tests; `live-tests` and `end-to-end-tests` crates for deployed systems (section 03) |
|  [06]   | RESTATE  | None                                                                                                  |
|  [07]   | TEMPORAL | None                                                                                                  |
|  [08]   | UV       | None                                                                                                  |
|  [09]   | BIOME    | None                                                                                                  |
|  [10]   | BOLLARD  | None (one crate)                                                                                      |
|  [11]   | KUBE     | `e2e/` crate for in-cluster runs only (section 03)                                                    |
|  [12]   | TC       | None (one crate)                                                                                      |

[UNIT_TESTS_LIVE]:
- TOFU: `_test.go` beside each source file, run by `go test ./...` (`Makefile:20-21`, `.github/workflows/checks.yml:77`)
- PULUMI: `_test.go` beside source in `pkg/` and `sdk/go`; `sdk/nodejs/tests/*.spec.ts`; `sdk/python/lib/test/` (`conftest.py`)
- ALCHEMY: `packages/alchemy/test/` (160 `.ts` files), a folder apart from `src`, run by `pnpm test` (`package.json` scripts)
- ASPIRE: One test project per shipped project under `tests/` (122 folders), xUnit v3 (`Directory.Packages.props:195`)
- OMICRON: Inline `#[cfg(test)]` in 540 files
- RESTATE: Inline `#[cfg(test)]` in 465 files; `crates/partition-store/src/tests/`
- TEMPORAL: Inline `#[cfg(test)]` in 105 files; `crates/sdk-core/src/core_tests/` against mocked servers from `src/test_help/unit_helpers.rs`
- UV: Inline `#[cfg(test)]` in 212 files
- BIOME: Inline `#[cfg(test)]` in 457 files
- BOLLARD: Inline `#[cfg(test)]` in 41 files
- KUBE: Inline `#[cfg(test)]` in 68 files; `cargo test --workspace --lib` (`justfile:35-39`)
- TC: Inline `#[cfg(test)]` in 18 files

[INTEGRATION_TESTS_OF_ONE_UNIT]:
- TOFU: Same package: `internal/tofu/testdata` holds 394 case directories
- PULUMI: `tests/` is its own Go module (`tests/go.mod`) that drives the built CLI
- ALCHEMY: `packages/integration-tests/test/` (5,701 `.ts` files), a package of its own
- ASPIRE: Same project: `tests/Aspire.Hosting.PostgreSQL.Tests/` holds unit classes and `PostgresFunctionalTests.cs`
- OMICRON: `tests/` in 38 crates; Nexus builds one binary, `nexus/tests/test_all.rs` holding `mod integration_tests` over 60 files
- RESTATE: `tests/` in 13 places, `server/tests/{cluster,raft_metadata_cluster,replicated_loglet}.rs`
- TEMPORAL: `[[test]]` targets of `crates/sdk-core/Cargo.toml:204-274` (`integ_tests`, `heavy_tests`, `manual_tests`, `cloud_tests`, `wasm_workflow_tests`), each one binary over a folder
- UV: `crates/uv/tests/<subject>/main.rs`, one binary per subject folder (`pip`, `lock`, `sync`, `python`, `tool`, `workspace`, `it`, and five more)
- BIOME: `tests/` in 41 of 107 crates, e.g. `crates/biome_js_analyze/tests/spec_tests.rs`; `crates/biome_cli/tests/main.rs`
- BOLLARD: `tests/<subject>_test.rs`, 22 binaries (`container_test.rs`, `image_test.rs`, `swarm_test.rs`, …)
- KUBE: `kube-derive/tests` is the only member with `tests/` (`justfile:43`)
- TC: `testcontainers/tests/{async_runner,sync_runner,host_port_exposure,dual_stack_host_ports,watchdog}.rs`

## [03]-[REAL_SYSTEMS]

Where tests that reach a real system live, which system they reach, and how they start it:

| [INDEX] | [KEY]    | [SYSTEM_REACHED]                                                                                   |
| :-----: | :------- | :------------------------------------------------------------------------------------------------- |
|  [01]   | TOFU     | Registry and network (e2e); S3, GCS, Azure, Postgres, Consul, Kubernetes (backends)                |
|  [02]   | PULUMI   | Built CLI and language hosts, a local backend, and Pulumi Cloud where a token is set               |
|  [03]   | ALCHEMY  | Real AWS, Cloudflare, GCP, and the rest, on a `testing` profile; Floci as a local AWS emulator     |
|  [04]   | ASPIRE   | Docker or Podman, Testcontainers, Playwright; real Azure for deployment tests                      |
|  [05]   | OMICRON  | Real CockroachDB, ClickHouse, Dendrite, Maghemite binaries; simulated sled agents; a deployed rack |
|  [06]   | RESTATE  | Real `restate-server` processes in a local cluster; the Docker image                               |
|  [07]   | TEMPORAL | Temporal dev server downloaded by the runner; Temporal Cloud                                       |
|  [08]   | UV       | Real PyPI, crates.io, Git, R2, local and managed Python interpreters; vendor package indexes       |
|  [09]   | BIOME    | Built `biome` binary; upstream conformance suites in Git submodules                                |
|  [10]   | BOLLARD  | Real Docker daemon over unix, http, ssl, ssh; a `registry:2`; swarm; Podman                        |
|  [11]   | KUBE     | K3d cluster                                                                                        |
|  [12]   | TC       | Real Docker daemon; images built from `testimages/`                                                |

[WHERE]:
- TOFU: `internal/command/e2etest/`; backend packages `internal/backend/remote-state/{s3,gcs,azure,pg,consul,kubernetes}`; KMS key providers
- PULUMI: `tests/integration/` (`integration_<lang>_test.go`, `integration_<lang>_acceptance_test.go`); `tests/smoke/`
- ALCHEMY: `packages/integration-tests/test/<Vendor>/<Service>/*.test.ts`
- ASPIRE: `*FunctionalTests.cs` inside each test project; `tests/Aspire.Cli.EndToEnd.Tests`; `tests/Aspire.Deployment.EndToEnd.Tests`
- OMICRON: Every crate's `tests/`; `live-tests/` and `end-to-end-tests/` crates
- RESTATE: `server/tests/*.rs`; e2e suite in the separate `restatedev/e2e` repository
- TEMPORAL: `crates/sdk-core/tests/{integ_tests,heavy_tests,shared_tests}/`, `cloud_tests.rs`
- UV: Same `crates/uv/tests/` binaries as offline tests; `test-integration.yml`, `test-system.yml`, `test-ecosystem.yml` jobs
- BIOME: `e2e-tests/` (shell cases); `xtask/coverage`
- BOLLARD: Every file of `tests/`
- KUBE: `#[ignore = "needs cluster …"]` tests inline in `kube/src/lib.rs`, `kube-client/src/api/entry.rs`; `e2e/{boot,job}.rs`
- TC: Every file of `testcontainers/tests/`

[HOW_IT_IS_STARTED]:
- TOFU: `TestMain` compiles `tofu` with `e2e.GoBuild` (`internal/command/e2etest/main_test.go:53`) and test provider binaries (`provider_plugin_test.go:41-44`); `make test-pg` runs Postgres in `docker run` (`Makefile`)
- PULUMI: `TestMain` installs the binary and a Python provider (`tests/integration/main_test.go:24-30`); `pkg/testing/integration/program.go` runs each program
- ALCHEMY: Each suite deploys and destroys a stack (`Test.make({ providers })`, `test/AWS/AppRunner/IsolatedProjectService.test.ts`); `scripts/test-aws-floci.ts` reruns AWS suites on Floci
- ASPIRE: Hosting tests start containers through the product's own app host; component tests use Testcontainers fixtures (`tests/Aspire.Npgsql.Tests/PostgreSQLContainerFixture.cs`)
- OMICRON: `tools/ci_download_{cockroachdb,clickhouse,…}` fetch binaries, `test-utils/src/dev/{db,clickhouse}.rs` start them; `live-tests/README.adoc` runs against a deployed system
- RESTATE: `restate-local-cluster-runner` (`server/Cargo.toml:72`, `crates/local-cluster-runner`); e2e loads the built image (`.github/workflows/ci.yml:327-370`)
- TEMPORAL: `integ_runner` (`harness = false`, `Cargo.toml:270-274`) downloads and starts an ephemeral server (`tests/runner.rs:12,85`); CI creates and deletes a Cloud namespace (`per-pr.yml:258-277`)
- UV: Tests call live indexes with time pinned by `UV_EXCLUDE_NEWER` at `TEST_TIMESTAMP` (`crates/uv-test/src/lib.rs:46,230`); CI jobs run the built binary against named registries (`test-integration.yml:996-1158`)
- BIOME: `cargo build --bin biome` then `./e2e-tests/test-all.sh` (`pull_request.yml:157-159`); `cargo coverage` over submodules (`parser_conformance.yml:138-153`)
- BOLLARD: `resources/dockerfiles/bin/run_integration_tests.sh` starts a password-protected `registry:2`, pushes images, inits swarm, runs `cargo test` in a container; CircleCI starts `docker:stable-dind` per transport
- KUBE: `nolar/setup-k3d-k3s` in `.github/workflows/ci.yml:176-197`; `e2e` image built from `e2e/Dockerfile` and applied as a Job (`ci.yml:309-336`)
- TC: No setup beyond the runner's Docker (`.github/workflows/ci.yml:73`); `testimages/README.md` keeps build contexts beside the library

## [04]-[SELECTION]

How each project keeps real-system tests out of an ordinary run, and how a run selects them:

| [INDEX] | [KEY]    | [DEFAULT_LOCAL_RUN]                                                   |
| :-----: | :------- | :-------------------------------------------------------------------- |
|  [01]   | TOFU     | Skips network and backend tests                                       |
|  [02]   | PULUMI   | Integration tests run against a local backend                         |
|  [03]   | ALCHEMY  | Live suites run only when named with a profile                        |
|  [04]   | ASPIRE   | Skips container tests when neither `docker` nor `podman` is on `PATH` |
|  [05]   | OMICRON  | Every crate test runs, with real databases; live and e2e excluded     |
|  [06]   | RESTATE  | Every test runs, local clusters included                              |
|  [07]   | TEMPORAL | Skips integration targets                                             |
|  [08]   | UV       | Reaches PyPI, Git, and local Pythons by default                       |
|  [09]   | BIOME    | `cargo nextest run --workspace` runs every Rust test                  |
|  [10]   | BOLLARD  | Needs a local Docker daemon                                           |
|  [11]   | KUBE     | Skips cluster tests                                                   |
|  [12]   | TC       | Needs a local Docker daemon                                           |

[MECHANISM]:
- TOFU: Env var: network tests `t.Skip` unless `TF_ACC` is set, "the flag normally used for acceptance tests"; backends skip unless `TF_ACC` or a per-backend var (`TF_S3_TEST`, `TF_PG_TEST`, `TF_K8S_TEST`, `TF_CONSUL_TEST`)
- PULUMI: Env var and make target: `PULUMI_INTEGRATION_TESTS=<subset>` per language (`make test_integration_<lang>`); Cloud tests skip without `PULUMI_ACCESS_TOKEN`; CI partitions packages with `gotestsum tool ci-matrix`
- ALCHEMY: Separate package and command (`pnpm test` vs `pnpm test:integration`); `--profile testing` picks the cloud account; `skipIf(process.env.FAST)` and per-suite vars; tags with a filter grammar
- ASPIRE: xUnit traits: `[RequiresFeature(TestFeature.ContainerRuntime)]` adds `category=failing` when unsupported, filtered by `--filter-not-trait "category=failing"`; `[OuterloopTest]`, `[QuarantinedTest]`; per-project `RunOnGithubActionsLinux`
- OMICRON:
  - Separate crates, kept out of a run by nextest's `default-filter` alone
  - Both stay in `default-members` (`Cargo.toml:201-401` lists them at lines 268 and 292), though both READMEs say they are left out
  - `[profile.live-tests]` selects them
  - Test group serializes them
- RESTATE: None inside the repository: cluster tests run with the rest under `cargo nextest run`; e2e and SDK suites live in other repositories
- TEMPORAL: Cargo targets: `[[test]] test = false` with `required-features`, so `cargo test` skips them; the `cargo integ-test` alias in `.cargo/config.toml` enables features and runs `integ_runner`
- UV: Cargo features, one per outside system (`test-pypi`, `test-git`, `test-python`, `test-r2`, `test-crates-io`, …), on by default through `test-defaults`, gating modules with `#[cfg(feature = …)]`; CI turns sets off per OS
- BIOME: Separate script and job for `e2e-tests`; conformance only in its workflow
- BOLLARD: None for Docker: every test needs a daemon; cargo features choose the transport and optional subsystems (`test_http`, `test_ssh`, `test_ssl`, `test_swarm`, `test_podman`, `test_sshforward`)
- KUBE: `#[ignore = "needs cluster …"]`, run by `cargo test … -- --ignored`; `e2e` crate excluded with `--exclude e2e`
- TC: None for Docker; `#![cfg(feature = …)]` per file for optional features

[SOURCE]:
- TOFU: `internal/command/e2etest/main_test.go:68-80`; `internal/backend/remote-state/s3/backend_test.go:50-54`
- PULUMI: `Makefile:274-281`; `tests/integration/integration_test.go:71-72`; `scripts/get-job-matrix.py:9`
- ALCHEMY: `AGENTS.md:1196-1244`; `packages/alchemy-test/src/Tags.ts`
- ASPIRE: `tests/Aspire.TestUtilities/RequiresFeatureAttribute.cs:86-108`; `eng/Testing.targets:15`; `eng/Testing.props:25-28`
- OMICRON: `.config/nextest.toml:54,84-89`; `live-tests/README.adoc`; `end-to-end-tests/README.adoc`
- RESTATE: `justfile:167-170`; `.github/workflows/ci.yml:191-370`
- TEMPORAL: `crates/sdk-core/Cargo.toml:204-274`; `.cargo/config.toml` (`[alias]`)
- UV: `crates/uv/Cargo.toml:155-210`; `crates/uv/tests/it/main.rs`; `.github/workflows/test.yml:117-315`
- BIOME: `.github/workflows/pull_request.yml:139-159`
- BOLLARD: `Cargo.toml:28-43`; `tests/common/mod.rs:23-32`
- KUBE: `kube/src/lib.rs:253-554`; `justfile:47-49`; `.github/workflows/ci.yml:197`
- TC: `testcontainers/tests/sync_runner.rs:1`; `testcontainers/tests/host_port_exposure.rs:1`

## [05]-[RUNNER]

| [INDEX] | [KEY]    | [RUNNER]                             | [SOURCE]                                                     |
| :-----: | :------- | :----------------------------------- | :----------------------------------------------------------- |
|  [01]   | OMICRON  | Nextest 0.9.150 required             | `.config/nextest.toml`                                       |
|  [02]   | UV       | Nextest                              | `.config/nextest.toml`                                       |
|  [03]   | RESTATE  | Nextest 0.9.98                       | `.config/nextest.toml`; `.github/workflows/ci.yml:96-99`     |
|  [04]   | TC       | Nextest under `cargo hack`           | `.config/nextest.toml`; `.github/workflows/ci.yml:73`        |
|  [05]   | BIOME    | Nextest                              | `.github/workflows/pull_request.yml:139`                     |
|  [06]   | TEMPORAL | `cargo test`, custom integ runner    | `.github/workflows/per-pr.yml:73,105`                        |
|  [07]   | KUBE     | `cargo test`                         | `justfile:35-44`                                             |
|  [08]   | BOLLARD  | `cargo test` in a container          | `resources/dockerfiles/bin/run_integration_tests.sh`         |
|  [09]   | ALCHEMY  | Own runner, `@alchemy.run/test`      | `packages/alchemy-test/src/Runner.ts`; `AGENTS.md:1240-1264` |
|  [10]   | ASPIRE   | Microsoft Testing Platform, xUnit v3 | `eng/Testing.props:25-28`                                    |

[PROFILES_AND_RULES]:
- OMICRON: `ci` (no fail-fast, 2 retries, flaky counts as failure, JUnit); `live-tests`; setup scripts `crdb-seed` and `clickhouse-cluster`; test groups `clickhouse-cluster` and `live-tests` at one thread; per-filter `slow-timeout` and `threads-required`
- UV: `ci`, `ci-linux`, `ci-macos`, `ci-windows` (threads, JUnit); test groups `serial` and `io-bound`; platform overrides; a Unix setup script
- RESTATE: Default profile: `slow-timeout` 60s, terminate after 3
- TC: Default profile: exponential retries ×2, `slow-timeout` 60s ×5; CI runs the feature powerset at depth 2 in partitions
- BIOME: No `.config/nextest.toml`; `cargo nextest run --workspace --no-fail-fast`
- TEMPORAL: `--include-ignored` in CI unit jobs; `integ_runner` with `harness = false`
- KUBE: Feature sets run in turn (`--no-default-features`, default, `--all-features`)
- BOLLARD: `--test-threads 1` for the integration run
- ALCHEMY: One Bun process, 32 files at once, 2 retries, `{ exclusive: "<label>" }` serializes tests sharing a cloud resource
- ASPIRE: Trait filters in MSBuild properties

## [06]-[FIXTURES_AND_HELPERS]

| [INDEX] | [KEY]    |
| :-----: | :------- |
|  [01]   | TOFU     |
|  [02]   | PULUMI   |
|  [03]   | ALCHEMY  |
|  [04]   | ASPIRE   |
|  [05]   | OMICRON  |
|  [06]   | RESTATE  |
|  [07]   | TEMPORAL |
|  [08]   | UV       |
|  [09]   | BIOME    |
|  [10]   | BOLLARD  |
|  [11]   | KUBE     |
|  [12]   | TC       |

[SHARED_HELPERS]:
- TOFU: `internal/e2e/e2e.go` (binary build and run); `internal/tofu/provider_mock.go` (`MockProvider`); `internal/command/e2etest/provider-simple`, `provider-simple-v6` (real plugin binaries)
- PULUMI: `pkg/testing/integration` (`ProgramTest`); `tests/testutil`; `tests/testprovider` (a Go provider of fixed behaviour); `pkg/testing/pulumi-test-language/providers` (72 files of test providers)
- ALCHEMY: `packages/alchemy-test` (runner, `Test.make`, `expect`); `packages/cloudflare-test-tools`
- ASPIRE: `tests/Aspire.TestUtilities` (attributes, `PlatformDetection`, `VerifyInitializer`); `tests/Aspire.Hosting.TestUtilities`; `tests/Aspire.Components.Common.TestUtilities`; shipped `src/Aspire.Hosting.Testing`
- OMICRON: `test-utils` (`omicron-test-utils`: CockroachDB, ClickHouse, Dendrite, Maghemite starters, polling); `nexus/test-utils` and `nexus/test-utils-macros` (`#[nexus_test]`); `gateway-test-utils`; `clickhouse-admin/test-utils`
- RESTATE: `crates/test-util` (`matchers`, `rand`, `on_exit`); `crates/local-cluster-runner`; `server/tests/common`
- TEMPORAL: `crates/sdk-core/src/test_help/{unit_helpers,integ_helpers}.rs` behind the `test-utilities` feature (`Cargo.toml:49`); `tests/common`
- UV: `crates/uv-test` (`TestContext`, `pypi_proxy.rs` wiremock stand-in for an authenticated index, `package_server.rs`, `packse` scenarios)
- BIOME: `crates/biome_test_utils`; `crates/tests_macros` (`gen_tests!` emits one test per file of a glob, `spec_tests.rs:32-35`); `crates/biome_formatter_test`
- BOLLARD: `tests/common/mod.rs` (`connect_to_docker_and_run!` per transport, registry credentials)
- KUBE: `tower-test` mock services in 6 files
- TC: None beyond the library

[FIXTURE_LAYOUT]:
- TOFU: `testdata/<case>/` per package (`internal/tofu/testdata`, `internal/command/e2etest/testdata`); `testing/equivalence-tests/tests/<case>/{main.tf,spec.json}`
- PULUMI: `tests/integration/<case>/<lang>/` (`construct_component/{go,nodejs,python}`); `pkg/codegen/testing/test/testdata/<schema>/<lang>/` (94 cases)
- ALCHEMY: `fixtures/` beside the suite (`test/AWS/AppRunner/fixtures/isolated-project-service.ts`)
- ASPIRE: `Snapshots/` inside each test project; `TestTypes/` for codegen inputs
- OMICRON: `tests/output/` expected text (`nexus/tests/output`); `tests/data`; `proptest-regressions/` per crate
- RESTATE: No fixture directories found
- TEMPORAL: `tests/histories/` (14 recorded histories); `tests/fixtures`; `*_trybuild/` compile-fail cases
- UV: Scenario tests generated from packse (`pip_install_scenarios.rs`, `lock_scenarios/`); `tests/<subject>/snapshots/`
- BIOME: `tests/specs/<group>/<rule>/<case>.<ext>` with `<case>.<ext>.snap` beside it (12,920 `.snap` files)
- BOLLARD: `resources/dockerfiles/` (registry config, run script); `resources/csi`
- KUBE: `e2e/deployment.yaml`, `e2e/Dockerfile`
- TC: `testimages/{simple_web_server,no_expose_port}/` (Dockerfile and crate each, outside the workspace)

## [07]-[SNAPSHOTS]

| [INDEX] | [KEY]                                | [ACCEPT_COMMAND]                                     |
| :-----: | :----------------------------------- | :--------------------------------------------------- |
|  [01]   | UV                                   | `cargo insta test --accept --test-runner nextest`    |
|  [02]   | BIOME                                | Unresolved: `CONTRIBUTING.md` names none             |
|  [03]   | OMICRON                              | `EXPECTORATE=overwrite cargo nextest run -p <crate>` |
|  [04]   | ASPIRE                               | Verify's received-file diff                          |
|  [05]   | PULUMI                               | `PULUMI_ACCEPT=1 go test …`                          |
|  [06]   | TOFU                                 | `.github/scripts/equivalence-test.sh`                |
|  [07]   | ALCHEMY                              | N/A                                                  |
|  [08]   | RESTATE, TEMPORAL, BOLLARD, KUBE, TC | N/A                                                  |

[LIBRARY_OR_FORM]:
- UV: `insta` 1.46, wrapped by `uv_snapshot!`
- BIOME: `insta` 1.49 over fixture files
- OMICRON: `expectorate` 1.2
- ASPIRE: `Verify.XunitV3` 32.0
- PULUMI: Hand-written golden files
- TOFU: Equivalence tests: plan, apply, and state JSON per case, compared by a workflow
- ALCHEMY: Vitest-style `toMatchSnapshot`
- RESTATE, TEMPORAL, BOLLARD, KUBE, TC: None

[EXTENT]:
- UV: 106 files, 85 `.snap` files, 8,018 snapshot calls under `crates/uv/tests`; most inline
- BIOME: 50 files, 12,920 `.snap` files beside their inputs
- OMICRON: 54 files; expected text under `tests/output`
- ASPIRE: 206 files call `Verify`, 2,044 `.verified.*` files
- PULUMI: 19 Go files read `PULUMI_ACCEPT`; codegen and conformance snapshots per language
- TOFU: `testing/equivalence-tests/outputs/<case>/{plan,plan.json,apply.json,state,state.json}`
- ALCHEMY: 1 file
- RESTATE, TEMPORAL, BOLLARD, KUBE, TC: 0 files use `insta` or `expectorate`

[SOURCE]:
- UV: `Cargo.toml:408`; `CONTRIBUTING.md:83-89`
- BIOME: `Cargo.toml:163`; `crates/biome_js_analyze/tests/specs`
- OMICRON: `Cargo.toml:543`; `.claude/skills/add-background-task/SKILL.md:87-90`
- ASPIRE: `tests/Directory.Packages.props:31`
- PULUMI: `pkg/codegen/testing/test/helpers.go:176-180`
- TOFU: `.github/workflows/compare-snapshots.yml:45-49`
- ALCHEMY: `rg -l 'toMatch(Inline)?Snapshot' packages`
- RESTATE, TEMPORAL, BOLLARD, KUBE, TC: `rg -l 'insta::|expectorate::'` over each clone

## [08]-[CROSS_LANGUAGE]

How the projects that ship SDKs in more than one language test the contract between engine and SDK:

| [INDEX] | [KEY]    |
| :-----: | :------- |
|  [01]   | PULUMI   |
|  [02]   | ASPIRE   |
|  [03]   | RESTATE  |
|  [04]   | TEMPORAL |
|  [05]   | BIOME    |

[PER_LANGUAGE_SUITES]:
- PULUMI: `sdk/nodejs/tests` (mocha), `sdk/python/lib/test` (pytest), Go `_test.go`; Python language-host tests pose as the engine (`sdk/python/lib/test/langhost/README.md`)
- ASPIRE: `tests/Aspire.Hosting.CodeGeneration.TypeScript.JsTests` (vitest); `typescript-sdk-tests.yml`
- RESTATE: In each SDK's own repository
- TEMPORAL: Language SDKs live in other repositories
- BIOME: `packages/@biomejs/js-api/tests` (vitest, `__snapshots__`); `packages/@biomejs/backend-jsonrpc/tests`

[ONE_SUITE_RUN_BY_EVERY_LANGUAGE]:
- PULUMI: Language conformance: programs written once in PCL with assertions (`pkg/testing/pulumi-test-language/tests/`, 222 files), run by a `language_test.go` beside each host's `main.go` (`sdk/{nodejs/cmd/pulumi-language-nodejs,python/cmd/pulumi-language-python,go/pulumi-language-go}/language_test.go`)
- ASPIRE: `polyglot-validation.yml` builds one image per language (`polyglot-validation/Dockerfile.{golang,java,python,rust,typescript}`) and runs `test-<lang>.sh`, which calls `aspire init --language <lang>` and runs an app host
- RESTATE: Server CI calls each SDK repository's reusable `integration.yaml` (Java, Python, Go, TypeScript, Rust) and the `restatedev/e2e` action against the built image (`.github/workflows/ci.yml:191-370`)
- TEMPORAL: Not in this repository
- BIOME: N/A

[GENERATED_CODE_CHECK]:
- PULUMI: Conformance snapshots the generated SDK and program per language under the host's `testdata/` (`sdk/go/pulumi-language-go/language_test.go:256-263`); codegen goldens per language
- ASPIRE: `tests/Aspire.Hosting.CodeGeneration.{Go,Java,Python,Rust,TypeScript}.Tests` snapshot generated SDKs with Verify (`Snapshots/AtsGeneratedAspire.verified.ts`)
- RESTATE: Not in this repository
- TEMPORAL: C smoke test of the C bridge (`crates/sdk-core/tests/c_bridge_smoke_test.c`)
- BIOME: `xtask/codegen` output checked in CI

## [09]-[CADENCE]

What runs on every pull request or push, and what runs on a schedule or on request:

| [INDEX] | [KEY]    | [SOURCE]                                                                                                          |
| :-----: | :------- | :---------------------------------------------------------------------------------------------------------------- |
|  [01]   | TOFU     | `.github/workflows/checks.yml:51-125`; `Makefile:99-230`; `.github/workflows/nightly.yml`                         |
|  [02]   | PULUMI   | `.github/workflows/on-pr.yml:57-98`; `cron-test-all.yml:8-47`; `ci-run-test.yml:93`                               |
|  [03]   | ALCHEMY  | `.github/workflows/check.yml:71-81`; `AGENTS.md:1268-1275`                                                        |
|  [04]   | ASPIRE   | `.github/workflows/ci.yml:104`; `tests.yml:388-712`; the four workflows' `schedule` blocks                        |
|  [05]   | OMICRON  | `.github/buildomat/build-and-test.sh:96-187`; `.github/buildomat/jobs/package.sh:43-50`; `live-tests/README.adoc` |
|  [06]   | RESTATE  | `.github/workflows/ci.yml:1-370`                                                                                  |
|  [07]   | TEMPORAL | `.github/workflows/per-pr.yml:43-277`                                                                             |
|  [08]   | UV       | `.github/workflows/ci.yml:195-256`; `plan.yml:139-149`; `test-integration.yml:1039-1046`                          |
|  [09]   | BIOME    | `.github/workflows/pull_request.yml:139-176`; `parser_conformance.yml`; `preview.yml:12`                          |
|  [10]   | BOLLARD  | `.circleci/config.yml:317-340`; `appveyor.yml`                                                                    |
|  [11]   | KUBE     | `.github/workflows/ci.yml:1-336`; `audit.yml:5`                                                                   |
|  [12]   | TC       | `.github/workflows/ci.yml:1-123`                                                                                  |

[EVERY_PR_OR_PUSH]:
- TOFU: Unit tests, race tests, and `TF_ACC=1` e2e over `e2etest`, `initwd`, `registry`; equivalence comparison
- PULUMI: Unit and integration on Ubuntu with `minimum current` version sets; Cloud tests with a token from ESC
- ALCHEMY: Typecheck, lint, core engine tests (`test/plan.test.ts`, `test/apply.test.ts`), Domain and one CLI integration suite
- ASPIRE: Unit and functional tests (containers on Linux), the CLI end-to-end image, polyglot validation, TypeScript SDK tests
- OMICRON: Build of every test target; `cargo nextest run --profile ci` over the workspace with real databases; doctests; live-tests built, not run
- RESTATE: Lint, `just test` (nextest), doctests, Docker image, e2e suites, SDK integration suites in five languages
- TEMPORAL: Unit tests on four OS, integration on four OS, all-features integration, WASM workflow tests, Cloud tests for non-fork PRs
- UV:
  - Planned by `plan.yml`: unit and integration under nextest per OS, smoke tests
  - Integration, system, ecosystem, and registry jobs when files or labels call for them
- BIOME: Lint, `cargo nextest run --workspace`, `e2e-tests`, doctests; parser conformance on PR and merge queue
- BOLLARD: Every CircleCI job of workflow `test-image` (21 jobs: transports, buildkit, swarm, CSI, Podman, race); AppVeyor on Windows
- KUBE: Unit tests per feature set, `--ignored` tests against k3d, e2e `boot` on k3d, in-cluster e2e Job
- TC: MSRV build, feature-powerset nextest in partitions, doctests

[SCHEDULED_OR_ON_REQUEST]:
- TOFU: Backend tests against clouds through `make test-s3`, `test-gcp`, `test-pg`, `test-consul`, `test-kubernetes` by hand: no workflow names them; `nightly.yml` builds only
- PULUMI: `cron-test-all.yml` daily at 05:27 runs `all` version sets and acceptance on macOS and Windows; `/run-acceptance-tests` on a PR
- ALCHEMY: Vendor suites against real clouds: no workflow runs them; run by hand with `--profile testing` and a nuke-then-test loop
- ASPIRE: `tests-outerloop.yml` daily 02:00; `tests-quarantine.yml` every 2 hours; `tests-daily-smoke.yml` daily 06:00; `deployment-tests.yml` nightly 03:00 to real Azure and by `/deployment-test`
- OMICRON: End-to-end tests built by the `package` job and run by `deploy` on Buildomat; live tests run by hand against a4x2 or a hardware rig
- RESTATE: None found among its workflows
- TEMPORAL: None found among its workflows
- UV: Labels `test:integration`, `test:system`, `test:extended`, `test:publish` on a PR; registry jobs only on non-fork runs in the `uv-test-registries` environment
- BIOME: Scheduled workflows sync data and publish previews; none runs tests
- BOLLARD: None found
- KUBE: `audit.yml` daily, a dependency audit only
- TC: None found

## [10]-[SHARED_FORMS]

Forms most of the twelve projects share:
- [01]:
  - Form: Unit tests sit beside the code they test: inline `#[cfg(test)]` modules in Rust, `_test.go` beside source in Go
  - Projects: All eight Rust projects, TOFU, PULUMI (Go)
  - Exceptions: ASPIRE and ALCHEMY keep unit tests in separate test projects or folders, as .NET and their runner expect
- [02]:
  - Form: Crate's integration tests sit in that crate's own `tests/`, never in one workspace test package
  - Projects: OMICRON, RESTATE, TEMPORAL, UV, BIOME, BOLLARD, KUBE, TC
  - Exceptions: None of the eight Rust projects holds a workspace package for ordinary tests
- [03]:
  - Form: Many test files gather into one binary per crate or subject (`tests/main.rs` or `test_all.rs` with `mod` lines) rather than one binary per file
  - Projects: OMICRON (`nexus/tests/test_all.rs`), UV (`tests/<subject>/main.rs`), TEMPORAL (`tests/main.rs`), BIOME (`biome_cli/tests/main.rs`)
  - Exceptions: BOLLARD and RESTATE keep one binary per file
- [04]:
  - Form: Workspace-level test package exists only for tests against a deployed or cluster system
  - Projects: OMICRON (`live-tests`, `end-to-end-tests`), KUBE (`e2e`), ALCHEMY (`integration-tests`)
  - Exceptions: None of them puts ordinary tests there
- [05]:
  - Form: Tests that need a local Docker daemon, database binary, or locally started server are not gated: the ordinary run needs that system
  - Projects: OMICRON, RESTATE, TEMPORAL (through its runner), BOLLARD, TC, ASPIRE on Linux CI, UV (PyPI by default)
  - Exceptions: TOFU and KUBE skip without an env var or `--ignored`; ASPIRE skips locally when no runtime is on `PATH`
- [06]:
  - Form: Tests that need credentials or paid cloud resources sit off the ordinary path, behind one of:
    - Env var
    - Target
    - Separate package
    - Separate workflow
  - Projects: TOFU, PULUMI, ALCHEMY, ASPIRE, OMICRON, TEMPORAL, UV
  - Exceptions: No project runs paid cloud suites by default on a contributor's machine
- [07]:
  - Form: Real binary is built and driven as a process by its end-to-end tests
  - Projects: TOFU (`e2e.GoBuild`), PULUMI (`SetupPulumiBinary`), BIOME (`e2e-tests`), UV (CI jobs download the built binary), ASPIRE (CLI end-to-end), RESTATE (Docker image)
  - Exceptions: None
- [08]:
  - Form: Fixtures are directories of case files with the expected output beside or under them
  - Projects: TOFU, PULUMI, BIOME, UV, ASPIRE, OMICRON, TEMPORAL (`histories`)
  - Exceptions: RESTATE, KUBE, TC hold no fixture directories
- [09]:
  - Form: Snapshot tests use one library with an accept command, and the snapshot files are checked in
  - Projects: UV, BIOME (`insta`), OMICRON (`expectorate`), ASPIRE (Verify), PULUMI (`PULUMI_ACCEPT`), TOFU (equivalence outputs)
  - Exceptions: RESTATE, TEMPORAL, BOLLARD, KUBE, TC, ALCHEMY use none or almost none
- [10]:
  - Form: Rust projects that configure a runner use nextest with a `ci` profile, and test groups at one thread for tests sharing a resource
  - Projects: OMICRON, UV (`ci` profiles, groups); RESTATE, TC, BIOME (nextest without groups)
  - Exceptions: TEMPORAL, KUBE, BOLLARD use `cargo test`
- [11]:
  - Form: Shared test helpers are a crate or project of their own named for testing
  - Projects: OMICRON (`test-utils`), RESTATE (`test-util`), UV (`uv-test`), BIOME (`biome_test_utils`), ASPIRE (`Aspire.TestUtilities`), ALCHEMY (`alchemy-test`), PULUMI (`pkg/testing`)
  - Exceptions: TEMPORAL keeps them in `src/test_help` behind a feature; BOLLARD in `tests/common`
- [12]:
  - Form:
    - Each SDK language is tested in its own test framework inside that language's package
    - Engine-side suite beside them checks every language against one contract
  - Projects: PULUMI, ASPIRE
  - Exceptions: RESTATE and TEMPORAL test SDKs in the SDKs' own repositories
- [13]:
  - Form:
    - Every pull request runs the whole local suite
    - Schedules carry only wider version matrices, extra platforms, flaky or long tests, and paid deployments
  - Projects: PULUMI, ASPIRE, OMICRON, UV
  - Exceptions: RESTATE, TEMPORAL, BOLLARD, KUBE, TC, BIOME have no scheduled test run

## [11]-[SINGLE_PROJECT_FORMS]

Forms only one project uses:

| [INDEX] | [KEY]    | [SOURCE]                                                                                              |
| :-----: | :------- | :---------------------------------------------------------------------------------------------------- |
|  [01]   | OMICRON  | `.config/nextest.toml`; `live-tests/README.adoc`                                                      |
|  [02]   | OMICRON  | `nexus/test-utils-macros/src/lib.rs:64-75`                                                            |
|  [03]   | UV       | `crates/uv-test/src/lib.rs:46`                                                                        |
|  [04]   | UV       | `crates/uv/Cargo.toml:155-210`                                                                        |
|  [05]   | UV       | `.github/workflows/plan.yml:139-149`                                                                  |
|  [06]   | TEMPORAL | `crates/sdk-core/tests/runner.rs`; `Cargo.toml:270-274`                                               |
|  [07]   | TEMPORAL | `.github/workflows/per-pr.yml:258-277`                                                                |
|  [08]   | RESTATE  | `.github/workflows/ci.yml:191-321`                                                                    |
|  [09]   | ALCHEMY  | `AGENTS.md:1240-1264`                                                                                 |
|  [10]   | ALCHEMY  | `scripts/test-aws-floci.ts`                                                                           |
|  [11]   | ASPIRE   | `tests/Aspire.TestUtilities/RequiresFeatureAttribute.cs:86-108`                                       |
|  [12]   | ASPIRE   | `docs/outerloop-tests.md`; `docs/quarantined-tests.md`; `tests-outerloop.yml`; `tests-quarantine.yml` |
|  [13]   | ASPIRE   | `tests/Aspire.Cli.EndToEnd.Tests/Aspire.Cli.EndToEnd.Tests.csproj:14-32`                              |
|  [14]   | PULUMI   | `pkg/testing/pulumi-test-language/README.md`                                                          |
|  [15]   | TOFU     | `testing/equivalence-tests`; `.github/workflows/compare-snapshots.yml`                                |
|  [16]   | KUBE     | `kube/src/lib.rs:253`; `.github/workflows/ci.yml:309-336`                                             |
|  [17]   | BOLLARD  | `.circleci/config.yml:4-63`                                                                           |
|  [18]   | BIOME    | `crates/biome_js_analyze/tests/spec_tests.rs:32-35`                                                   |
|  [19]   | BIOME    | `.github/workflows/parser_conformance.yml:138-170`                                                    |
|  [20]   | TC       | `.github/workflows/ci.yml:73`                                                                         |

[FORM]:
- [01]:
  - Nextest setup scripts seed a CockroachDB once before the run (`crdb-seed`)
  - Live tests ship as a `cargo nextest archive` copied into a deployed rack's switch zone
  - Live tests refuse to run on non-test hardware
- [02]: `#[nexus_test]` attribute macro hands each test a started control plane
- [03]: Live index tests stay deterministic by pinning resolution time (`UV_EXCLUDE_NEWER` at `2024-03-25T00:00:00Z`)
- [04]: Each outside system is one cargo feature, all on by default, turned off per platform in CI
- [05]: Planning job reads changed files and PR labels to choose which test workflows run
- [06]: `harness = false` test target is a runner that downloads and starts a server, then runs the integration binary against it
- [07]: CI creates a fresh Cloud namespace per run and deletes it after
- [08]: Server's CI calls each SDK repository's reusable integration workflow against the server built from the PR
- [09]: Own test runner, with label locks for tests sharing a cloud singleton and a per-user, per-worktree default stage
- [10]: Local emulator (Floci) reruns the live AWS suites where it implements the service
- [11]: Missing runtime marks a test `category=failing` and filters it out, while CI hard-codes the expectation so a missing runtime fails instead of skipping
- [12]: Outerloop and quarantine traits, each with its own scheduled workflow
- [13]: Per-project MSBuild properties choose the CI platforms a test project runs on (`RunOnGithubActionsLinux`, `RequiresNugets`)
- [14]: Conformance suite written once in an intermediate language, converted into each SDK's language, and executed by each language host
- [15]: Equivalence tests compare plan, apply, and state JSON of fixed cases against checked-in outputs in their own workflow
- [16]: Cluster tests are `#[ignore]` inline in library modules, and the e2e binary runs as a Kubernetes Job inside the cluster
- [17]: One CircleCI job per daemon transport, each starting its own `docker:stable-dind` with that transport's settings
- [18]: Macro emits one test per fixture file matched by a glob, and the snapshot sits beside each fixture
- [19]: Parser conformance against upstream suites held as Git submodules, compared with the base branch's result
- [20]: `cargo hack` runs the test suite over the feature powerset, split into partitions

## [12]-[UNRESOLVED]

- Whether Alchemy runs its vendor suites anywhere but a developer's machine: no workflow at the commit names `test:integration` beyond `test/Domain` and one CLI file
- What the `restatedev/e2e` suite and each Restate SDK's `integration.yaml` test, since those repositories were not read
- How Temporal's language SDKs test against `sdk-core`, since those repositories were not read
- Which backends OpenTofu's maintainers run before a release: `Makefile` targets exist, and no workflow calls them
