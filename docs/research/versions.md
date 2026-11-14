# [VERSIONS]

Facts behind one rule, newest only: the newest stable version of each tool this product stands on, and each prerelease of a newer one, read on 2026-11-14. Facts come from registry APIs (npm, crates.io, PyPI, NuGet, the Node distribution index, .NET release metadata), from GitHub release and tag APIs, and from the pages each row names. Unverified marks what no page confirmed. No row recommends a version: `BRIEF.md` section 09 states the rule, and `ARCHITECTURE.md` section 07 lists what this product is shaped for.

## [01]-[TYPESCRIPT]

| [INDEX] | [THING]                       | [NEWEST_STABLE]                       | [PRERELEASE_OF_NEWER]                                         |
| :-----: | :---------------------------- | :------------------------------------ | :------------------------------------------------------------ |
|  [01]   | TypeScript 7, the native port | `typescript@7.0.2`, 2026-07-08        | `7.1.0-beta`, 2026-10-20, with nightlies as `typescript@next` |
|  [02]   | `@typescript/native-preview`  | Last published `7.0.0-dev.20260707.2` | None, replaced by `typescript@next`                           |
|  [03]   | TypeScript 6                  | 6.0.3, 2026-04-16, its last release   | None                                                          |

- The binary of TypeScript 7 is `tsc`, and `tsgo` of the native preview is obsolete — <https://devblogs.microsoft.com/typescript/announcing-typescript-7-0/>
- 7.0 defaults: `strict: true`, `module: esnext`, `types: []`, `rootDir: ./`, `noUncheckedSideEffectImports: true`
- 7.0 removes `target es5`, `downlevelIteration`, `moduleResolution` of `node`, `node10`, and `classic`, `module` of `amd`, `umd`, `systemjs`, and `none`, `baseUrl`, `esModuleInterop: false`, the `module` keyword for namespaces, and import `asserts`
- The 7.0 announcement does not mention `erasableSyntaxOnly`
- 7.1 brings the compiler API back as `typescript/sync` and `typescript/async` — <https://devblogs.microsoft.com/typescript/announcing-typescript-7-1-beta/>
- 7.1 adds the `es2026` target, `import source`, attribute-typed ambient modules (`declare module "*" with {type:"css"}`), `contentMappers`, and stricter distributive conditionals
- A release candidate of 7.1 is planned about a month after its beta, and a final release shortly after
- TypeScript 6 stays as `@typescript/typescript6`, which provides a `tsc6` binary — <https://registry.npmjs.org/typescript>

## [02]-[NODE]

| [INDEX] | [THING]        | [NEWEST_STABLE]                                                         | [PRERELEASE_OF_NEWER]                                                    |
| :-----: | :------------- | :---------------------------------------------------------------------- | :----------------------------------------------------------------------- |
|  [01]   | Release lines  | 26.13.1, Active LTS "Lithium" since 2026-10-28                          | `v27.0.0-alpha.0.0.0`, 2026-10-29, and `v27.0.0-alpha.0.1.0`, 2026-11-12 |
|  [02]   | Older lines    | 24.22.3 in maintenance, 22.23.5, and 25 at end of life since 2026-06-01 | None                                                                     |
|  [03]   | Node-API       | Version 10                                                              | None                                                                     |
|  [04]   | Type stripping | Stable and on by default in 26                                          | The same in 27                                                           |

- Node 27 becomes Current on 2027-04-22 and LTS on 2027-10-20, and reaches end of life on 2030-04-30 — <https://nodejs.org/dist/index.json>, <https://raw.githubusercontent.com/nodejs/Release/main/schedule.json>
- From 27 one major ships per year in April, every release becomes LTS in October, the odd and even split ends, and a version number matches its year — <https://nodejs.org/en/blog/announcements/evolving-the-nodejs-release-schedule>
- An alpha is a signed, tagged release tested through CITGM, with semver-major changes allowed, running October to March, and not for production
- That page shows tags like `27.0.0-alpha.1`, the real tags are `alpha.0.0.0` and `alpha.0.1.0`, and the page states that its schedule is not final
- Node 27 carries V8 15.6, whose `v8.serialize` and `structuredClone` format an older Node cannot read — <https://nodejs.org/en/blog/release/v27.0.0-alpha.0.0.0>
- Node 27 also: `NODE_MODULE_VERSION` 153, `node::ObjectWrap` deprecated, OpenSSL 3 or later required, an `--allow-env` permission, `req.headers` of `http` with a null prototype, `domain` deprecated at runtime, an experimental `net/promises`, and a test runner moved to AsyncLocalStorage
- `--experimental-transform-types` is removed in 26 and 27, so erasable syntax alone runs — <https://github.com/nodejs/node/blob/v26.13.1/doc/api/typescript.md>
- `node:sqlite` is at stability 1.2, a release candidate, and the permission model is stable
- Node-API 10 is supported from 22.14 and 23.6, and `NODE_API_SUPPORTED_VERSION_MAX` is 10 on 22.23.5, 24.22.3, 26.13.1, the 27 alpha, and main — <https://github.com/nodejs/node/blob/main/src/node_version.h>

