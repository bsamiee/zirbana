# [DEFINITION_RUN]

Facts on how the engine starts a definition in each language and how its document and its map of source positions reach the engine, read on 2026-11-24 from each runtime's documentation and source at its newest release, from crate source under `~/.cargo/registry/src`, from peers at their newest tags, and by trial on this Mac (macOS 27.2, Apple silicon) with small Rust, Node, Bun, Deno, and Python programs under `scratchpad/agents/definition-run/trials`. It starts where `research/behind/foundation.md` findings 1.3 and 1.5, commit `417a665`, and the two agents of `scratchpad/agents/emit-flake` and `scratchpad/agents/rebuild-generators-2` stop, and repeats none of their results. Spec files read: `CLAUDE.md`, `BRIEF.md`, and `STANDARD.md` whole, `ARCHITECTURE.md` sections 04.1 to 04.3, `SHAPE.md` section 07.1, and `DESIGN.md` decisions [26], [344] to [350], [393], and [451]. Code read at `HEAD` (`dd2651c`): `crates/zirbana/src/commands/emit.rs`, `crates/zirbana/tests/emit.rs`, `packages/javascript/zirbana/src/kernel.ts`, `packages/python/zirbana/python/zirbana/_kernel.py` with its `__init__.py`, and `packages/python/zirbana/tests/test_fixtures.py`. A citation is `path:line` at `HEAD`, a peer as `owner/repo@tag:path:line`, and `trial` with a row of section 03. Like `research/accessor-shapes.md`, this file holds a recommendation, in section 12, because its question asked for one; it changes no governing file, and sections 13 to 15 hold the text the directing session can take.

## [01]-[VERSIONS]

| [INDEX] | [TOOL]            | [READ_AT]                                                   | [DATE]     |
| :-----: | :---------------- | :---------------------------------------------------------- | :--------- |
|  [01]   | Node, npm, pnpm   | `v26.13.1` with its `doc/api` at that tag, 11.20.0, 12.23.0 | 2026-10-28 |
|  [02]   | Bun, Deno         | 1.4.5, 2.9.8                                                | 2026-11    |
|  [03]   | CPython, uv       | `v3.15.2` with its `Doc/` at that tag, 0.13.9               | 2026-11-17 |
|  [04]   | Rust              | `nightly-2026-11-23`, its `library/std` source              | 2026-11-23 |
|  [05]   | `command-fds`     | 0.3.3, the newest on crates.io                              | 2026-04-10 |
|  [06]   | `rustix`, `tokio` | 1.1.6, 1.54.1, the ledger's pins and the newest             | 2026-11    |

## [02]-[STANDING]

What `HEAD` holds:

| [INDEX] | [FACT]                                                                                                                            | [SOURCE]                                                        |
| :-----: | :-------------------------------------------------------------------------------------------------------------------------------- | :-------------------------------------------------------------- |
|  [01]   | Engine starts `node --input-type=module --eval <loader> backend.ts`, the loader a 13-line JavaScript string inside Rust           | `crates/zirbana/src/commands/emit.rs:29-42, 52`                 |
|  [02]   | Document goes to descriptor 0, a pipe's write end set as Node's stdin, through `new Socket({ fd: 0 })`                            | `emit.rs:41, 53`                                                |
|  [03]   | Map goes to a second pipe kept open across the spawn by `rustix::io::dup`, which clears close-on-exec, named by `ZIRBANA_WRITTEN` | `emit.rs:47-51`                                                 |
|  [04]   | Definition's stdout is the engine's stderr                                                                                        | `emit.rs:54`                                                    |
|  [05]   | Loader catches `uncaughtException`, drains stdout, writes its own report, then calls `process.exit(1)`                            | `emit.rs:32`                                                    |
|  [06]   | Engine reads the map to its end, then the document, then waits                                                                    | `emit.rs:60`                                                    |
|  [07]   | Python's `emit` writes the map to the `ZIRBANA_WRITTEN` descriptor and the document to descriptor 0 through `open(0, "w")`        | `packages/python/zirbana/python/zirbana/_kernel.py:34-45`       |
|  [08]   | No Python path exists in the engine: it starts `node` alone                                                                       | `emit.rs:28`, `STANDARD.md:166`                                 |
|  [09]   | Python tests hand `backend.py` two pipes by `pass_fds`, and dup a pipe over this process's descriptor 0 for in-process `emit`     | `packages/python/zirbana/tests/test_fixtures.py:24-51`          |
|  [10]   | TypeScript's `written` attaches `new Error()` under `Symbol.for("zirbana.written")`, and the loader reads `stack[2]`              | `packages/javascript/zirbana/src/kernel.ts:15-17`, `emit.rs:36` |
|  [11]   | Python's `written` records `sys._getframe(2)`'s file and line by the record's `id`                                                | `_kernel.py:48-53`                                              |
|  [12]   | Every `tests/fixtures/*/backend.py` ends in one `emit(...)` call, 24 files                                                        | `rg -c 'emit\(' tests/fixtures/*/backend.py`                    |

## [03]-[TRIALS]

Each trial ran a definition of 1,000 builder calls, 70,838 bytes of JSON in both languages, byte for byte alike (`trials/def`), under a Rust engine of std and `rustix` that judges each run by exit status first, then by the bytes that arrived (`trials/engine/src/main.rs`). Load means 16 runs at once while `squeeze.py` of the emit-flake agent held the system's pipe memory, so each new pipe took 500 bytes in place of 65,536.

