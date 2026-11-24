# [ENGINE_AND_SDK]

Facts behind two decisions: how one implementation serves many languages, and what an engine reuses beneath it. Two research agents read each page on 2026-11-13, and every row names its page. Decisions made from these facts sit in `BRIEF.md` and `ARCHITECTURE.md`.

## [01]-[ONE_CORE_MANY_LANGUAGES]

| [INDEX] | [MECHANISM]       | [WRITTEN_ONCE]                          | [WRITTEN_PER_LANGUAGE]                 | [CONSUMER_NEEDS]                             |
| :-----: | :---------------- | :-------------------------------------- | :------------------------------------- | :------------------------------------------- |
|  [01]   | Pulumi            | Engine, providers, JSON schema          | Language host, code generator          | `pulumi` CLI and plugins                     |
|  [02]   | Dagger            | Engine, GraphQL schema, modules         | SDK runtime, code generator            | `dagger` CLI and a container engine          |
|  [03]   | Aspire            | .NET host, integrations with attributes | Guest code generator                   | Node, and a CLI bundle of about 200 MB       |
|  [04]   | jsii, CDK Terrain | TypeScript library                      | Runtime client, binding generator      | Node on `PATH` under every language          |
|  [05]   | Rust core, FFI    | Rust core                               | Bridge crate and idiomatic layer       | Nothing, a package includes a native library |
|  [06]   | Wasm components   | Core component and WIT                  | Host bindings                          | A Wasm runtime, none for .NET today          |
|  [07]   | API description   | Specification                           | Emitter and generated client           | A server running elsewhere                   |

- Pulumi: a JSON package schema "drives code generation for SDKs in each supported Pulumi language", with enums, defaults, and discriminated unions — <https://www.pulumi.com/docs/iac/guides/building-extending/packages/schema/>
- Pulumi: a component written in TypeScript and used from Python needs Node at runtime — <https://www.pulumi.com/docs/iac/concepts/components/cross-language-components>
- Dagger: SDKs are generated clients over one GraphQL API, and 1.0 is in beta since 2026-10-23 — <https://dagger.io/blog/graphql>, <https://dagger.io/blog/dagger-10-beta>
- Aspire: a guest program in TypeScript talks JSON-RPC over a local socket to a .NET host, and bindings are generated — <https://aspire.dev/architecture/multi-language-architecture.md>
- Aspire: TypeScript AppHost is generally available from 13.4, with Python, Java, and Go in preview — <https://devblogs.microsoft.com/aspire/whats-new-aspire-13-4/>
- jsii: each language starts a child `node` process, one round trip per operation, and imports are reported "extremely slow" — <https://aws.github.io/jsii/overview/runtime-architecture/>, <https://github.com/aws/jsii/issues/3389>
- CDK for Terraform: archived 2025-12-10, having "did not find product-market fit at scale" — <https://github.com/hashicorp/terraform-cdk>
- Temporal: one Rust core holds polling and state machines under TypeScript (neon), Python (PyO3), Ruby (magnus), and .NET (C bridge) — <https://raw.githubusercontent.com/temporalio/sdk-core/master/ARCHITECTURE.md>
- Encore: a Rust runtime in one process with Node through napi-rs — <https://encore.dev/blog/rust-runtime>
- Binding toolchains: napi 3.16.2, PyO3 0.30.1 with maturin 1.16.0, csbindgen 1.9.8 for C# — <https://crates.io/crates/napi>, <https://github.com/PyO3/pyo3/releases>, <https://github.com/Cysharp/csbindgen>
- UniFFI 0.32.2 supports Kotlin, Swift, Python, and Ruby itself, C# through a third party, and no TypeScript — <https://github.com/mozilla/uniffi-rs>
- WASI 0.3.0 has no process interface, and `wasmtime-dotnet` has no component support — <https://wasi.dev/releases/wasi-p3>, <https://github.com/bytecodealliance/wasmtime-dotnet/issues/324>
- TypeSpec 1.18.0: JSON Schema and OpenAPI emitters are stable, and every client emitter is preview — <https://typespec.io/docs/emitters/clients/introduction/>
- Stainless is winding down its hosted generator, and Fern was acquired by Postman — <https://www.stainless.com/blog/stainless-is-joining-anthropic>, <https://buildwithfern.com/learn/sdks/overview/introduction>

