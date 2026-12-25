# [TESTING]

Run commands from the checkout's root in its shell. Select the packages you changed and their callers while you work, and the whole suites before a change lands.

## [01]-[COMMANDS]

| [INDEX] | [SCOPE]                     | [COMMAND]                                                                                       |
| :-----: | :-------------------------- | :---------------------------------------------------------------------------------------------- |
|  [01]   | Portable tests of a package | `cargo nextest run -p <package>`                                                                |
|  [02]   | All portable tests          | `cargo nextest run --workspace --no-fail-fast`                                                  |
|  [03]   | Whole host suite            | `cargo nextest run -p zirbana-cli --test host --profile host --no-fail-fast`                    |
|  [04]   | Host cases by name          | `cargo nextest run -p zirbana-cli --test host --profile host -E 'test(<name>)'`                 |
|  [05]   | Host suite of a package     | `cargo nextest run -p <package> --test host --profile host`                                     |
|  [06]   | Lint                        | `cargo clippy --workspace --all-targets --all-features --keep-going`                            |
|  [07]   | Lint of the host suites     | `cargo clippy --workspace --test host --all-features --keep-going`                              |
|  [08]   | Python SDK                  | `pytest`, `ruff check` and `ty check`                                                           |
|  [09]   | TypeScript SDK              | `node --test tests/sdks/typescript/zirbana/*.test.ts` and `tsc -p tests/tsconfig.json --noEmit` |

- Add `--features zirbana-dns/aws,zirbana-virtual-networks/aws,zirbana-compute/aws` for the AWS cases of those packages
- Host suites need Docker with API 1.57. `--workspace` and `--all-targets` skip the one of `zirbana-cli`, so name it to compile or lint it

## [02]-[SANDBOXES]

Commands that agents call as `cargo`, `pnpm`, `uv`, `docker`, `pytest`, `ty`, `tsc` or `oxlint` run in the checkout's Boat sandbox, and the files they change come back. `devSandbox` in [`flake.nix`](../../flake.nix) defines it.

- Type each command as you would on this machine. `node`, `ruff` and `git` run here
- Calls that need sources alone run here too, such as `cargo fmt`, `cargo metadata` and `uv lock`
- Run a whole shell line in the sandbox with `boatparty run sh -c '<line>'`
- In a plain `sh -c '<line>'` only the routed programs go there, and the rest of the line changes this machine
- After you merge a change of `flake.nix` or `flake.lock`, the first command can still use the old sandbox file. The second uses the new one
- Read the last line of a failed run. Above 30% CPU steal, repeat a case that failed on time before you look for a defect
- Run `boatparty release` when a checkout's work is finished
- Use `env -u BOATPARTY_ROUTE flakenv exec -- <command>` to run a command on this machine