| [INDEX] | [TRIAL]                                                                                                                | [RESULT]                                                                                                                                |
| :-----: | :--------------------------------------------------------------------------------------------------------------------- | :-------------------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | Five transports (stdin pipe, descriptor past 2, folder, Unix socket, framed stdout), two runtimes, six cases, unloaded | Every verdict right: a document whole on exit 0, a failure on each throw, no document on an early exit 0                                |
|  [02]   | Same, under load, 10 runs per cell, 400 runs                                                                           | 400 of 400 right, in 3.9 s                                                                                                              |
|  [03]   | Throw from a timer after the module evaluated                                                                          | Stdin pipe and framed stdout held a partial document, folder and descriptor a whole one; exit 1 told each apart                         |
|  [04]   | 1 MiB through `console.log` and `console.error`, then a throw, Node, under load                                        | 512 bytes reached the engine's stderr, Node's report of the throw lost; Python delivered 2,097,960 bytes                                |
|  [05]   | Same, with the runner catching the import's rejection, setting `process.exitCode`, and returning                       | 1,049,082 bytes, every byte and the report                                                                                              |
|  [06]   | 1 MiB through the definition's own `new Socket({ fd: 2 })`, then a throw, Node                                         | 512 bytes under load whatever the transport; to a file the socket throws `ERR_INVALID_FD_TYPE`                                          |
|  [07]   | Descriptor kept open by `dup` while another thread spawns `sleep 3`                                                    | Engine's read of the map waited 3,008 ms; the same through std's stdio form waited 61 ms (`trials/engine/src/bin/race.rs`)              |
|  [08]   | Descriptor 5 written by `node:fs` `writeSync` in Node, Bun, Deno                                                       | Node and Bun wrote 70,838 bytes; Deno 2.9.8 failed `Bad file descriptor (os error 9)` under `-A`                                        |
|  [09]   | Folder under `node --permission --allow-fs-read=*`                                                                     | `ERR_ACCESS_DENIED` until `--allow-fs-write=<folder>`; a Unix socket refused without `--allow-net`; a descriptor passed                 |
|  [10]   | Folder under `deno run --allow-read --allow-env`                                                                       | `NotCapable` until `--allow-write=<folder>`                                                                                             |
|  [11]   | `node --import zirbana/definition backend.ts`, and `--eval 'await import("zirbana/definition")'`                       | Both evaluate `backend.ts` once with `import.meta.main` false, resolving `zirbana` from the working folder                              |
|  [12]   | `bun --preload`, `bun -e`, `deno run --preload`, `deno eval` of the same runner                                        | Bun's preload sets `import.meta.main` true; Deno's preload reads `zirbana/definition` as a path and fails; both evals work              |
|  [13]   | `uv run` in a project                                                                                                  | Sets `VIRTUAL_ENV`, `UV` (the path of `uv`), `UV_RUN_RECURSION_DEPTH=1`, and puts `.venv/bin` first on `PATH`                           |
|  [14]   | `npx`, `npm run`, `pnpm exec`, `pnpm run` of a package's `bin`                                                         | Each sets `NODE` and `npm_node_execpath` to the running Node and puts `node_modules/.bin` folders first on `PATH`                       |
|  [15]   | `python -m <runner> backend.py` under `uv run`                                                                         | `sys.path[0]` is the working folder, so a sibling module imports; `if __name__ == "__main__"` does not run under `runpy` or `importlib` |
|  [16]   | Thousand-call definition, folder form, `hyperfine` over 20 runs                                                        | Node 96 ms, Python 66 ms, Bun 46 ms                                                                                                     |
|  [17]   | Source position cost per call, 100,000 calls                                                                           | Table of section 10                                                                                                                     |

## [04]-[TRANSPORTS]

Each candidate against each question of the brief:

| [INDEX] | [QUESTION]                           | [STDIN_PIPE]                                        | [DESCRIPTOR_PAST_2]                                                                                | [FOLDER_BY_VARIABLE]                            | [SOCKET_OR_FIFO]                                  | [FRAMED_STDOUT]                          |
| :-----: | :----------------------------------- | :-------------------------------------------------- | :------------------------------------------------------------------------------------------------- | :---------------------------------------------- | :------------------------------------------------ | :--------------------------------------- |
|  [01]   | Definition's own prints              | Stay apart                                          | Stay apart                                                                                         | Stay apart                                      | Stay apart                                        | Share the stream, a frame byte breaks it |
|  [02]   | Throw before the write               | No bytes, exit 1                                    | No bytes, exit 1                                                                                   | No file, exit 1                                 | No connection, exit 1                             | No frame, exit 1                         |
|  [03]   | Throw during the write               | Partial bytes, exit 1 (trial [03])                  | Whole, since `writeSync` finished first                                                            | Whole, `writeFileSync` finished first           | Nothing arrived in trial [03]                     | Partial, exit 1                          |
|  [04]   | Throw after the write                | Exit 1                                              | Exit 1                                                                                             | Exit 1                                          | Exit 1                                            | Exit 1                                   |
|  [05]   | Engine must read while it waits      | Yes, or a full pipe stalls the child                | Yes, for each of two pipes, in order                                                               | No, it reads after exit                         | Yes, accept and read                              | Yes                                      |
|  [06]   | Leaks into a spawn on another thread | No, std dups it in the child                        | Yes, unless `pre_exec` maps it (trial [07])                                                        | Nothing to leak                                 | Nothing to leak                                   | No                                       |
|  [07]   | Definition's stdout redirected       | Yes, the engine's stdout is its product             | Yes                                                                                                | Yes                                             | Yes                                               | Captured and split                       |
|  [08]   | Node `--permission`                  | Passes, descriptor operations are unchecked         | Passes                                                                                             | Needs `--allow-fs-write=<folder>`               | Needs `--allow-net`                               | Passes                                   |
|  [09]   | Deno                                 | Works                                               | Fails, EBADF (trial [08])                                                                          | Needs `--allow-write=<folder>`, `--allow-env`   | Needs `--allow-read`, `--allow-write` of the path | Works                                    |
|  [10]   | Bun                                  | Works                                               | Works                                                                                              | Works                                           | Works                                             | Works                                    |
|  [11]   | Python                               | `open(0, "w")`, unusual: descriptor 0 is input      | `open(int(fd), "w")`                                                                               | `open(path, "x")`                               | `socket.AF_UNIX`                                  | `sys.stdout`                             |
|  [12]   | Windows later                        | Works                                               | No: `pass_fds` is "POSIX only" (`Doc/library/subprocess.rst:562-564`), Deno fails on POSIX already | Works                                           | Unverified                                        | Works                                    |
|  [13]   | Package test without the engine      | Two pipes and `pass_fds` (`test_fixtures.py:26-28`) | Same                                                                                               | Temporary folder in the variable                | Listener in the test                              | Split stdout                             |
|  [14]   | Engine lines and crates              | 86 lines today with `rustix`                        | Same, or `command-fds` with `nix`                                                                  | About 40, `tempfile` and `fs-err` of the ledger | Listener, accept, and a deadline; `tokio` `net`   | Splitter                                 |

- Every candidate gave the right verdict under load once the engine judged a run by its exit status before its bytes (trials [01], [02]), so the transport decides no correctness the exit status does not
- Losses the two earlier agents found are the definition's own stderr under Node's exit, not the document (trials [04] to [06]): Node writes to a pipe asynchronously on POSIX (`doc/api/process.md:4255-4257`) and `process.exit()` drops pending writes to `process.stdout` and `process.stderr` (`doc/api/process.md:1782-1785`), and no transport changes that
- Natural exit drains both streams, so a runner that catches the import's rejection and returns loses nothing (trial [05]); a throw from a timer still ends Node at once
- Definition of 1,000 calls is a 70,838-byte value that the engine decodes whole, since rules across fields read the whole document and `serde_path_to_error` decodes a slice; rule [09] of `STANDARD.md` section 02 names archives, logs, layers, and query results, and a document is none of them

## [05]-[RUST_MEANS]

How the engine can hand a child a descriptor past 2:

| [INDEX] | [MEANS]                        | [WHAT_IT_DOES]                                                                                                                       | [SOURCE]                                                                           |
| :-----: | :----------------------------- | :----------------------------------------------------------------------------------------------------------------------------------- | :--------------------------------------------------------------------------------- |
|  [01]   | std `Command`                  | Maps descriptors 0 to 2 alone; on macOS it spawns by `posix_spawn` with `adddup2` for those three                                    | `library/std/src/sys/process/unix/unix.rs:704-720`                                 |
|  [02]   | std, with a `pre_exec` closure | Falls back to `fork` and `exec` once any closure, uid, gid, groups, or chroot is set; `pre_exec` is `unsafe`                         | `unix.rs:469-477`, `library/std/src/os/unix/process.rs:111`                        |
|  [03]   | std, extra descriptors         | No member exists at this nightly: no `fd`, `fd_mappings`, or `pass_fds` in `os/unix/process.rs`                                      | Search of `library/std/src` for `fn fd(`, `fd_map`, `pass_fd`                      |
|  [04]   | `rustix::io::dup`              | Returns an `OwnedFd` without close-on-exec, which every spawn on any thread inherits until it drops (trial [07])                     | `rustix-1.1.6/src/io/dup.rs:44`                                                    |
|  [05]   | `rustix::io::dup2`             | Takes `&mut OwnedFd` for its target, so placing descriptor 3 in a child needs `pre_exec`                                             | `rustix-1.1.6/src/io/dup.rs:89`                                                    |
|  [06]   | `command-fds` 0.3.3            | `CommandFdExt::fd_mappings` and `preserved_fds`, each a `pre_exec` hook holding `unsafe` inside the crate, through `nix` 0.31        | `command-fds-0.3.3/src/lib.rs:130-150, 187-225`, `Cargo.toml` `[dependencies.nix]` |
|  [07]   | `command-fds`, close-on-exec   | Parent descriptors keep close-on-exec; the child dups them after `fork` and clears the flag there, so no sibling spawn inherits them | `lib.rs:187-213`                                                                   |
|  [08]   | `tokio::process::Command`      | Wraps std's: `pre_exec` is `unsafe` too, and spawning goes through std                                                               | `tokio-1.54.1/src/process/mod.rs:749, 863`                                         |

- `command-fds` brings `nix` beside `rustix` of ledger row [38], a second crate for one concern, and forces `fork` over `posix_spawn`
- File the engine names needs none of these: `tempfile::TempDir` of ledger row [33], already in the lockfile as the binary's dev-dependency, and `fs_err::read`

## [06]-[PEERS]