Protocols between a thin SDK and a local engine:
- gRPC: Pulumi, with `grpcio` as a native wheel of about 7 MB in Python — <https://pypi.org/pypi/grpcio/json>
- JSON-RPC 2.0: Aspire over local sockets, LSP and MCP over stdio — <https://modelcontextprotocol.io/specification/latest/changelog>
- GraphQL over HTTP: Dagger

Publishing an engine binary inside a language package:
- npm: one optional dependency per platform, as esbuild, Biome, and Turborepo do — <https://registry.npmjs.org/esbuild/latest>
- pnpm 10 and Bun run no install scripts by default, so a binary must arrive without one — <https://pnpm.io/blog/releases/10.26>, <https://bun.com/docs/pm/lifecycle>
- Python: wheels holding a binary through maturin `bindings = "bin"`, as uv does, under a 100 MB file limit — <https://github.com/astral-sh/uv/blob/main/pyproject.toml>
- .NET 10 SDK: platform-specific tool packages — <https://learn.microsoft.com/dotnet/core/tools/rid-specific-tools>

Language runtimes, newest stable on 2026-11-13:

| [INDEX] | [RUNTIME] | [VERSION]                       | [FACT]                                                               |
| :-----: | :-------- | :------------------------------ | :------------------------------------------------------------------- |
|  [01]   | Node      | 26.13.1, LTS since 2026-10-28   | Runs `.ts` directly, erasable syntax alone: no `enum`, no decorators |
|  [02]   | Deno, Bun | 2.9.8, 1.4.4                    | Run `.ts` directly                                                   |
|  [03]   | Python    | 3.15.2                          | None                                                                 |
|  [04]   | .NET      | 11.0.0, with 10.0.15 as LTS     | `dotnet run app.cs` runs one file as a program                       |
|  [05]   | Rust      | 1.100.0                         | None                                                                 |
|  [06]   | Go        | 1.27.4                          | None                                                                 |

Rows rest on <https://nodejs.org/api/typescript.html>, <https://endoflife.date/nodejs>, <https://endoflife.date/python>, <https://learn.microsoft.com/dotnet/core/sdk/file-based-apps>, and <https://static.rust-lang.org/dist/channel-rust-stable.toml>.

## [02]-[WHAT_AN_ENGINE_REUSES]

| [INDEX] | [OPTION]         | [FORM]                                 | [SIZE]                  | [FACT_THAT_DECIDES]                                         |
| :-----: | :--------------- | :------------------------------------- | :---------------------- | :---------------------------------------------------------- |
|  [01]   | OpenTofu 1.13.9  | CLI driven as a subprocess, JSON input | 31 to 33 MB             | Every Terraform provider, client-side state encryption      |
|  [02]   | Pulumi 3.276.0   | CLI driven through Automation API      | 91 to 98 MB, plus 50 MB | Terraform-only vendors need a bridge plugin                 |
|  [03]   | Own engine       | Providers hosted over their protocol   | None                    | Plan, state, and recovery become this product's code        |

