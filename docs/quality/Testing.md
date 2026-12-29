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

Host suites use a real Docker Engine with API 1.57 or later. All other Cargo tests are portable.

For `-p`, select the package whose manifest declares the `[[test]]` target. The [test packages](../../tests/crates/) for the project model, placement, provisioning, state, jobs, SSH and backup own their portable targets. For example, use `zirbana-project-tests` for the project model. The accounts, Docker and code host test packages supply fixtures. Select the product package for those suites.

| [INDEX] | [SCOPE]                     | [COMMAND]                                                                                |
| :-----: | :-------------------------- | :--------------------------------------------------------------------------------------- |
|  [01]   | Portable tests of a package | `cargo nextest run -p <package> --all-features`                                          |
|  [02]   | All portable tests          | `cargo nextest run --workspace --all-features --no-fail-fast`                            |
|  [03]   | Host suite of the engine    | `cargo nextest run -p zirbana-cli --test host --profile host --no-fail-fast`             |
|  [04]   | Host cases by name          | `cargo nextest run -p zirbana-cli --test host --profile host -E 'test(<name>)'`          |
|  [05]   | Host suite of a package     | `cargo nextest run -p <package> --test host --profile host --all-features`               |
|  [06]   | All host suites             | `cargo nextest run --workspace --test host --profile host --all-features --no-fail-fast` |
|  [07]   | Lint                        | `cargo clippy --workspace --all-targets --all-features --keep-going`                     |
|  [08]   | Lint of the host suites     | `cargo clippy --workspace --test host --all-features --keep-going`                       |
|  [09]   | Python and .NET SDKs        | `pytest`                                                                                 |
|  [10]   | Python lint and types       | `ruff check` and `ty check`                                                              |
|  [11]   | TypeScript SDK              | `node --test tests/sdks/typescript/zirbana/*.test.ts`                                    |
|  [12]   | TypeScript lint and types   | `oxlint` and `tsc -p sdks/typescript/zirbana --noEmit`                                   |

- Cargo skips targets with unmet `required-features` in a bulk run. Select the features of the target when narrowing a run
- Host targets specify `test = false` in their manifests. Select them explicitly with `--test host`
- Host suites of `hosts/ssh` and `storage/backup` belong to `zirbana-ssh-tests` and `zirbana-backup-tests`
- [Nextest](../../.config/nextest.toml) sets the host profile's process limits, timeouts and groups for cases that share public ports
- Set a property test's sample count with `--config 'env.PROPTEST_CASES="<count>"'` after `cargo nextest run`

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