Each peer read at its newest tag, with every line in `scratchpad/agents/definition-run/peers/notes.md`:

| [INDEX] | [PEER]                   | [START]                                                                                                                 | [CHANNEL]                                                        | [WRITER_WRITES]                                                                           | [SOURCE]                                                                                                                           |
| :-----: | :----------------------- | :---------------------------------------------------------------------------------------------------------------------- | :--------------------------------------------------------------- | :---------------------------------------------------------------------------------------- | :--------------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | Pulumi, Node             | `node <@pulumi/pulumi/cmd/run> --monitor <addr> <entry>`, runner resolved from the program's folder, `node` from `PATH` | gRPC, address as an argument                                     | Constructors that register themselves                                                     | `pulumi/pulumi@v3.277.0:sdk/nodejs/cmd/pulumi-language-nodejs/main.go:98, 831-835, 859`                                            |
|  [02]   | Pulumi, Python           | `<venv>/bin/python pulumi-language-python-exec …`, which calls `runpy.run_path(program, run_name="__main__")`           | gRPC                                                             | Same                                                                                      | `sdk/python/cmd/pulumi-language-python/main.go:1019-1021, 1213-1226`                                                               |
|  [03]   | AWS CDK                  | `cdk.json` `app` through the shell                                                                                      | Folder named by `CDK_OUTDIR`, context in `CDK_CONTEXT_JSON`      | Python: `app.synth()` at the foot; TypeScript: nothing, `App` synthesizes on `beforeExit` | `aws/aws-cdk-cli@aws-cdk@v2.1149.0:…/private/exec.ts:90`, `aws/aws-cdk@v2.278.0:packages/aws-cdk-lib/core/lib/app.ts:274, 319-323` |
|  [04]   | CDK Terrain (cdktf fork) | `cdktf.json` `app` through the shell                                                                                    | Folder named by `CDKTF_OUTDIR`                                   | `app.synth()` at the foot in both languages                                               | `open-constructs/cdk-terrain@v0.25.1:packages/@cdktn/cli-core/src/lib/synth-stack.ts:142-163`                                      |
|  [05]   | Aspire                   | `npx tsx apphost.ts`, `uv run python apphost.py`                                                                        | JSON-RPC on a Unix socket named in `REMOTE_APP_HOST_SOCKET_PATH` | `await builder.build().run()`, `builder.run()`                                            | `microsoft/aspire@v17.0.0:…/TypeScriptLanguageSupport.cs:258-276`, `GuestAppHostProject.cs:826-829`                                |
|  [06]   | Dagster                  | `python -m dagster code-server start --python-file f`, loading by `spec_from_file_location` and `exec_module`           | gRPC on a Unix socket given as an argument                       | One module-level `Definitions` found by type, whatever its name                           | `dagster-io/dagster@1.13.31:python_modules/dagster/dagster/_core/workspace/autodiscovery.py:56-133`                                |
|  [07]   | Prefect                  | In process, `spec_from_file_location(<stem>, path)` and `exec_module`                                                   | Python object                                                    | `@flow` function named in `path:name`                                                     | `PrefectHQ/prefect@3.9.5:src/prefect/utilities/importtools.py:95-108`                                                              |
|  [08]   | Airflow                  | Parse child per file, `spec_from_loader` and `exec_module`                                                              | Length-prefixed messages on an inherited socket                  | Module-level `DAG` objects found by type                                                  | `apache/airflow@3.4.0:…/dag_processing/importers/python_importer.py:317-337`                                                       |
|  [09]   | SST                      | esbuild bundle of `sst.config.ts`, run by `node`                                                                        | Stdout line `~j<JSON>`, then Pulumi's gRPC                       | `export default $config({...})`                                                           | `anomalyco/sst@v4.17.2:pkg/project/project.go:213-258`                                                                             |
|  [10]   | Alchemy                  | In-process `import()` under Bun or Node                                                                                 | JavaScript value                                                 | `export default Alchemy.Stack({...})`                                                     | `alchemy-run/alchemy@v2.0.0-beta.87:…/Entrypoint.ts:61`                                                                            |

- Two peers hand the document over as a folder a variable names (CDK, cdktf), five over a socket and RPC (Pulumi, Aspire, Dagster, Airflow, SST's deploy), and one over stdout (SST's first step)
- Every peer with a socket holds a live protocol, which decision [26] of `BRIEF.md` refuses for declaring
- Pulumi ships its Node runner in the package and resolves it from the program's folder; its runner catches uncaught errors, reports them, and exits 32 (`sdk/nodejs/cmd/run/run.ts:408-448`)
- Every Python peer that imports a file in place of running it (Dagster, Prefect, Airflow) uses `spec_from_file_location` and `exec_module`, with `__name__` the file's stem or a hashed name, so a `__main__` block does not run
- Dagster and Airflow find what a Python file declares by type among its module-level values, and Dagster allows one `Definitions`
- Pulumi's Node SDK takes the first user frame of `new Error().stack` as `sourcePosition` (`sdk/nodejs/resource.ts:348-383`), and CDK records `aws:cdk:creationStack`

## [07]-[STARTING_TYPESCRIPT]