## [03]-[BUN_AND_DENO]

| [INDEX] | [THING] | [NEWEST_STABLE]   | [PRERELEASE_OF_NEWER]                            |
| :-----: | :------ | :---------------- | :----------------------------------------------- |
|  [01]   | Bun     | 1.4.4, 2026-10-22 | Canary `1.4.4-canary.20261113.1`, and no 2.x tag |
|  [02]   | Deno    | 2.9.8, 2026-10-21 | None, and no v3 tag                              |

- Bun — <https://registry.npmjs.org/bun>
- Deno announced on 2026-10-09 that its team joins Cloudflare, that its runtime gets one year of monthly fix releases before development ends, and that Deno Deploy shuts down after six months — <https://deno.com/blog/cloudflare>

## [04]-[PACKAGE_MANAGERS]

| [INDEX] | [THING] | [NEWEST_STABLE]                                           | [PRERELEASE_OF_NEWER] |
| :-----: | :------ | :-------------------------------------------------------- | :-------------------- |
|  [01]   | pnpm    | 12.18.0 as `latest`, 2026-11-05, and 12.21.0 as `next-12` | None, and no 13.x     |
|  [02]   | npm     | 12.2.2, 2026-11-04                                        | None                  |

- pnpm 12.0 shipped on 2026-08-26 and is a rewrite in Rust — <https://pnpm.io/blog/releases/12.0>
- From pnpm 11 `.npmrc` holds registry and authentication alone, and every other setting sits in `pnpm-workspace.yaml` — <https://pnpm.io/blog/releases/11.0>
- From pnpm 11 the `"pnpm"` field of `package.json` is ignored, an `allowBuilds` map replaces `onlyBuiltDependencies`, `minimumReleaseAge` defaults to 1440, settings read from `pnpm_config_*` variables, and Node 22 or later is required
- From pnpm 12 an unknown workspace key is an error where the pnpm version is pinned, and `--frozen-lockfile false` is gone
- npm 12.0.0 shipped on 2026-07-08, and Node 26 bundles npm 11.20.0 — <https://github.com/npm/cli/releases/tag/v12.0.0>
- npm 12 blocks lifecycle scripts of dependencies unless the root `allowScripts` allows them, defaults `allow-git` and `allow-remote` to `none`, throws on an unknown flag, and ignores `npm-shrinkwrap.json`
- npm 12 requires Node 22.22.2 or later of 22, 24.15.0 or later of 24, or 26 and later
- Per-platform packages take `os`, `cpu`, and `libc` fields, with `libc` only beside `os: linux` — <https://napi.rs/docs/deep-dive/release>
- The napi-rs layout is a root package with exact-version `optionalDependencies`, platform packages named like `pkg-linux-x64-gnu`, and settings under `napi.binaryName` and `napi.targets`

## [05]-[PYTHON]

| [INDEX] | [THING]          | [NEWEST_STABLE]                               | [PRERELEASE_OF_NEWER]          |
| :-----: | :--------------- | :-------------------------------------------- | :----------------------------- |
|  [01]   | CPython          | 3.15.2, 2026-10-25, with 3.15.0 on 2026-10-09 | 3.16.0a2, 2026-11-10           |
|  [02]   | `abi3t`, PEP 803 | Final, in 3.15                                | PEP 809, "abi2026", is a draft |
|  [03]   | uv, `uv_build`   | 0.13.8, 2026-11-12                            | None                           |
|  [04]   | PyO3             | 0.30.1, 2026-10-14                            | None                           |
|  [05]   | maturin          | 1.16.0, 2026-10-29                            | None                           |

