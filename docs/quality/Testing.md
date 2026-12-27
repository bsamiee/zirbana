# [TESTING]

Run commands at the root of the checkout, in its shell. Select the packages you changed and their callers while you work, and the whole suites before a change lands.

## [01]-[COMMANDS]

Host suites use a real Docker Engine with API 1.57 or later. All other Cargo tests are portable.

| [INDEX] | [SCOPE]                     | [COMMAND]                                                                       |
| :-----: | :-------------------------- | :------------------------------------------------------------------------------ |
|  [01]   | Portable tests of a package | `cargo nextest run -p <package>`                                                |
|  [02]   | All portable tests          | `cargo nextest run --workspace --no-fail-fast`                                  |
|  [03]   | Host suite of the engine    | `cargo nextest run -p zirbana-cli --test host --profile host --no-fail-fast`    |
|  [04]   | Host cases by name          | `cargo nextest run -p zirbana-cli --test host --profile host -E 'test(<name>)'` |
|  [05]   | Host suite of a package     | `cargo nextest run -p <package> --test host --profile host`                     |
|  [06]   | Lint                        | `cargo clippy --workspace --all-targets --all-features --keep-going`            |
|  [07]   | Lint of the host suites     | `cargo clippy --workspace --test host --all-features --keep-going`              |
|  [08]   | Python and .NET SDKs        | `pytest`                                                                        |
|  [09]   | Python lint and types       | `ruff check` and `ty check`                                                     |
|  [10]   | TypeScript SDK              | `node --test tests/sdks/typescript/zirbana/*.test.ts`                           |
|  [11]   | TypeScript lint and types   | `oxlint` and `tsc -p sdks/typescript/zirbana --noEmit`                          |

- Rows 01, 02 and 06 skip every host suite. Run rows 03, 05 and 07 as well, or a broken one stays unseen
- Host suites of `hosts/ssh` and `storage/backup` belong to `zirbana-ssh-tests` and `zirbana-backup-tests`
- Add `--ignore-default-filter` to run the cases of `remote::build`, which the `host` profile leaves out
- Property tests draw more cases with `--config 'env.PROPTEST_CASES="3000"'` after `cargo nextest run`

## [02]-[SANDBOXES]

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