| [INDEX] | [FACT]                                                                                                                                                 | [SOURCE]                                                                                |
| :-----: | :----------------------------------------------------------------------------------------------------------------------------------------------------- | :-------------------------------------------------------------------------------------- |
|  [01]   | Type stripping is on by default from `v23.6.0` and `v22.18.0`, stable from `v25.2.0` and `v24.12.0`, and off under `--no-strip-types`                  | `doc/api/typescript.md:8-22, 83`                                                        |
|  [02]   | Node replaces inline types with whitespace, so line and column hold with no source map                                                                 | `doc/api/typescript.md:81, 97-98, 216-217`                                              |
|  [03]   | `--import=module` preloads a module, resolved from the working folder (trial [11] failed from another folder)                                          | `doc/api/cli.md:1932-1938`, trial [11]                                                  |
|  [04]   | Eval of `import("zirbana/definition")` resolves the package from the working folder, as the definition's own `import "zirbana"` does from its file     | Trial [11]                                                                              |
|  [05]   | Importing `backend.ts` from a runner evaluates it once, with `import.meta.main` false, as `HEAD`'s loader does                                         | Trial [11]                                                                              |
|  [06]   | npm sets `NODE` and `npm_node_execpath` from its own `execPath` and adds no folder of Node to `PATH`, so a package script's `node` is `PATH`'s         | `@npmcli/config/lib/set-envs.js:110`, `@npmcli/run-script@10.0.4/lib/set-path.js:10-48` |
|  [07]   | pnpm 12.23.0 sets `NODE` and `npm_node_execpath` alike                                                                                                 | Trial [14]                                                                              |
|  [08]   | Bun and Deno each run the eval form; their preload flags differ from Node's (trial [12])                                                               | Trial [12]                                                                              |
|  [09]   | Runner the package ships is JavaScript in `dist`, typed, linted, and tested with the package; `HEAD`'s loader is a string the gate's `tsc` never reads | `emit.rs:29-42`, `STANDARD.md:18`                                                       |

## [08]-[STARTING_PYTHON]

| [INDEX] | [FACT]                                                                                                                                                                       | [SOURCE]                                                        |
| :-----: | :--------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | :-------------------------------------------------------------- |
|  [01]   | `uv run zirbana plan` starts the engine with `.venv/bin` first on `PATH` and `VIRTUAL_ENV` set, so `python3` on `PATH` is the project's interpreter with `zirbana` installed | Trial [13]                                                      |
|  [02]   | `python -m <module>` puts the working folder first on `sys.path`                                                                                                             | `Doc/using/cmdline.rst:106`, trial [15]                         |
|  [03]   | `runpy.run_path` sets `__name__` to its `run_name`, and to `'<run_path>'` without one                                                                                        | `Doc/library/runpy.rst:134-135`                                 |
|  [04]   | `importlib.util.spec_from_file_location` with `exec_module` imports the file as a module named by the caller, registered in `sys.modules` by the caller                      | Trial [15]                                                      |
|  [05]   | Under either, a writer's `if __name__ == "__main__":` block does not run, as `import.meta.main` is false under the TypeScript runner                                         | Trials [11], [15]                                               |
|  [06]   | Throw prints Python's traceback with two `runpy` frames and the runner's, or two `importlib` frames and the runner's, above the writer's, and exits 1                        | Trial [15]                                                      |
|  [07]   | `uv run` with no `zirbana` installed exits 1 with `No module named 'zirbana'`                                                                                                | Trial [15]                                                      |
|  [08]   | Syntax error exits 1 with Python's caret under the line                                                                                                                      | Trial [15]                                                      |
|  [09]   | Python flushes `sys.stdout` and `sys.stderr` at exit after an uncaught exception, so no output is lost (trial [04])                                                          | Trial [04]                                                      |
|  [10]   | Interpreter shutdown waits for every non-daemon thread, after an uncaught exception too: a definition that leaves one never exits                                            | `Doc/library/threading.rst:490, 705`, a run held by `timeout 3` |

## [09]-[LANGUAGE_CHOICE]

- `ARCHITECTURE.md` section 04.2 rows [01] to [03] name one file per language: `backend.ts`, `backend.py`, `backend.cs`, and the C# file is run by `dotnet`, which starts the engine, so the engine itself starts the first two alone
- No variable of trials [13] and [14] tells the engine which language its caller wrote: `uv run` and `npx` can each start an engine in a folder holding either file
- Folder holding both files gives the engine no rule to pick one

## [10]-[SOURCE_POSITIONS]

Cost per builder call over 100,000 calls on this Mac, a record built and its position read (`trials/pos`):

| [INDEX] | [RUNTIME] | [MEANS]                                | [BUILD_ΜS] | [READ_ΜS] | [NOTE]                                                                                                      |
| :-----: | :-------- | :------------------------------------- | :--------- | :-------- | :---------------------------------------------------------------------------------------------------------- |
|  [01]   | Node      | `new Error()` on a symbol              | 1.92       | 1.41      | `HEAD`'s form                                                                                               |
|  [02]   | Node      | `Error.captureStackTrace(holder)`      | 1.73       | 1.05      | Same V8 call sites                                                                                          |
|  [03]   | Node      | `util.getCallSites`                    | 5.7 to 40  | 0.16      | Stability 1.1, added `v22.9.0` (`doc/api/util.md:789-812`), frame counts 3 to 10, measured again 2026-11-24 |
|  [04]   | Deno      | `new Error()`                          | 2.15       | 2.25      |                                                                                                             |
|  [05]   | Deno      | `util.getCallSites`                    | 13.63      | 0.02      |                                                                                                             |
|  [06]   | Python    | No position                            | 0.185      |           | Baseline                                                                                                    |
|  [07]   | Python    | `sys._getframe(2)`                     | 0.406      |           | `HEAD`'s form                                                                                               |
|  [08]   | Python    | `inspect.currentframe().f_back.f_back` | 0.538      |           | Returns `None` where an implementation has no frames                                                        |
|  [09]   | Python    | `traceback.extract_stack(limit=3)`     | 5.582      |           |                                                                                                             |
|  [10]   | Python    | `sys._getframemodulename(2)`           | 0.223      |           | Module name alone, no file or line                                                                          |