- CPython 3.16 reaches beta 1 on 2027-05-04 and its final release on 2027-10-05 — <https://peps.python.org/pep-0826/>
- PEPs final in 3.15: 803 `abi3t`, 793 `PyModExport`, 820 `PySlot`, 810 lazy imports, 814 `frozendict`, 686 UTF-8 mode by default, 747 TypeForm, 728 extra items of a TypedDict, 800 disjoint bases, and 661 sentinels — <https://peps.python.org/api/peps.json>
- Template strings, PEP 750, came in 3.14, and 3.16 has one accepted PEP, 828, `yield from` in async generators
- `abi3t` recommends the wheel tag `cp315-abi3.abi3t`, is chosen with `Py_TARGET_ABI3T`, and makes `PyObject` opaque — <https://peps.python.org/pep-0803/>
- `abi3t` requires the `PyModExport_<name>` hook with a mandatory `Py_mod_abi` slot, and `PyInit_*` is soft-deprecated with no removal date — <https://peps.python.org/pep-0793/>
- `[dependency-groups]`, PEP 735, declares development dependencies under uv, and `tool.uv.dev-dependencies` is legacy and slated for removal — <https://docs.astral.sh/uv/concepts/build-backend/>
- `uv_build` supports pure Python alone, and is pinned as `uv_build>=0.13.8,<0.14`
- PyO3 has features `abi3t` and `abi3t-py315` since 0.29, drops Python 3.8, and needs Rust 1.85 or later — <https://github.com/PyO3/pyo3/releases/tag/v0.29.0>
- maturin supports `abi3t` since 1.14, fixed its `PyModExport` check in 1.15, and fixed stable-ABI file names of 3.15 in 1.16 — <https://github.com/PyO3/maturin/releases>

## [06]-[DOTNET]

| [INDEX] | [THING]        | [NEWEST_STABLE]                            | [PRERELEASE_OF_NEWER]                                           |
| :-----: | :------------- | :----------------------------------------- | :-------------------------------------------------------------- |
|  [01]   | .NET 11, C# 15 | 11.0.0 with SDK 11.0.100, 2026-11-10       | None of .NET 12 in release metadata, and its date is unverified |
|  [02]   | csbindgen      | 1.9.8, 2026-05-20, in an active repository | None                                                            |

- .NET 11 is a standard-term release, with end of life on 2028-11-14 — <https://builds.dotnet.microsoft.com/dotnet/release-metadata/releases-index.json>
- C# 15 with no preview flag: `union` types, `closed` hierarchies, extension indexers, `with(...)` collection arguments, and labeled `break` and `continue` — <https://learn.microsoft.com/en-us/dotnet/csharp/whats-new/csharp-15>
- Memory-safety rules need `preview`, and runtime-async stays a preview behind `<Features>runtime-async=on</Features>`
- `dotnet new sln` creates `.slnx` since 10, file-based programs gain `#:include` in 11 and item metadata on `#:package`, and `:` is refused in `#:property` names — <https://github.com/dotnet/docs/blob/main/docs/core/whats-new/dotnet-11/sdk.md>
- NuGet gains a setting for a minimum publication age of a package
- Native libraries per runtime identifier sit under `runtimes/{rid}/native` of one package — <https://learn.microsoft.com/en-us/nuget/create-packages/supporting-multiple-target-frameworks>
- csbindgen emits `[DllImport]` and no `LibraryImport` — <https://github.com/Cysharp/csbindgen>

## [07]-[RUST]

| [INDEX] | [THING]      | [NEWEST_STABLE]     | [PRERELEASE_OF_NEWER]                                                           |
| :-----: | :----------- | :------------------ | :------------------------------------------------------------------------------ |
|  [01]   | rustc, Cargo | 1.100.0, 2026-11-12 | None read                                                                       |
|  [02]   | Edition      | 2024                | None: no 2027 edition exists, and rustc holds an unstable `EditionFuture` alone |

- 1.100 makes the never type `!` and custom allocators stable, and adds `[lints.cargo]` with `unused_dependencies`, dependency cooldowns by a minimum publish age, and a new layout of the build directory — <https://github.com/rust-lang/rust/blob/master/RELEASES.md>
- Under that layout artifacts are found through JSON messages
- `build.build-dir` is stable since 1.91, and resolver 3 since 1.84
- On edition 2024 and later `default-features = false` overrides an inherited workspace dependency
- Edition — <https://github.com/rust-lang/rust/blob/master/compiler/rustc_span/src/edition.rs>
- Still unstable: `-Zscript`, public dependencies, and artifact dependencies through `-Zbindeps` — <https://doc.rust-lang.org/nightly/cargo/reference/unstable.html>

