# [TESTING]

In shared work, the coordinator runs builds, lints and tests at checkpoints from the checkout root. Subagents work on sources alone. Group related changes and their callers in one run.

## [01]-[REGRESSIONS]

Start with a failure the caller can observe. A provider may accept a purchase and lose the reply. Resume the operation with the recorded identity and observe which resource the caller receives and how many purchases the provider accepted.

- Extend the smallest existing case that distinguishes the defect. Establish the failure before the fix and exercise the same case afterward
- Derive the expected outcome from the protocol or an independent example. Compare typed records, failure variants and durable effects
- Remove cases that match diagnostic text, repeat constants or confirm implementation details. Remove fixtures that lose their last consumer
- Use a controlled clock or an observed event for ordering. Reserve a real host for behavior that depends on its processes or services

Use [Rust benchmarks](../benchmarks/rust.md) for performance measurements.

## [02]-[COMMANDS]

Each package has one test target. Its `host` module holds the cases that need a real Docker Engine with API 1.57 or later, or the services of this machine. In `zirbana-cli`, the target `commands` runs the executable, and the target `host` takes definitions, plans, applies and sessions to a real Docker Engine. [Nextest](../../.config/nextest.toml) leaves the host cases out by default and runs them alone with `--profile host`, from the same build.

For `-p`, select the package whose manifest declares the `[[test]]` target. The [test packages](../../tests/crates/) for the project model, placement, provisioning, state, jobs, SSH and backup own their portable targets. For example, use `zirbana-project-tests` for the project model. The accounts, Docker and code host test packages supply fixtures. Select the product package for those suites.

| [INDEX] | [SCOPE]                     | [COMMAND]                                                                        |
| :-----: | :-------------------------- | :------------------------------------------------------------------------------- |
|  [01]   | Portable tests of a package | `cargo nextest run -p <package> --all-features`                                  |
|  [02]   | All portable tests          | `cargo nextest run --workspace --all-features`                                   |
|  [03]   | Host suite of a package     | `cargo nextest run -p <package> --all-features --profile host`                   |
|  [04]   | All host suites             | `cargo nextest run --workspace --all-features --profile host`                    |
|  [05]   | Host cases by name          | `cargo nextest run -p <package> --all-features --profile host -E 'test(<name>)'` |
|  [06]   | Lint                        | `cargo clippy --workspace --all-targets --all-features --keep-going`             |
|  [07]   | Python and .NET SDKs        | `pytest`                                                                         |
|  [08]   | Python lint and types       | `ruff check` and `ty check`                                                      |
|  [09]   | TypeScript SDK              | `node --test tests/sdks/typescript/zirbana/*.test.ts`                            |
|  [10]   | TypeScript lint and types   | `oxlint` and `tsc -p sdks/typescript/zirbana --noEmit`                           |

- Cargo skips targets with unmet `required-features` in a bulk run. Select the features of the target when narrowing a run
- Host suites of `hosts/ssh`, `infrastructure/state`, `messaging/jobs` and `storage/backup` belong to their test packages, such as `zirbana-ssh-tests`
- [Nextest](../../.config/nextest.toml) sets the host profile's process limits, timeouts and groups for cases that share public ports
- Take an image from a catalog with `zirbana_docker_tests::image`, which pulls it once for all cases
- Images that only fixtures use are in [`images.toml`](../../tests/crates/containers/docker/images.toml)
- [`images.sh`](../../tests/crates/containers/docker/images.sh) pulls the images of the engine's host suite before its first case
- `Service` starts a registry, an object store or a stand-in for a cloud. `own` and `unique_name` give Docker objects that go away with the case
- Connect to the Docker Engine at `engine_socket`, which is the one the `docker` command uses
- Cases on what an app can do with a service lease it through [`zirbana-fixtures`](../../crates/definition/fixtures/README.md), as an app's tests do
- [`server.sh`](../../tests/crates/databases/postgres/server.sh) starts one PostgreSQL server for the cases of a run
- Cases create their own databases and roles there. One that changes the server itself starts an `OwnServer`
- `--config 'env.PROPTEST_CASES="<count>"'` after `cargo nextest run` sets the sample count of property tests that state none

## [03]-[SANDBOXES]

On Ogden, Navgan routes linked commands to the checkout's sandbox when a stream is a terminal or the caller sets `NAVGAN_ROUTE`. Forge sets it for agents. Linked commands include `cargo`, `pnpm`, `uv`, `dotnet`, `docker`, `pytest`, `ty`, `tsc` and `oxlint`. Navgan returns changed files. Macs run these commands locally.

Edit `devSandbox` in [`flake.nix`](../../flake.nix) to change the sandbox. Shell entry links the generated profile at `.cache/navgan/profile.toml`. A root `navgan.toml` can override individual settings.

- Type each command as usual. `node`, `ruff` and `git` run on this machine, and so do calls that need sources alone, such as `cargo fmt`
- Run the commands of a checkout in turn. A second one at the same time can take another sandbox and build from nothing there
- `docker` is the exception. It goes to the sandbox that holds the checkout's containers, also while another command runs there
- Pass variables to the sandbox with `navgan run env NAME=value <command>`
- Use `navgan run sh -c '<line>'` to run a shell line with the project's tools. `navgan run --sh '<line>'` skips `flakenv`
- In a plain `sh -c '<line>'`, only the programs above go there. The rest of the line changes this machine
- After a change to `flake.nix` or `flake.lock`, use `flakenv exec --current -- <command>` to refresh the shell before running the command
- Read the last line of a failed run. Above 30% CPU steal, repeat a case that failed on time before you look for a defect
- Run `navgan release` when the work in a checkout is finished
- Run a command on this machine with `NAVGAN=1 flakenv exec -- <command>`