- `sys._getframe` and `sys._getframemodulename` are each an implementation detail "not guaranteed to exist in all implementations" (`Doc/library/sys.rst:1007-1035`); CPython is the one interpreter `uv` installs by default
- Bun 1.4.5 drops a builder's frame where the builder returns `written(...)`, a tail call JavaScriptCore eliminates in strict code, so `stack[2]` of `HEAD`'s loader names the wrong frame in Bun, and `captureStackTrace` with the builder as its limit returns no frame there; Node and Deno keep every frame (`trials/pos/frames.ts`)
- First frame whose file lies outside the declaring package names the writer's call in all three runtimes
- Node's type stripping keeps line and column (section 07 row [02]); a definition bundled or compiled by another tool would carry that tool's lines unless it maps them, and the engine runs the source file, so none arises
- A Python definition is source the runner imports, so `co_filename` and `f_lineno` name its file and line; under `importlib` the file name is absolute, and `_kernel.py:41` already makes it relative

## [11]-[FAILURES]

What each failure gives under `HEAD` and under the runner of section 12, with `sysexits` names:

| [INDEX] | [FAILURE]                                  | [HEAD]                                                         | [RUNNER_FORM]                                                                                                                      |
| :-----: | :----------------------------------------- | :------------------------------------------------------------- | :--------------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | No runtime on `PATH`                       | `could not start node: …`, 69 `Unavailable`                    | `could not start node: …` or `could not start python3: …`, 69                                                                      |
|  [02]   | Node too old to strip types                | Node's `ERR_UNKNOWN_FILE_EXTENSION`, then 78                   | Same; the package's `engines` and `requires-python` state the runtime its installer reads (`BRIEF.md:197`)                         |
|  [03]   | Python below 3.15 with the package present | Not reachable                                                  | `SyntaxError` on `lazy import` of `_kernel.py:3`, exit 1, then 78                                                                  |
|  [04]   | Declaring package missing                  | Node's `ERR_MODULE_NOT_FOUND`, 78                              | Node's `ERR_MODULE_NOT_FOUND` for `zirbana`, Python's `No module named 'zirbana'`, each exit 1, then 78                            |
|  [05]   | Package of another release                 | `schema` refused, 65 `DataErr` (`SHAPE.md:669`)                | Same while the folder's two file names hold across releases                                                                        |
|  [06]   | Syntax error                               | Runtime's report, 78                                           | Same                                                                                                                               |
|  [07]   | Throw while the module evaluates           | Loader's report, 78                                            | Runtime's report, runner drains both streams first, 78                                                                             |
|  [08]   | No default export, or no backend value     | `printed no document: it has no default export…`, 78           | Runner's sentence in its language, exit 1, then 78                                                                                 |
|  [09]   | Exit 0 with nothing written                | Same sentence as row [08], 78                                  | Only by the definition's own `process.exit` or `sys.exit`: `ended before its document was written`, 78                             |
|  [10]   | Writes twice                               | Python's `emit` twice: concatenated JSON, a decode refusal, 65 | Not writable: no call exists, and the runner creates each file exclusively                                                         |
|  [11]   | Never exits                                | Engine waits                                                   | Engine waits, as `node backend.ts` and `python backend.py` do; an interrupt reaches the child through the terminal's process group |

## [12]-[RECOMMENDATION]

1. Document and map: two files, `document.json` and `written.json`, in a fresh folder the engine creates and names in `ZIRBANA_OUTDIR`, read after the definition exits 0
   - CDK and cdktf hand their output over the same way (section 06 rows [03], [04])
   - It is the one candidate with nothing to drain, nothing to leak, and nothing to read while waiting (section 04 rows [05], [06]), so the engine's half is spawn, wait, read
   - It holds in Node, Bun, Deno, and Python alike, and on Windows later, where a descriptor past 2 fails in Deno today and in Python's `pass_fds` on Windows
   - A package test runs a definition with a temporary folder in one variable, where `HEAD`'s tests hold two pipes and a `dup2` over their own descriptor 0
   - It removes `rustix::io::dup`, the leak of trial [07], `ZIRBANA_WRITTEN`, and Python's write to descriptor 0, which is input by convention
   - It costs Node's and Deno's permission models a write grant for one folder, where a descriptor passes unchecked
   - Strongest alternative: descriptor 3 for both, mapped by `command-fds`; it keeps the permission models' silence and loses Deno, Windows, and `posix_spawn`, adds `nix` beside `rustix`, and keeps two reads while waiting