How large Rust workspaces run their tasks and pin their tools, from each repository root on github.com:

| [INDEX] | [PROJECT]         | [TASKS]                                                       | [REPOSITORY]         |
| :-----: | :---------------- | :------------------------------------------------------------ | :------------------- |
|  [01]   | Biome             | `justfile` and `xtask`, with cargo aliases to `xtask_codegen` | `biomejs/biome`      |
|  [02]   | oxc               | `justfile` and a `tasks` folder                               | `oxc-project/oxc`    |
|  [03]   | Rolldown          | `justfile` and pnpm                                           | Not named            |
|  [04]   | Restate           | `justfile` and `cargo xtask`                                  | `restatedev/restate` |
|  [05]   | uv                | A cargo alias to a `uv-dev` crate                             | Not named            |
|  [06]   | Turso             | A Makefile and cargo-dist                                     | Not named            |
|  [07]   | Temporal sdk-core | `mise.toml` and cargo aliases                                 | Not named            |

- None of those uses cargo-make
- `rust-toolchain.toml` pins an exact channel in them: 1.100.0, 1.99.0, 1.98.1

## [08]-[BINDING_TOOLS_AND_DOCKER]

| [INDEX] | [THING]       | [NEWEST_STABLE]                                                        | [PRERELEASE_OF_NEWER]                           |
| :-----: | :------------ | :--------------------------------------------------------------------- | :---------------------------------------------- |
|  [01]   | napi-rs       | `napi` 3.16.2, 2026-11-11, `napi-derive` 3.7.1, `@napi-rs/cli` 3.10.12 | None, and no 4.x                                |
|  [02]   | neon          | 1.1.2, 2026-10-02                                                      | 1.2.0-alpha.0, 2025-12-05                       |
|  [03]   | schemars      | 1.2.3, 2026-10-12                                                      | None                                            |
|  [04]   | JSON Schema   | 2020-12                                                                | A stable "v1/2026" is planned and not published |
|  [05]   | typify        | 0.8.0                                                                  | 0.10.0-alpha.3, 2026-10-14                      |
|  [06]   | bollard       | 0.21.1, 2026-08-16                                                     | None                                            |
|  [07]   | Docker Engine | 29.9.3 with API 1.56, 2026-11-03                                       | 29.10.0-rc.2 with API 1.57, 2026-11-12          |

- napi — <https://crates.io/crates/napi>
- neon — <https://crates.io/crates/neon>
- Examples in the schemars README default to `$schema` 2020-12, with draft-07 as an option — <https://github.com/GREsau/schemars>
- JSON Schema — <https://json-schema.org/specification>
- The main branch of typify still uses the types of schemars 0.8, a draft-07 model — <https://github.com/oxidecomputer/typify>
- bollard carries Docker Engine API 1.52 — <https://github.com/fussybeaver/bollard>
- Docker Engine — <https://github.com/moby/moby/releases>

## [09]-[OPENTOFU]

| [INDEX] | [THING]  | [NEWEST_STABLE]                               | [PRERELEASE_OF_NEWER]                     |
| :-----: | :------- | :-------------------------------------------- | :---------------------------------------- |
|  [01]   | OpenTofu | 1.13.9, 2026-11-05, with 1.13.0 on 2026-09-30 | None: 1.14.0 is unreleased and has no tag |

- 1.13 is supported until 2028-02-01 — <https://github.com/opentofu/opentofu/blob/main/CHANGELOG.md>
- 1.13: `apply -json` emits `apply_progress` heartbeats, `show -json` works with ephemeral resources from 1.13.1, WinRM is removed, and `-lint` and symbol libraries are experimental
- 1.14 on the main branch: typed module outputs, `provider_meta` ignored, discovery of `*.tfrc`, no 32-bit builds, and an optional `error_message` in tests

## [10]-[GITHUB_ACTIONS]