- OpenTofu cannot be imported as a library: its code sits under `internal/` — <https://github.com/opentofu/opentofu>
- OpenTofu streams JSON lines for plan and apply, and prints plan and state as JSON — <https://opentofu.org/docs/internals/machine-readable-ui/>, <https://opentofu.org/docs/internals/json-format/>
- OpenTofu encrypts state and plan on its client with keys from PBKDF2, a cloud key service, or OpenBao — <https://opentofu.org/docs/language/state/encryption/>
- OpenTofu provider settings still take only values known before apply, and deferred actions are unreleased — <https://opentofu.org/docs/language/providers/configuration/>, <https://github.com/opentofu/opentofu/issues/4697>
- OpenTofu is MPL-2.0 and a CNCF Sandbox project — <https://www.cncf.io/projects/opentofu/>
- Pulumi's Automation API still drives its CLI and can install it — <https://www.pulumi.com/docs/iac/automation-api/>
- SST's CLI is Go, downloads the `pulumi` binary, and runs it as a subprocess with a file state store — <https://github.com/anomalyco/sst/blob/dev/pkg/project/run.go>
- Oxid, a Rust engine, speaks the Terraform provider protocol directly and is at v0.4.4 — <https://oxid.sh/docs/architecture>
- Terraform's registry allows downloads "solely for use with, or in support of, HashiCorp Terraform" — <https://registry.terraform.io/terms>
- Unverified: usage terms of `registry.opentofu.org`, where no restriction was found
- Alchemy v2 is beta at `2.0.0-beta.87`, and Formae is source-available at 0.90.5 — <https://github.com/alchemy-run/alchemy>, <https://github.com/platform-engineering-labs/formae>
- No engine released in 2026 was found that is documented as a library to build on

## [03]-[RUST_AGAINST_GO]

| [INDEX] | [CAPABILITY]              | [GO]                                     | [RUST]                                            |
| :-----: | :------------------------ | :--------------------------------------- | :------------------------------------------------ |
|  [01]   | Docker Engine API         | `moby/moby/client` 0.6.3, first party    | `bollard` 0.21.1, one owner, API 1.52             |
|  [02]   | Image build from code     | BuildKit `client/llb` 0.35.0             | `bollard-llb` 0.1.0 of 2026-10-12, amd64 proven   |
|  [03]   | Image assembly by layers  | `go-containerregistry` 0.22.1            | `ocidir` 0.8.0 with `oci-client` 0.18.0           |
|  [04]   | Kubernetes                | `client-go` 0.37.2                       | `kube` 5.1.0, CNCF Sandbox                        |
|  [05]   | SSH and SFTP              | `x/crypto/ssh` 0.59.0, `pkg/sftp`        | `russh` 0.65.1, `russh-sftp` 3.0.1                |
|  [06]   | Tailnet inside a binary   | `tsnet`, mature                          | `tailscale` 0.7.1, an experimental preview        |
|  [07]   | Hosting a provider plugin | `go-plugin` 1.8.0                        | None maintained                                   |
|  [08]   | Writing a provider        | `terraform-plugin-framework` 1.19.0      | `tf-provider` 0.2.2, last updated 2024            |
|  [09]   | systemd and launchd       | `go-systemd` 22.7.0, `kardianos/service` | `zbus_systemd`, `service-manager` 0.11.0, `plist` |
|  [10]   | Lima and Colima           | Lima is a Go module                      | None, both run as programs                        |
|  [11]   | ACME                      | `lego` 5.6.0                             | `instant-acme` 0.8.5                              |
|  [12]   | PostgreSQL structure diff | `pg-schema-diff` 1.0.9, MIT              | None found, `pg_query` parses alone               |

- Rows [07] and [08] matter only to an engine that hosts providers or is itself a provider, and driving `tofu` as a program needs neither
- Rows [10] and [12] are programs of their own (`colima`, `pg-schema-diff`) that any engine starts as a subprocess
- Atlas's open edition lacks views, functions, triggers, and extensions — <https://atlasgo.io/community-edition>
- Colima 0.10.3 installs as a release binary and starts in foreground through `colima start --foreground` — <https://github.com/abiosoft/colima/blob/main/docs/INSTALL.md>
- Apple's `container` 1.7.1 exposes no Docker Engine API, so a Docker client cannot use it — <https://github.com/apple/container/blob/main/docs/technical-overview.md>
- Docker Engine is 29.9.3 with API 1.56, and has no built-in expiry beyond removal on exit — <https://docs.docker.com/engine/release-notes/29/>
- Sources of each row: <https://github.com/fussybeaver/bollard>, <https://github.com/kube-rs/kube>, <https://github.com/warp-tech/russh>, <https://github.com/tailscale/tailscale-rs>, <https://github.com/chipsenkbeil/service-manager-rs>, <https://github.com/stripe/pg-schema-diff>