2. TypeScript start: `node --input-type=module --eval 'import "zirbana/definition"' backend.ts` in the definition's folder, `node` from `PATH` as npm's own scripts find it, `NODE_OPTIONS` removed as today
   - Runner is a file of the package, built and tested with it, where `HEAD` holds 13 lines of JavaScript inside a Rust string, and Pulumi's Node host starts a runner its package ships the same way (section 06 row [01])
   - Node resolves `zirbana/definition` from the consumer's `node_modules` as the definition's own import resolves `zirbana`, so the engine knows no package path
   - Eval form runs alike in Bun and Deno, where `--import` does not (trial [12])
   - Runner catches the import's rejection, writes the runtime's report, and drains both streams before it ends with status 1, which replaces the `uncaughtException` hook; on success it writes both files and returns, and Node exits when the definition holds nothing open
   - Strongest alternative: `node --import zirbana/definition backend.ts`, which names `backend.ts` as Node's entry and loses Bun's `import.meta.main` and Deno's bare specifier
3. Python start: `python3 -m zirbana.definition backend.py`, `python3` from `PATH`, which `uv run` sets to the project's environment
   - Runner imports `backend.py` as a module through `importlib`, as Node imports `backend.ts`, and reads the one module-level value `backend(...)` returned, as the TypeScript runner reads the default export
   - A Python writer then writes `tools = backend("tools", ...)` and no `emit`, so neither language holds a call the other lacks, and `if __name__ == "__main__"` behaves as `import.meta.main` does
   - Dagster, Prefect, and Airflow import a Python file this way, and Dagster and Airflow find what it declares by type among its module-level values (section 06 rows [06] to [08])
   - Zero such values or two are refused by the runner, naming the names it found
   - `-m` puts the definition's folder on `sys.path`, as running the file would, so sibling modules import
   - Strongest alternative: `python3 backend.py` with `emit(...)` at its foot writing to `ZIRBANA_OUTDIR`, as CDK's `app.synth()` does; it keeps a call TypeScript has no counterpart for and the double-write case of section 11 row [10]
4. Language: the folder holds `backend.ts` or `backend.py`, and both is refused naming both
5. Source positions: kept as today, with TypeScript's frame read as the first frame outside the package in place of `stack[2]`, as Pulumi takes the first user frame

`HEAD` keeps: the default export, `written` in both kernels, the engine's nearest-path lookup of `emit.rs:62-81`, its exit statuses, stdout sent to stderr, and every refusal test. It replaces: the stdin pipe, the second pipe and its `dup`, `ZIRBANA_WRITTEN`, the loader string, the `uncaughtException` hook, Python's `emit` with its descriptor 0, and the pipes of `test_fixtures.py`.

## [13]-[DRAFTED_DECISIONS]

Rows of `DESIGN.md` section 16 as drafted:

| [INDEX] | [DECISION]                                                                                                                                                                                                                                                                                                                                                   | [REASON]                                                                                                                                                                                                                                                                                                  |
| :-----: | :----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | :-------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| [new-1] | A definition's document and its map of decision [451] reach the engine as `document.json` and `written.json` in a folder the engine creates for each run and names in `ZIRBANA_OUTDIR`, each created once and exclusively by the declaring package's runner, and the engine reads them after the definition exits 0 and reads neither after any other status | One transport holds in Node, Bun, Deno, and Python and on Windows, with nothing to drain while waiting and no descriptor a spawn on another thread inherits, where a pipe on descriptor 0, a descriptor past 2, and a socket each failed one of those by trial (research `definition-run.md`, 2026-11-24) |
| [new-2] | The engine starts a TypeScript definition as `node --input-type=module --eval 'import "zirbana/definition"' backend.ts` and a Python one as `python3 -m zirbana.definition backend.py`, each in the definition's folder, the runtime found on `PATH`, and `NODE_OPTIONS` removed                                                                             | Runner is a file of the declaring package that its own tests and checks read, each runtime resolves it from the consumer's environment as the definition resolves `zirbana`, and npm's scripts and `uv run` each put that runtime first on `PATH` (research `definition-run.md`, 2026-11-24)              |
| [new-3] | A Python definition declares its backend as one module-level value `backend(...)` returned, under any name, and calls no `emit`; the runner refuses a file holding none or two, naming what it found                                                                                                                                                         | Python writer writes no call a TypeScript writer does not, as a default export is a value the runner reads (owner, 2026-11-24, on the Python start: "no unusual workarounds for py or ts")                                                                                                                |
| [new-4] | Each runner imports the definition as a module, so `import.meta.main` is false and `__name__` is the file's stem, and a throw while it evaluates is reported in the runtime's own form after stdout and stderr drain, ending with status 1                                                                                                                   | Node drops pending pipe writes on `process.exit` and on an uncaught throw, and delivered every byte when the runner caught the import's rejection and drained (research `definition-run.md` trials [04], [05])                                                                                            |
| [new-5] | A folder holding both `backend.ts` and `backend.py` is refused, naming both, with status 78                                                                                                                                                                                                                                                                  | No variable of `npx` or `uv run` names the writer's language, and the folder is what a writer edits                                                                                                                                                                                                       |
| [new-6] | The TypeScript kernel's position of a record is the first frame outside the declaring package                                                                                                                                                                                                                                                                | Tail call drops the builder's frame in Bun, so a fixed index names the wrong frame there (research `definition-run.md` section 10)                                                                                                                                                                        |
| [new-7] | A runtime that cannot start exits 69 naming it, a definition that fails or ends with no document 78, a refused document 65, and the definition's own stdout reaches the engine's stderr                                                                                                                                                                      | Statuses of `ARCHITECTURE.md` section 04.2 stay, extended to Python                                                                                                                                                                                                                                       |

## [14]-[ARCHITECTURE_LINES]