| [INDEX] | [THING]                 | [STANDING]                                                                               | [PAGE]                                                                                               |
| :-----: | :---------------------- | :--------------------------------------------------------------------------------------- | :--------------------------------------------------------------------------------------------------- |
|  [01]   | Workflow lockfiles      | Generally available 2026-10-28                                                           | <https://github.blog/changelog/2026-10-28-github-actions-workflow-lockfiles-are-generally-available> |
|  [02]   | `pull_request_target`   | Blocked by default in public repositories from 2026-12-02                                | <https://github.blog/changelog/2026-11-02-pull_request_target-blocked-by-default-december-2>         |
|  [03]   | Parallel steps          | 2026-06-25: `background`, `wait`, `wait-all`, `cancel`, `parallel`                       | <https://github.blog/changelog/2026-06-25-actions-steps-can-now-be-run-in-parallel/>                 |
|  [04]   | Permission and contexts | 2026-09-03: a `vulnerability-alerts` permission, and `job.workflow_*` context properties | <https://github.blog/changelog/2026-09-03-github-actions-early-september-2026-updates/>              |
|  [05]   | OIDC subject            | `sub` is `repo:owner@id/repo@id:…` for repositories created or renamed after 2026-07-15  | <https://github.blog/changelog/2026-04-23-immutable-subject-claims-for-github-actions-oidc-tokens>   |
|  [06]   | YAML anchors            | Supported since 2025-09-18                                                               | <https://github.blog/changelog/2025-09-18-actions-yaml-anchors-and-non-public-workflow-templates/>   |
|  [07]   | Immutable actions       | Unverified                                                                               | None                                                                                                 |

- The lockfile is `.github/workflows/actions.lock`, generated with `gh actions-lock`, and an administrator can turn on a "Require lockfile" policy
- A lack of YAML merge keys is reported by third parties alone

## [11]-[MODEL_CONTEXT_PROTOCOL]

| [INDEX] | [THING]       | [NEWEST_STABLE]     | [PRERELEASE_OF_NEWER]                        |
| :-----: | :------------ | :------------------ | :------------------------------------------- |
|  [01]   | Specification | Revision 2026-07-28 | A draft with minor changes alone and no date |

- That revision is stateless: no `initialize` handshake, and protocol version and capabilities travel in `_meta` of each request — <https://modelcontextprotocol.io/specification/2026-07-28/changelog>
- `server/discover` is required, and it is the compatibility probe over stdio
- Results need `resultType`, and results of several round trips (`input_required`) replace requests a server starts
- `ping` and `logging/setLevel` are removed, and tasks moved to an extension
- Schemas allow any keyword of JSON Schema 2020-12
- Roots, Sampling, and Logging are deprecated, and over stdio logs go to stderr

## [12]-[PRERELEASE_ALONE]

What exists in a prerelease and in no stable release:

| [INDEX] | [PRERELEASE]                      | [HOLDS_ALONE]                                                                                                                                                                 |
| :-----: | :-------------------------------- | :---------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | TypeScript 7.1 beta               | The compiler API `typescript/sync` and `typescript/async`, the `es2026` target, `import source`, attribute-typed ambient modules, and `contentMappers`                        |
|  [02]   | Node 27 alpha                     | A changed V8 serialization format, `NODE_MODULE_VERSION` 153, `--allow-env`, a null prototype on `req.headers`, and `domain` and OpenSSL engine interfaces gone or deprecated |
|  [03]   | Python 3.16 alpha                 | For an extension nothing beyond `abi3t` and `PyModExport` of 3.15, and for a library PEP 828 alone                                                                            |
|  [04]   | Docker 29.10 release candidate    | Engine API 1.57, with bollard on 1.52                                                                                                                                         |
|  [05]   | neon 1.2 alpha, typify 0.10 alpha | Unverified                                                                                                                                                                    |

- Addons over Node-API are unaffected by `NODE_MODULE_VERSION` 153, and stay on version 10
- No prerelease of a newer major exists for Bun, Deno, pnpm, npm, uv, PyO3, maturin, napi-rs, schemars, OpenTofu, the Rust edition, or .NET 12

## [13]-[UNVERIFIED]

- Unverified: the date of a first .NET 12 preview
- Unverified: a tool that replaces csbindgen, since none was found
- Unverified: what neon 1.2 alpha and typify 0.10 alpha change in shape
- Unverified: which JSON Schema draft `@typespec/json-schema` 1.18.0 targets
- Unverified: quicktype, which was not read
- Unverified: immutable actions of GitHub Actions