`ARCHITECTURE.md` section 04.2 as it would read, table rows [01] and [02] and the bullets that change:

| [INDEX] | [LANGUAGE] | [A_CONSUMER_RUNS]     | [WHAT_RUNS_THE_FILE]                                                                                 |
| :-----: | :--------- | :-------------------- | :--------------------------------------------------------------------------------------------------- |
|  [01]   | TypeScript | `npx zirbana plan`    | Node on `PATH`, started by the engine with the package's runner `zirbana/definition` on `backend.ts` |
|  [02]   | Python     | `uv run zirbana plan` | `python3` on `PATH`, started by the engine as `python3 -m zirbana.definition backend.py`             |

- A definition is a module whose backend value its declaring package's runner writes as `document.json` into a folder the engine names in `ZIRBANA_OUTDIR`, and the engine reads it after the definition exits 0, so what a definition prints never reaches it
- Beside it the runner writes `written.json`, a map from a document path to the file and line of the writer's source that wrote it, and a refusal of a path names the nearest one that map holds (`DESIGN.md` decision [451]); a runtime that writes no map gets the refusal's sentence alone
- A TypeScript definition's backend is its default export, and a Python definition's is the one module-level value `backend(...)` returned; neither calls `emit`
- A folder holds `backend.ts` or `backend.py`, and both is refused
- The engine tells failures apart by exit status: no definition 66, an unreadable one 77, a folder in its place 74, a runtime not startable 69, a definition that fails or writes no document 78, a refused document 65

## [15]-[SLICE]

One front slice, `crates/zirbana/src/commands/emit.rs` and both kernels, test-first.

Files:
- `packages/javascript/zirbana/src/definition.ts`, new, and `"./definition"` in `package.json` `exports`
- `packages/python/zirbana/python/zirbana/definition.py`, new, run by `-m`
- `packages/python/zirbana/python/zirbana/_kernel.py` loses `emit` and gains a record of each value `backend` returned; `__init__.py` drops `emit` and its docstring's word
- `packages/javascript/zirbana/src/kernel.ts`, the frame rule of [new-6]
- `crates/codegen/src/python/builders.rs` where `backend` returns through the kernel's new record, and the generated files `cargo xtask write` rewrites
- `crates/zirbana/src/commands/emit.rs` and `main.rs`: language by file, the folder, the start of [new-2], the read after exit; `tempfile` moves to `[dependencies]` of `crates/zirbana/Cargo.toml`
- `tests/fixtures/*/backend.py`, 24 files, `emit(backend(...))` to `<name> = backend(...)`, with no `document.json` changed by a byte
- `crates/zirbana/tests/emit.rs` and `packages/python/zirbana/tests/test_fixtures.py`
- `SHAPE.md:637, 660-662`, `ARCHITECTURE.md:231-243`, `STANDARD.md:19` row [09] and `:166`, by the directing session

Tests in order, each red before its code:
1. `each_fixture_definition_prints_its_golden_document_alone` runs each fixture folder twice, once holding `backend.ts` alone and once `backend.py` alone: red, since the engine starts Node alone
2. Python cases of `definition_at_fault_exits_its_status_and_names_the_fault`: a throw, a syntax error, no backend value, two backend values naming both, `sys.exit(0)` before the value, a 1 MiB print then a throw delivering every byte: red
3. Folder holding both files exits 78 naming both: red
4. Python cases of `refused_document_names_the_line_its_nearest_record_was_built_at_where_a_builder_returned_one`: red, since no Python map reaches the engine
5. TypeScript definition whose document lists the descriptors it holds open (`readdirSync("/dev/fd")`) while the engine's test spawns another child at once: holds 0 to 2 and the one `readdirSync` opens: red under `HEAD`, which leaks the `dup`
6. Node definition that logs 1 MiB through `console.log` and throws, read through a pipe: every byte and the report, which stays green through the transport change
7. `test_fixtures.py`: `_defined` runs `python3 -m zirbana.definition backend.py` with a temporary `ZIRBANA_OUTDIR`; the `emitted` fixture and its `dup2` go, and its two in-process cases become runner cases
8. `node_that_cannot_start_exits_unavailable` gains `python3`

Goldens: every `tests/fixtures/*/document.json` stays, and each `backend.py` changes its last statement alone.

What the rebuild after it looks for:
- `rustix::io::dup`, `ZIRBANA_WRITTEN`, a pipe, and `--eval` text beyond one import line left in the engine
- Sentence stated in both a runner and the engine, and one stated in both runners where the engine could state it once
- `EngineError::Unprinted` keeping a meaning the runner now owns
- Python runner that reads `sys.modules` or module globals by more than one rule
- Traceback's runner frames, which Python prints above the writer's and the runner can drop
- Metrics: `emit.rs` lines and the binary's dependency count

## [16]-[UNVERIFIED]

- Unverified: a Unix socket on Windows from Node's `net.connect`, which treats a path as a named pipe there; settled by a run on Windows
- Unverified: Node older than `v22.18.0` failing with `ERR_UNKNOWN_FILE_EXTENSION` on `backend.ts`, where this Mac holds Node 26 and 27 alone; settled by `mise exec node@22.17 -- node backend.ts`
- Unverified: `hyperfine` times on a shared machine, with standard deviations to 17 ms
- Unverified: what CDK does for a Python app that never calls `synth()`, and what Aspire does for a guest that exits 0 without `run()` (`peers/notes.md`)
