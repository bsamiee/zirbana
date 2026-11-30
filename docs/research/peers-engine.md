# [PEERS_ENGINE]

Every peer of the engine's own shape as of 2026-11-29, in five categories: declaring in code across languages; plan, apply, state, locks, and drift; vendor resources; app model and orchestration; and the agent and operator surface. Zirbana integrates no peer as a plug-in or wrapper: it mines each peer's source for how the peer does the job (its data model, state model, planning algorithm, key decisions, failure modes) and rebuilds a better approach in Rust that takes the best of each. A peer is substrate only where it is a runtime Zirbana runs as that runtime itself (Docker Engine, PostgreSQL, a vendor's API, a Terraform provider binary), where rebuilding it would be absurd.

Releases, licenses, activity, and source layouts were read on 2026-11-29 from each repository through `gh api repos/<owner>/<repo>`, `gh release list -R <owner>/<repo> -L 3`, and `gh api repos/<owner>/<repo>/git/trees/HEAD?recursive=1`, and from npm and crates.io where a project releases there. Facts beyond a repository's metadata come from the dated pages of section 07. A mechanism line states what a peer's documents and source layout show; the deep-mining pass confirms each in the paths its row names. Activity is maintained (a release or push within 6 months), maintenance (pushes without a feature release for a year), archived (GitHub's archive flag), or dead (company or project ended).

## [01]-[DECLARING]

### [01.1]-[INVENTORY]

| [INDEX] | [PEER]                       | [FORM]                                   | [LICENSE]  |
| :-----: | :--------------------------- | :--------------------------------------- | :--------- |
|  [01]   | Aspire                       | .NET host, CLI, generated guest SDKs     | MIT        |
|  [02]   | Pulumi                       | Go engine, SDK per language, gRPC        | Apache-2.0 |
|  [03]   | Dagger                       | Go engine, GraphQL API, generated SDKs   | Apache-2.0 |
|  [04]   | Alchemy                      | TypeScript library on Effect             | Apache-2.0 |
|  [05]   | Alchemy v1 (`alchemy-async`) | TypeScript library, async/await          | Apache-2.0 |
|  [06]   | SST                          | TypeScript components over Pulumi        | MIT        |
|  [07]   | AWS CDK                      | TypeScript library, jsii to 5 languages  | Apache-2.0 |
|  [08]   | `jsii`                       | Type system and per-language packager    | Apache-2.0 |
|  [09]   | CDK for Terraform (cdktf)    | `jsii` constructs synthesizing TF JSON   | MPL-2.0    |
|  [10]   | CDK Terrain                  | Community fork of cdktf                  | MPL-2.0    |
|  [11]   | `cdk8s`                      | `jsii` constructs synthesizing manifests | Apache-2.0 |
|  [12]   | Encore                       | Go parser and Rust runtime, Go and TS    | MPL-2.0    |
|  [13]   | Nitric                       | Go CLI, SDK per language, TF generation  | Apache-2.0 |
|  [14]   | Wing (winglang)              | Compiled language over TF and AWS        | MIT, other |
|  [15]   | Shuttle                      | Rust macros deriving infrastructure      | Apache-2.0 |
|  [16]   | Klotho                       | Annotations to IaC                       | Apache-2.0 |
|  [17]   | Wasp                         | DSL for a full-stack app                 | MIT        |
|  [18]   | Radius (Bicep)               | Go control plane on Kubernetes           | Apache-2.0 |
|  [19]   | Score                        | YAML spec, implementations per platform  | Apache-2.0 |
|  [20]   | Bicep                        | Azure DSL compiled to ARM JSON           | MIT        |
|  [21]   | Pulumi YAML                  | YAML language host of Pulumi             | Apache-2.0 |
|  [22]   | KCL                          | Rust-cored configuration language        | Apache-2.0 |
|  [23]   | Pkl                          | JVM and native configuration language    | Apache-2.0 |
|  [24]   | CUE                          | Go configuration language                | Apache-2.0 |
|  [25]   | Nickel                       | Rust configuration language              | MIT        |
|  [26]   | Jsonnet                      | C++ and Go templating language           | Apache-2.0 |
|  [27]   | Dhall                        | Haskell configuration language           | BSD-3      |
|  [28]   | Ballerina                    | Language with cloud code generation      | Apache-2.0 |
|  [29]   | Smithy                       | IDL with per-language code generators    | Apache-2.0 |
|  [30]   | TypeSpec                     | IDL compiled to OpenAPI and clients      | MIT        |
|  [31]   | `quicktype`                  | JSON Schema to types in 20+ languages    | Apache-2.0 |
|  [32]   | `typeshare`                  | Rust types to TS, Swift, Kotlin, Go      | Apache-2.0 |
|  [33]   | UniFFI                       | Rust interface to foreign bindings       | MPL-2.0    |
|  [34]   | `specta`                     | Rust types to TypeScript and others      | MIT        |
|  [35]   | `ts-rs`                      | Rust types to TypeScript                 | MIT        |
|  [36]   | `typify`                     | JSON Schema to Rust types                | Apache-2.0 |
|  [37]   | `progenitor`                 | OpenAPI to a Rust client                 | MPL-2.0    |
|  [38]   | Garden                       | YAML action graph, TS core               | MPL-2.0    |
|  [39]   | Kusion                       | KCL app model to resources               | Apache-2.0 |

Release and activity of each peer:

| [INDEX] | [PEER]                       | [LATEST_RELEASE]                     | [ACTIVITY]                |
| :-----: | :--------------------------- | :----------------------------------- | :------------------------ |
|  [01]   | Aspire                       | `v17.0.0`, 2026-11-18                | Maintained                |
|  [02]   | Pulumi                       | `v3.278.0`, 2026-11-25               | Maintained                |
|  [03]   | Dagger                       | `v0.21.12` (each SDK), 2026-11-17    | Maintained                |
|  [04]   | Alchemy                      | `v2.0.0-beta.87`, 2026-11-12         | Maintained, v1 split off  |
|  [05]   | Alchemy v1 (`alchemy-async`) | `v0.94.0`, 2026-08-01                | Maintenance               |
|  [06]   | SST                          | `v4.17.2`, 2026-10-08                | Maintained                |
|  [07]   | AWS CDK                      | `v2.278.0`, 2026-11-20               | Maintained                |
|  [08]   | `jsii`                       | `v1.143.0`, 2026-11-16               | Maintained                |
|  [09]   | CDK for Terraform (cdktf)    | `v0.21.0`, 2025-06-04                | Archived 2025-12-10       |
|  [10]   | CDK Terrain                  | `v0.25.1`, 2026-11-19                | Maintained                |
|  [11]   | `cdk8s`                      | `cdk8s-core` `v2.70.129`, 2026-11-25 | Maintained                |
|  [12]   | Encore                       | `v1.58.10`, 2026-11-23               | Maintained                |
|  [13]   | Nitric                       | `v1.28.4`, 2026-10-17                | Maintained                |
|  [14]   | Wing (winglang)              | `v0.85.49`, 2025-02-03               | Dead: company closed 2025 |
|  [15]   | Shuttle                      | `v0.57.3`, 2025-09-30                | Archived                  |
|  [16]   | Klotho                       | `v0.7.2`, 2024-08-21                 | Dead                      |
|  [17]   | Wasp                         | `v0.26.1`, 2026-10-23; `0.27` rc     | Maintained                |
|  [18]   | Radius (Bicep)               | `v0.62.0`, 2026-10-27                | Maintained                |
|  [19]   | Score                        | Spec `0.4.1`, 2026-05-25             | Maintained                |
|  [20]   | Bicep                        | `v0.49.2`, 2026-11-06                | Maintained                |
|  [21]   | Pulumi YAML                  | `v1.39.2`, 2026-11-18                | Maintained                |
|  [22]   | KCL                          | `v0.13.3`, 2026-11-17                | Maintained                |
|  [23]   | Pkl                          | `0.33.1`, 2026-11-18                 | Maintained                |
|  [24]   | CUE                          | `v0.18.0`, 2026-11-24                | Maintained                |
|  [25]   | Nickel                       | `1.18.0`, 2026-09-19                 | Maintained                |
|  [26]   | Jsonnet                      | `v0.22.0`, 2026-03-24                | Maintained                |
|  [27]   | Dhall                        | `1.42.2`, 2025-01-19                 | Maintenance               |
|  [28]   | Ballerina                    | `2201.14.2`, 2026-11-11              | Maintained                |
|  [29]   | Smithy                       | `1.75.1`, 2026-11-25                 | Maintained                |
|  [30]   | TypeSpec                     | `1.18.0`, 2026-11-11                 | Maintained                |
|  [31]   | `quicktype`                  | `v26.0.0`, 2026-07-20                | Maintained                |
|  [32]   | `typeshare`                  | `v1.13.4`, 2025-12-11                | Maintained                |
|  [33]   | UniFFI                       | Crate `0.33.0`, 2026-11-25           | Maintained                |
|  [34]   | `specta`                     | `v2.0.0-rc.28`, 2026-11-05           | Maintained                |
|  [35]   | `ts-rs`                      | `v12.0.0`, 2026-01-31                | Maintained                |
|  [36]   | `typify`                     | Crate `0.10.2`, 2026-11-25           | Maintained                |
|  [37]   | `progenitor`                 | Crate `0.17.0`, 2026-11-19           | Maintained                |
|  [38]   | Garden                       | `0.13.65`, 2026-08-24                | Maintenance               |
|  [39]   | Kusion                       | `v0.15.0`, 2025-06-30                | Maintenance               |

- Aspire's TypeScript AppHost went GA in 13.4 (2026-06-01), and Go AppHosts are a preview of 17.0
- Aspire's `src` holds code generators for Go, Java, Python, Rust, and TypeScript beside a `RemoteHost`; whether Java, Python, and Rust AppHosts ship is unresolved
- HashiCorp archived cdktf on 2025-12-10 with "migrate to HCL" as its advice, and `@cdktf/provider-*` packages stopped
- Wing Cloud closed in 2025, its 12 remaining employees dismissed and Winglang left open source, with no release since 2025-02-03
- SST has been at v4 since 2026-02-24, still on Pulumi's engine and the Pulumi and Terraform provider ecosystem

### [01.2]-[MINING]

| [INDEX] | [PEER]                              | [SUBSTRATE] |
| :-----: | :---------------------------------- | :---------: |
|  [01]   | Aspire                              |     No      |
|  [02]   | Pulumi                              |     No      |
|  [03]   | Dagger                              |     No      |
|  [04]   | Alchemy v2                          |     No      |
|  [05]   | SST                                 |     No      |
|  [06]   | AWS CDK, jsii                       |     No      |
|  [07]   | `cdktf`, Terrain                    |     No      |
|  [08]   | Encore                              |     No      |
|  [09]   | Nitric                              |     No      |
|  [10]   | Shuttle                             |     No      |
|  [11]   | Radius, Bicep                       |     No      |
|  [12]   | Score                               |     No      |
|  [13]   | KCL, Pkl, CUE, Nickel               |     No      |
|  [14]   | Smithy, TypeSpec                    |     No      |
|  [15]   | UniFFI                              |     No      |
|  [16]   | `typeshare`, `specta`, `ts-rs`      |     No      |
|  [17]   | `typify`, `progenitor`, `quicktype` |     No      |
|  [18]   | Wasp, Ballerina, Wing               |     No      |
|  [19]   | Garden, Kusion                      |     No      |

Mechanism and worth mining of each peer:
- Aspire:
  - Mechanism: Guest process (Node, Go) calls a .NET host over JSON-RPC; host's C# surface marked by attributes
  - Worth mining: ATS capability scanner deriving every language's surface from `[AspireExport]` on C#: `src/Aspire.TypeSystem`, `src/Aspire.Hosting.RemoteHost/AtsCapabilityScanner.cs`, `src/Aspire.Hosting.CodeGeneration.*`
- Pulumi:
  - Mechanism: Program per language registers resources with the engine over gRPC; schema JSON generates SDKs
  - Worth mining: Package schema and per-language overlays: `pkg/codegen/schema`, `pkg/codegen/{nodejs,python,go}`; resource monitor protocol `proto/pulumi`
- Dagger:
  - Mechanism: Engine serves GraphQL; generator introspects schema into each SDK; modules accept other modules' values
  - Worth mining: Introspection-to-SDK generator `cmd/codegen/introspection`, `cmd/codegen/generator/{go,typescript}`; typed call graph `dagql`, `core/schema`
- Alchemy v2:
  - Mechanism: Stack is an Effect program; resources are typed values with lifecycle; bindings join app and resource
  - Worth mining: Resource, binding, and phase model: `packages/alchemy/src/{Resource,Binding,Plan,Phase,Ref,Output}.ts`
- SST:
  - Mechanism: `sst.config.ts` components over Pulumi; links inject resource values into app code
  - Worth mining: Linking app code to resources by name: `pkg/project`, `pkg/runtime/{node,python,golang,rust}`, `platform/src/components`
- AWS CDK, jsii:
  - Mechanism: TypeScript library with a type assembly that packagers turn into Python, Java, C#, Go
  - Worth mining: Assembly format and packagers: `packages/@jsii/spec`, `packages/jsii-pacmak`, `packages/jsii-reflect`
- `cdktf`, Terrain:
  - Mechanism: Constructs synthesize Terraform JSON, one stack per file, driving `terraform`
  - Worth mining: Synthesis of TF JSON from a tree and cross-stack references: `open-constructs/cdk-terrain` `packages/cdktn/lib`; failure: Node under every language
- Encore:
  - Mechanism: Parser reads app code, derives infrastructure from declared objects, no separate file
  - Worth mining: Static extraction of resources from code: `v2/parser/infra`, `v2/parser/resource`, `v2/codegen/infragen`; runtime config `runtimes/core`
- Nitric:
  - Mechanism: SDK calls declare resources at run time; CLI collects them and emits Terraform or Pulumi per cloud
  - Worth mining: Resource spec collected from a run and handed to a deployment provider: `core`, `cloud` of `nitrictech/nitric`
- Shuttle:
  - Mechanism: Rust attribute macros on `main` request resources from a platform
  - Worth mining: Proc-macro resource requests in Rust: `codegen`, `resources` of `shuttle-hq/shuttle`; failure: hosted platform alone
- Radius, Bicep:
  - Mechanism: Bicep app file names resource types; environment's recipes make them
  - Worth mining: Bicep's typed extensibility for resource types: `Azure/bicep` `src/Bicep.Core/TypeSystem`
- Score:
  - Mechanism: Workload YAML states needs; each implementation provisions them
  - Worth mining: Workload/infra split of the spec: `score-spec/spec` `score-v1b1.json`
- KCL, Pkl, CUE, Nickel:
  - Mechanism: Typed configuration languages with schemas, validation, and export to JSON
  - Worth mining: Pkl's per-language codegen (`pkl-codegen-java`, `pkl-codegen-kotlin`, `pkl-go`, `pkl-swift`); CUE's unification and closed structs; Nickel contracts
- Smithy, TypeSpec:
  - Mechanism: IDL as one source, a generator plugin per language
  - Worth mining: Generator plugin model and traits: `smithy-lang/smithy-rs` `codegen-core`; `microsoft/typespec` `packages/compiler`
- UniFFI:
  - Mechanism: Proc macros record metadata; a pipeline lowers it into each language's binding
  - Worth mining: Metadata pipeline from Rust items: `uniffi_meta`, `uniffi_pipeline`, `uniffi_bindgen`
- `typeshare`, `specta`, `ts-rs`:
  - Mechanism: Annotate Rust types, emit foreign type declarations
  - Worth mining: Per-language writers over one parsed model: `1Password/typeshare` `core/src`; `specta-rs/specta`
- `typify`, `progenitor`, `quicktype`:
  - Mechanism: JSON Schema or OpenAPI to types and clients
  - Worth mining: Schema-to-type lowering and name conflict rules: `oxidecomputer/typify` `typify-impl`
- Wasp, Ballerina, Wing:
  - Mechanism: A language of its own whose compiler emits app and infrastructure
  - Worth mining: Failure mode alone: a second language every consumer learns, and Wing's end
- Garden, Kusion:
  - Mechanism: YAML or KCL action graph over modules and environments
  - Worth mining: Kusion's app model to resource spec: `KusionStack/kusion` `pkg/engine`, `pkg/generators`; Garden's action graph

### [01.3]-[CLOSING]

Best ideas to take:
- Aspire: one type system on the host, its language surface derived from attributes on host types
  - Docs carried through, as `schemars` `extend` roles derive the description
- Dagger: introspection of one schema as the generator's only input, and values of one module accepted by another's field with no glue
- Pulumi: per-language overlays inside one schema where a language needs a hand-written piece, and first user frame as a resource's source position
- UniFFI: metadata recorded at compile time and lowered through a pipeline of passes, each testable, before any language writer runs
- Encore: infrastructure read statically from declarations in app code, never from a run
- Pkl and CUE: closed records, unification, and validation refusing at a field path, with codegen per language from the same schema
- Alchemy and SST: one binding joining a resource to app code with types checked at edit time

What every peer gets wrong or lacks:
- Aspire and Pulumi hold a live process with handles and callbacks between the program and the engine
  - Declaration is then no data a document holds and no fixture compares
- CDK, jsii, and cdktf put Node under every language, and cdktf's end shows that layer's cost
- Alchemy, SST, Encore's TypeScript side, and Wing serve one language or their own
- Configuration languages (KCL, Pkl, CUE, Nickel, Jsonnet, Dhall) make a consumer learn a second language and type nothing in the consumer's compiler
- No peer prints a plain document beside a map from each record to the source line that wrote it, which Zirbana's `written.json` holds

Source paths a deep-mining pass reads:
- `microsoft/aspire`: `src/Aspire.TypeSystem`, `src/Aspire.Hosting.RemoteHost`, `src/Aspire.Hosting.CodeGeneration.TypeScript`, `src/Aspire.Hosting.CodeGeneration.Go`, `src/Aspire.Hosting.CodeGeneration.Python`, `src/Aspire.Hosting.CodeGeneration.Rust`
- `dagger/dagger`: `cmd/codegen/introspection`, `cmd/codegen/generator`, `dagql`, `core/schema`, `sdk/rust`
- `pulumi/pulumi`: `pkg/codegen/schema`, `pkg/codegen/nodejs`, `pkg/codegen/python`, `sdk/nodejs/runtime`
- `mozilla/uniffi-rs`: `uniffi_meta`, `uniffi_pipeline`, `uniffi_bindgen`
- `encoredev/encore`: `v2/parser/infra`, `v2/parser/resource`, `v2/codegen/infragen`
- `apple/pkl`: `pkl-codegen-java`, `pkl-codegen-kotlin`; `cue-lang/cue`: `cue`, `encoding/jsonschema`

Built code and phases this reshapes:
- `crates/codegen/src/description.rs` and `description/read.rs` (the description reader), `typescript/builders.rs`, `python/builders.rs`, `csharp.rs`, `rust.rs`
- Phase [10] Breadth: C# and Rust declaring, where Aspire's Go and Rust generators and UniFFI's pipeline are the nearest precedent
- ARCHITECTURE section 01's form table: Aspire now runs TypeScript and Go guests over its live protocol
  - Fact strengthens row [02]'s refusal reason rather than changing it

## [02]-[PLAN_STATE_DRIFT]

### [02.1]-[INVENTORY]

| [INDEX] | [PEER]                                                    | [FORM]                                | [LICENSE]                 |
| :-----: | :-------------------------------------------------------- | :------------------------------------ | :------------------------ |
|  [01]   | OpenTofu                                                  | Go binary                             | MPL-2.0                   |
|  [02]   | Terraform                                                 | Go binary                             | GitHub reports no SPDX id |
|  [03]   | Pulumi engine                                             | Go library inside `pulumi`            | Apache-2.0                |
|  [04]   | Alchemy core                                              | TypeScript library                    | Apache-2.0                |
|  [05]   | Crossplane                                                | Kubernetes controllers                | Apache-2.0                |
|  [06]   | `kro`                                                     | Kubernetes resource graph controller  | Apache-2.0                |
|  [07]   | System Initiative                                         | Rust services over a change-set graph | Apache-2.0                |
|  [08]   | Swamp                                                     | TypeScript CLI for agents             | GitHub reports no SPDX id |
|  [09]   | Terranix                                                  | Nix to Terraform JSON                 | GPL-3.0                   |
|  [10]   | Terragrunt                                                | Go wrapper over `tofu`/`terraform`    | MIT                       |
|  [11]   | Terramate                                                 | Go stack orchestrator                 | MPL-2.0                   |
|  [12]   | Atmos                                                     | Go stack configuration tool           | Apache-2.0                |
|  [13]   | Atlantis                                                  | Go PR runner                          | Apache-2.0                |
|  [14]   | Digger                                                    | Go PR runner in CI                    | MIT                       |
|  [15]   | `tofu-controller`                                         | Flux controller running `tofu`        | Apache-2.0                |
|  [16]   | Burrito                                                   | Kubernetes operator running TF        | Apache-2.0                |
|  [17]   | `driftctl`                                                | Go drift scanner                      | Apache-2.0                |
|  [18]   | `terraform-exec`, `terraform-json`                        | Go libraries driving `terraform`      | MPL-2.0                   |
|  [19]   | `hcl-rs`                                                  | Rust HCL parser and writer            | Apache-2.0                |
|  [20]   | Spacelift, env0, Scalr, HCP Terraform, Pulumi Deployments | Hosted runners                        | Proprietary               |

Release and activity of each peer:

| [INDEX] | [PEER]                                                    | [LATEST_RELEASE]                             | [ACTIVITY]                  |
| :-----: | :-------------------------------------------------------- | :------------------------------------------- | :-------------------------- |
|  [01]   | OpenTofu                                                  | `v1.13.10`, 2026-11-23                       | Maintained                  |
|  [02]   | Terraform                                                 | `v1.17.2`, 2026-11-11                        | Maintained                  |
|  [03]   | Pulumi engine                                             | `v3.278.0`, 2026-11-25                       | Maintained                  |
|  [04]   | Alchemy core                                              | `v2.0.0-beta.87`, 2026-11-12                 | Maintained                  |
|  [05]   | Crossplane                                                | `v2.4.4`, 2026-11-24                         | Maintained                  |
|  [06]   | `kro`                                                     | `v0.10.0`, 2026-11-10                        | Maintained                  |
|  [07]   | System Initiative                                         | No release since 2024-04-03                  | Archived; product shut down |
|  [08]   | Swamp                                                     | `v20261130.020647.0`, 2026-11-30             | Maintained                  |
|  [09]   | Terranix                                                  | `2.9.0`, 2026-05-28                          | Maintained                  |
|  [10]   | Terragrunt                                                | `v1.2.3`, 2026-11-25                         | Maintained                  |
|  [11]   | Terramate                                                 | `v0.17.4`, 2026-11-09                        | Maintained                  |
|  [12]   | Atmos                                                     | `v1.235` nightly, 2026-11-30                 | Maintained                  |
|  [13]   | Atlantis                                                  | `v0.50.0`, 2026-11-21                        | Maintained                  |
|  [14]   | Digger                                                    | `v0.6.155`, 2026-10-30                       | Maintained                  |
|  [15]   | `tofu-controller`                                         | `v0.17.0`, 2026-11-16                        | Maintained                  |
|  [16]   | Burrito                                                   | `v0.15.0`, 2026-10-23                        | Maintained                  |
|  [17]   | `driftctl`                                                | `v0.40.0`, 2023-12-01                        | Dead                        |
|  [18]   | `terraform-exec`, `terraform-json`                        | `v0.26.0`, 2026-10-30; `v0.29.0`, 2026-10-06 | Maintained                  |
|  [19]   | `hcl-rs`                                                  | `0.20.0`, 2026-10-29                         | Maintained                  |
|  [20]   | Spacelift, env0, Scalr, HCP Terraform, Pulumi Deployments | Hosted                                       | Context alone               |

- OpenTofu 1.10 added native S3 locking and external key providers
- OpenTofu 1.11 (2025-12-09) added ephemeral resources and write-only attributes kept out of state and plan files
- OpenTofu 1.13 (2026-09-29) added functions hinting unknowns at plan, symbol libraries, and plan files holding the provider schemas that render them
- Terraform 1.14 (2025-11-19) added list resources, `terraform query`, and actions, and 1.17 `plan -minimal-refresh`, refreshing only instances it plans to change
- Pulumi's snapshot journaling became the default in v3.225.0, replacing a full snapshot upload per step with journal entries
  - Journaling runs a median 60.2% faster on larger stacks
- System Initiative shut its product down, archived its Rust repository on 2026-02-06, and its team released Swamp, a CLI an agent drives

### [02.2]-[MINING]

| [INDEX] | [PEER]                       |         [SUBSTRATE]         |
| :-----: | :--------------------------- | :-------------------------: |
|  [01]   | OpenTofu                     | No: the core is an approach |
|  [02]   | Terraform                    |             No              |
|  [03]   | Pulumi engine                |             No              |
|  [04]   | Alchemy core                 |             No              |
|  [05]   | Crossplane                   |             No              |
|  [06]   | `kro`                        |             No              |
|  [07]   | System Initiative            |             No              |
|  [08]   | Terranix                     |             No              |
|  [09]   | Terragrunt, Terramate, Atmos |             No              |
|  [10]   | Atlantis, Digger             |             No              |
|  [11]   | `tofu-controller`, Burrito   |             No              |
|  [12]   | `driftctl`                   |             No              |

Mechanism and worth mining of each peer:
- OpenTofu:
  - Mechanism: Config to a DAG of nodes, walked with refresh, diff by provider `PlanResourceChange`, state JSON with lineage and serial
  - Worth mining: Graph builders and walk: `internal/tofu/graph_builder_plan.go`, `graph_builder_apply.go`, `context_plan.go`; plan and state models `internal/plans`, `internal/states`; S3 lock `internal/backend/remote-state/s3/client.go`; encryption `internal/encryption`
- Terraform:
  - Mechanism: Same lineage as OpenTofu; refresh-only plans report drift; `-minimal-refresh` narrows reads
  - Worth mining: `internal/terraform`, `internal/plans` of `hashicorp/terraform`, read only where it diverged (actions, list resources, minimal refresh)
- Pulumi engine:
  - Mechanism: Program's registrations stream into a step generator that diffs against the last snapshot
    - Steps run as a DAG; journal entries persist each step
  - Worth mining: `pkg/resource/deploy/step_generator.go`, `step_executor.go`, `deployment_executor.go`, `snapshot.go`, `import.go`, `state_migration*.go`; bucket backend `pkg/backend/diy/{lock,store,snapshot}.go`; checkpoint format `sdk/go/common/apitype`
- Alchemy core:
  - Mechanism: Each resource's state a JSON object at `{stack}/{stage}/{fqn}.json` in a local, Cloudflare, or S3 store; plan, diff, drift, adopt as Effect functions
  - Worth mining: `packages/alchemy/src/{Plan,Apply,Diff,Drift,Destroy,AdoptPolicy,RemovalPolicy,Rename,DeployRetry}.ts`; stores `packages/alchemy/src/State/{BucketState,LocalState,HttpStateStore,StateEncryption,Sync}.ts`
- Crossplane:
  - Mechanism: Controller reconciles each managed resource forever against its external object, named by an external-name annotation
  - Worth mining: Composite reconciler `internal/controller/apiextensions/composite/{reconciler,composition_functions,composed}.go`; usage protection `internal/controller/protection/usage`
- `kro`:
  - Mechanism: Resource graph definition compiled to a DAG of Kubernetes objects with CEL references
  - Worth mining: Static type check of references across a graph before apply: `kubernetes-sigs/kro` `pkg/graph`
- System Initiative:
  - Mechanism: Rust: workspace snapshot as a content-addressed graph, change sets rebased onto head by a rebaser service
  - Worth mining: Change-set graph and rebase in Rust: `lib/dal/src/workspace_snapshot`, `lib/dal/src/change_set`, `lib/rebaser-server`, `lib/si-layer-cache`
- Terranix:
  - Mechanism: Nix module system evaluated to Terraform JSON
  - Worth mining: Module merge semantics producing TF JSON, as the engine writes TF JSON today
- Terragrunt, Terramate, Atmos:
  - Mechanism: Stacks of root modules with dependencies, run in order, state per stack
  - Worth mining: Change detection over Git to choose stacks: Terramate's `stack`, `git` packages; Terragrunt's dependency outputs
- Atlantis, Digger:
  - Mechanism: Plan on pull request, comment, lock per directory, apply on comment or merge
  - Worth mining: PR lock and comment loop: `runatlantis/atlantis` `server/events`; Digger's lock in the cloud's own store
- `tofu-controller`, Burrito:
  - Mechanism: Kubernetes object per root module; controller plans on a schedule, drift as a status
  - Worth mining: Scheduled drift as status: `flux-iac/tofu-controller` `controllers`
- `driftctl`:
  - Mechanism: Enumerated cloud APIs against state to find unmanaged resources
  - Worth mining: Failure mode: per-vendor enumeration that rotted once maintainers left

### [02.3]-[STATE_AND_DRIFT]

How each peer stores state and finds drift:

| [INDEX] | [PEER]            | [STATE]                                                                   |
| :-----: | :---------------- | :------------------------------------------------------------------------ |
|  [01]   | OpenTofu          | One JSON per root module and workspace, lineage and serial, encryptable   |
|  [02]   | Terraform         | Same format                                                               |
|  [03]   | Pulumi            | Checkpoint per stack: resources by URN, provider references, outputs      |
|  [04]   | Alchemy           | JSON per resource per stage, in files, Cloudflare, or S3 (`AWS.state()`)  |
|  [05]   | Crossplane        | Kubernetes objects and their status, external name on each                |
|  [06]   | System Initiative | Content-addressed graph snapshots in a layer cache over PostgreSQL and S3 |
|  [07]   | Zirbana           | Store: OpenTofu state, credentials, history per unit, sealed by age       |

Lock of each peer:

| [INDEX] | [PEER]            | [LOCK]                                                |
| :-----: | :---------------- | :---------------------------------------------------- |
|  [01]   | OpenTofu          | Backend's own: S3 conditional lockfile since 1.10     |
|  [02]   | Terraform         | Same, S3 lockfile since 1.10                          |
|  [03]   | Pulumi            | Cloud service, or a lock object in a `diy` bucket     |
|  [04]   | Alchemy           | Unresolved: read `State/Sync.ts`                      |
|  [05]   | Crossplane        | Kubernetes resource versions                          |
|  [06]   | System Initiative | Rebaser serializes change sets onto head              |
|  [07]   | Zirbana           | `If-None-Match` per unit, `account` held across units |

Drift of each peer:

| [INDEX] | [PEER]            | [DRIFT]                                                         |
| :-----: | :---------------- | :-------------------------------------------------------------- |
|  [01]   | OpenTofu          | Refresh before plan, or a refresh-only plan                     |
|  [02]   | Terraform         | Same, and `-minimal-refresh` since 1.17                         |
|  [03]   | Pulumi            | `refresh`, `preview --refresh`, scheduled in Pulumi Deployments |
|  [04]   | Alchemy           | `Drift.ts`, read per resource                                   |
|  [05]   | Crossplane        | Continuous: every reconcile compares                            |
|  [06]   | System Initiative | Refresh actions per component                                   |
|  [07]   | Zirbana           | Live reads of labels, files, units, and shares, and tofu state  |

### [02.4]-[CLOSING]

Best ideas to take:
- Pulumi: journal entries in place of a whole snapshot per step, so parallel steps never overwrite a newer snapshot with an older one
- Pulumi: step generator over a stream of registrations, so planning begins before the whole model is known, and import as a step kind
- OpenTofu: state encryption with key providers, plan files that carry the schemas rendering them, and write-only attributes kept out of state
- OpenTofu and Terraform: native conditional-write locks on S3, which the store's `If-None-Match` locks already match
- Terraform 1.17: refresh only what the plan would change, so a plan of a large environment makes few vendor reads
- Alchemy: state per resource, so one resource's write touches no other's, with adopt and removal policies as values
- Crossplane: an external name kept on each resource, so a lost state record finds its object again
- System Initiative: change sets as branches of one graph rebased onto head, the one Rust precedent of a whole infrastructure model

What every peer gets wrong or lacks:
- Each keeps one record for everything it manages, so containers and processes a live system answers drift from a second copy
  - Zirbana reads those from their live systems
- None plans vendor resources, machine contents, containers, daemons, and shares in one plan with one ordering
- Locks are per state file, and no peer holds a lock across dependent units of one reconciliation, which `docs/DESIGN.md` section 22.4 needs
- Interrupted applies leave resources outside state in every peer, OpenTofu writing state at most every 20 s; none resumes an unfinished generation
- Drift is a separate run or a resident controller, never a scheduled plan that reports from what each driver reads

Source paths a deep-mining pass reads:
- `opentofu/opentofu`: `internal/tofu`, `internal/plans`, `internal/states`, `internal/states/statemgr`, `internal/states/remote`, `internal/backend/remote-state/s3`, `internal/encryption`, `internal/refactoring`, `internal/command/jsonplan`, `internal/command/jsonstate`
- `pulumi/pulumi`: `pkg/resource/deploy`, `pkg/engine`, `pkg/backend/diy`, `sdk/go/common/apitype`, `sdk/go/auto`
- `alchemy-run/alchemy`: `packages/alchemy/src/State`, `packages/alchemy/src/{Plan,Apply,Diff,Drift}.ts`
- `crossplane/crossplane`: `internal/controller/apiextensions/composite`
- `systeminit/si`: `lib/dal/src/workspace_snapshot`, `lib/dal/src/change_set`, `lib/rebaser-server`, `lib/si-layer-cache`

Built code and phases this reshapes:
- `crates/store/src/bucket.rs` (`Unit`, locks, sealing) and `record.rs`, which keep their form and gain a journal per unit
- Phase [07] slice [02] S5 Units and plan
- ARCHITECTURE section 02.4, where OpenTofu's core is an approach to rebuild in Rust over provider binaries (section 03)
- Phase [08] slices [05] D5 Operations (resume) and [10] D10 Maintenance (drift)

## [03]-[VENDOR_RESOURCES]

### [03.1]-[INVENTORY]

| [INDEX] | [PEER]                                                    | [FORM]                                    | [LICENSE]           |
| :-----: | :-------------------------------------------------------- | :---------------------------------------- | :------------------ |
|  [01]   | Terraform providers                                       | Go binaries over tfplugin5/6 gRPC         | Per provider        |
|  [02]   | OpenTofu registry                                         | Index of the same binaries, signed        | Apache-2.0          |
|  [03]   | Pulumi providers                                          | Go binaries over Pulumi's gRPC            | Per provider        |
|  [04]   | `pulumi-terraform-bridge`                                 | Go library wrapping a TF provider         | Apache-2.0          |
|  [05]   | Pulumi Any Terraform Provider                             | Parameterized provider                    | Apache-2.0          |
|  [06]   | Alchemy distilled                                         | Effect SDKs generated by one compiler     | Apache-2.0          |
|  [07]   | Alchemy providers                                         | TypeScript resources over distilled       | Apache-2.0          |
|  [08]   | Crossplane upjet                                          | Generator of Crossplane providers from TF | Apache-2.0          |
|  [09]   | AWS Cloud Control (`awscc`, `aws-native`)                 | One CRUD API over CloudFormation types    | MPL-2.0, Apache-2.0 |
|  [10]   | `terraform-provider-restapi`                              | Generic REST provider                     | Apache-2.0          |
|  [11]   | `aws-sdk-rust`, `google-cloud-rust`, `azure-sdk-for-rust` | Generated Rust SDKs                       | Apache-2.0, MIT     |
|  [12]   | `smithy-rs`, `progenitor`, `typify`                       | Rust client generators                    | Apache-2.0, MPL-2.0 |
|  [13]   | `tf-provider` (Rust)                                      | Rust server side of tfplugin6             | Apache-2.0          |

Release of each peer:

| [INDEX] | [PEER]                                                    | [LATEST_RELEASE]                              |
| :-----: | :-------------------------------------------------------- | :-------------------------------------------- |
|  [01]   | Terraform providers                                       | Per provider                                  |
|  [02]   | OpenTofu registry                                         | Index, no release                             |
|  [03]   | Pulumi providers                                          | Per provider                                  |
|  [04]   | `pulumi-terraform-bridge`                                 | `v3.143.0`, 2026-11-04                        |
|  [05]   | Pulumi Any Terraform Provider                             | `v1.5.1`, 2026-10-28                          |
|  [06]   | Alchemy distilled                                         | Pushed 2026-11-29                             |
|  [07]   | Alchemy providers                                         | `v2.0.0-beta.87`, 2026-11-12                  |
|  [08]   | Crossplane upjet                                          | `v2.5.1`, 2026-09-30                          |
|  [09]   | AWS Cloud Control (`awscc`, `aws-native`)                 | `v1.111.0`, 2026-11-23; `v1.86.0`, 2026-11-18 |
|  [10]   | `terraform-provider-restapi`                              | `v3.0.0`, 2026-02-27                          |
|  [11]   | `aws-sdk-rust`, `google-cloud-rust`, `azure-sdk-for-rust` | 2026-11-29, 2026-11-11, betas 2026-11-19      |
|  [12]   | `smithy-rs`, `progenitor`, `typify`                       | 2026-11-24; `0.17.0`; `0.10.2`                |
|  [13]   | `tf-provider` (Rust)                                      | `v0.2.2`, 2024-07-20                          |

Coverage of each peer:
- Terraform providers: 7,109 providers in the Terraform registry, 2026-08-23
- OpenTofu registry: Over 4,200 providers, 2026-08-16
- Pulumi providers: 355 packages: 43 native, 296 bridged, 8 components
- `pulumi-terraform-bridge`: Every bridged Pulumi provider
- Pulumi Any Terraform Provider: Any Terraform provider, SDK generated locally
- Alchemy distilled: 88 providers named 2026-10-24; 130 package folders read
- Alchemy providers: AWS (all services, 2026-07-22), Cloudflare (114 services), 44 package folders
- Crossplane upjet: Upbound's AWS, Azure, GCP providers
- AWS Cloud Control (`awscc`, `aws-native`): Every AWS type CloudFormation registers
- `terraform-provider-restapi`: Any JSON REST API
- `aws-sdk-rust`, `google-cloud-rust`, `azure-sdk-for-rust`: Each cloud's APIs from its own spec
- `smithy-rs`, `progenitor`, `typify`: Smithy and OpenAPI specs
- `tf-provider` (Rust): Writing a provider in Rust, not calling one

- No crate named `tfplugin6` or `terraform-rs` sits on crates.io (read 2026-11-29), so no maintained Rust client of the provider protocol exists
- `opentofu/opentofu` `internal/tfplugin6` holds the protocol's generated Go
- Alchemy's providers sit as folders of `packages` of `alchemy-run/alchemy`: `aws`, `cloudflare`, `digitalocean`, `docker`, `doppler`, `fly`, `gcp`, `github`, `hetzner`, `kubernetes`, `neon`, `planetscale`, `stripe`, `turso`, and others
- Distilled's `packages` holds one folder per vendor API, Hostinger, DigitalOcean, Tailscale, Coolify, and Dokploy among them
- Distilled v1 (2026-08-06) replaced one hand-written generator per vendor with one compiler over each vendor's own spec format
  - Each operation carries a JSON patch where the API disagrees with its spec

### [03.2]-[MINING]

| [INDEX] | [PEER]                      |                                  [SUBSTRATE]                                  |
| :-----: | :-------------------------- | :---------------------------------------------------------------------------: |
|  [01]   | Terraform provider binaries | Yes: the vendor's knowledge in a binary; rebuilding 4,000 providers is absurd |
|  [02]   | Pulumi bridge               |                                      No                                       |
|  [03]   | Pulumi native providers     |                                      No                                       |
|  [04]   | AWS Cloud Control           |                             Yes: AWS's API itself                             |
|  [05]   | Alchemy distilled           |                                      No                                       |
|  [06]   | Alchemy providers           |                                      No                                       |
|  [07]   | Crossplane upjet            |                                      No                                       |
|  [08]   | Rust SDK generators         |                                      No                                       |
|  [09]   | Vendor APIs                 |                            Yes: the vendor itself                             |

Mechanism and worth mining of each peer:
- Terraform provider binaries:
  - Mechanism: Each provider a plugin process: `GetProviderSchema`, `ValidateResourceConfig`, `PlanResourceChange`, `ApplyResourceChange`, `ReadResource`, `ImportResourceState`
  - Worth mining: Protocol `internal/tfplugin6` and client `internal/plugin6` of OpenTofu; `terraform-plugin-go` `tfprotov6`
- Pulumi bridge:
  - Mechanism: Wraps a TF provider's schema and CRUD as a Pulumi provider, mapping names and secrets
  - Worth mining: Schema mapping and diff shims: `pkg/tfbridge`, `pkg/tfshim`, `pkg/pf`, `dynamic` of `pulumi-terraform-bridge`
- Pulumi native providers:
  - Mechanism: Providers generated from a vendor's own spec (Cloud Control, ARM, Google discovery)
  - Worth mining: Spec-to-provider generation: `pulumi-aws-native` `provider/pkg`; how drift reads come from one generic read
- AWS Cloud Control:
  - Mechanism: One API (`CreateResource`, `GetResource`, `UpdateResource` by JSON Patch, `DeleteResource`) over every type
  - Worth mining: A uniform CRUD over typed schemas, the shape a vendor driver can take: `terraform-provider-awscc` `internal/generic`
- Alchemy distilled:
  - Mechanism: One compiler over OpenAPI, Smithy, and vendor SDKs to typed clients with every error typed
  - Worth mining: Spec patches and error unions: `alchemy-run/distilled` `packages/core`, `packages/<vendor>`
- Alchemy providers:
  - Mechanism: Resource lifecycle (create, read, update, delete, adopt) hand-written over distilled
  - Worth mining: Lifecycle per resource with adoption: `packages/digitalocean`, `packages/cloudflare`, `packages/hetzner` of `alchemy-run/alchemy`
- Crossplane upjet:
  - Mechanism: Generates controllers that run a TF provider's CRUD in process
  - Worth mining: Calling a TF provider's Go code in process: `crossplane/upjet` `pkg/controller`
- Rust SDK generators:
  - Mechanism: Smithy and OpenAPI to Rust clients
  - Worth mining: `smithy-rs` `codegen-client`; `progenitor` `progenitor-impl`
- Vendor APIs:
  - Mechanism: Each vendor's HTTP API
  - Worth mining: Each vendor's own spec

Routes, judged:
- Driving `tofu` as a program (ARCHITECTURE section 02.4 today) keeps OpenTofu's whole core, its state format, and its lock beside the store's own
- Speaking tfplugin6 to each provider binary from Rust keeps every provider as substrate and rebuilds the core
  - Rebuilt core: graph, plan, state per unit, locks, and encryption in the store, with no second record and no `tofu` program
- Generated Rust clients per vendor, Alchemy's route in TypeScript, rebuild each vendor's resource lifecycle by hand
  - Route suits the ten vendors Zirbana names and fails at a vendor outside them

### [03.3]-[CLOSING]

Best ideas to take:
- Terraform providers: the binaries as substrate, called over tfplugin6 for schema, validation, plan, apply, read, and import, each answer typed
- Alchemy distilled: one compiler over each vendor's own spec, and a patch per operation where reality disagrees with the spec
- Cloud Control: one uniform CRUD over typed schemas, where JSON Patch updates make a diff the vendor applies
- Pulumi bridge: secret marking and name mapping between a provider's schema and the consumer's words
- OpenTofu 1.11: write-only attributes, so a credential passed to a provider never enters state

What every peer gets wrong or lacks:
- Every provider exposes a vendor's raw fields, and no peer maps a product's own words (`server({ size, region })`) to them with the refusals of `docs/DESIGN.md` section 01.5
- First-boot fields (`user_data`, `ssh_keys`) replace a machine on any change in every provider, held off only by `ignore_changes` a writer remembers
- No peer offers a Rust client of the provider protocol, so the route of section 03.2 builds one from `internal/tfplugin6`'s protobuf

Source paths a deep-mining pass reads:
- `opentofu/opentofu`: `internal/tfplugin6`, `internal/plugin6`, `internal/providers`, `internal/getproviders` (registry protocol, signing, lock hashes)
- `hashicorp/terraform-plugin-go`: `tfprotov6`
- `pulumi/pulumi-terraform-bridge`: `pkg/tfbridge`, `pkg/tfshim`, `dynamic`
- `alchemy-run/distilled`: `packages/core`, `packages/digitalocean`, `packages/cloudflare`; `alchemy-run/alchemy`: `packages/digitalocean`, `packages/cloudflare`
- `hashicorp/terraform-provider-awscc`: `internal/generic`

Built code and phases this reshapes:
- `crates/providers` (`digitalocean.rs`, `cloudflare.rs`, `backblaze.rs`, `doppler.rs`, `tailscale.rs`), which keep typed option values and gain each provider's schema read through tfplugin6
- Planned `drivers` module `vendor/tofu.rs`, absent today, and ARCHITECTURE sections 02.2 row [04], 02.4, and 03 row [01]
- Phase [07] slice [01] S4 Capacity and trials [01] to [03] of `docs/PLAN.md` section 02.11, which try `tofu validate` and `tofu plan`

## [04]-[APP_MODEL]

### [04.1]-[INVENTORY]

| [INDEX] | [PEER]                               | [FORM]                                  | [LICENSE]                 |
| :-----: | :----------------------------------- | :-------------------------------------- | :------------------------ |
|  [01]   | Aspire                               | .NET host, DCP orchestrator, publishers | MIT                       |
|  [02]   | Encore                               | Framework, CLI daemon, runtime          | MPL-2.0                   |
|  [03]   | Nitric                               | Framework, CLI, providers               | Apache-2.0                |
|  [04]   | Radius                               | Control plane on Kubernetes             | Apache-2.0                |
|  [05]   | Score (`score-compose`, `score-k8s`) | CLIs generating Compose or manifests    | Apache-2.0                |
|  [06]   | Dapr                                 | Sidecar runtime with component APIs     | Apache-2.0                |
|  [07]   | KubeVela (OAM)                       | Kubernetes app delivery controller      | Apache-2.0                |
|  [08]   | Kratix                               | Kubernetes platform framework           | Apache-2.0                |
|  [09]   | Nomad                                | Go scheduler and agents, no Kubernetes  | GitHub reports no SPDX id |
|  [10]   | Docker Compose                       | Go CLI over the Compose spec            | Apache-2.0                |
|  [11]   | Kamal                                | Ruby CLI pushing over SSH               | MIT                       |
|  [12]   | Uncloud                              | Go daemon per machine, WireGuard mesh   | Apache-2.0                |
|  [13]   | Coolify                              | PHP panel over Docker                   | Apache-2.0                |
|  [14]   | Dokploy                              | TypeScript panel over Swarm             | GitHub reports no SPDX id |
|  [15]   | Dokku                                | Shell and Go plugins on one host or K3s | MIT                       |
|  [16]   | CapRover                             | Node panel over Swarm                   | GitHub reports no SPDX id |
|  [17]   | Kubero                               | Kubernetes PaaS                         | GPL-3.0                   |
|  [18]   | Defang                               | Compose to a cloud account              | MIT                       |
|  [19]   | Juju                                 | Go controller deploying charms          | GitHub reports "Other"    |
|  [20]   | Tilt, Skaffold, Garden               | Development loops over Kubernetes       | Apache-2.0, MPL-2.0       |
|  [21]   | `process-compose`                    | Go process orchestrator, no containers  | Apache-2.0                |
|  [22]   | Podman (Quadlet)                     | `systemd` units for containers          | Apache-2.0                |
|  [23]   | Korifi                               | Cloud Foundry on Kubernetes             | Apache-2.0                |
|  [24]   | Acorn                                | App runtime on Kubernetes               | Apache-2.0                |
|  [25]   | Humanitec, Massdriver, Porter        | Hosted platform orchestrators           | Proprietary               |

Release and activity of each peer:

| [INDEX] | [PEER]                               | [LATEST_RELEASE]                                        | [ACTIVITY]    |
| :-----: | :----------------------------------- | :------------------------------------------------------ | :------------ |
|  [01]   | Aspire                               | `v17.0.0`, 2026-11-18                                   | Maintained    |
|  [02]   | Encore                               | `v1.58.10`, 2026-11-23                                  | Maintained    |
|  [03]   | Nitric                               | `v1.28.4`, 2026-10-17                                   | Maintained    |
|  [04]   | Radius                               | `v0.62.0`, 2026-10-27                                   | Maintained    |
|  [05]   | Score (`score-compose`, `score-k8s`) | `0.50.0` and `0.23.0`, 2026-11-14                       | Maintained    |
|  [06]   | Dapr                                 | `v1.19.2`, 2026-11-19                                   | Maintained    |
|  [07]   | KubeVela (OAM)                       | `v1.11.2` and `v1.9.15`, 2026-11-21                     | Maintained    |
|  [08]   | Kratix                               | `latest`, 2026-11-27                                    | Maintained    |
|  [09]   | Nomad                                | `v2.1.1`, 2026-10-29                                    | Maintained    |
|  [10]   | Docker Compose                       | `v5.8.1`, 2026-11-27                                    | Maintained    |
|  [11]   | Kamal                                | `v2.12.0`, 2026-06-18                                   | Maintained    |
|  [12]   | Uncloud                              | `v0.22.0`, 2026-11-06                                   | Maintained    |
|  [13]   | Coolify                              | `v4.7.10`, 2026-11-28                                   | Maintained    |
|  [14]   | Dokploy                              | `v0.31.4`, 2026-11-17                                   | Maintained    |
|  [15]   | Dokku                                | `v0.38.34`, 2026-10-30                                  | Maintained    |
|  [16]   | CapRover                             | `v1.16.1`, 2026-11-18                                   | Maintained    |
|  [17]   | Kubero                               | `v3.1.1`, 2025-09-17                                    | Maintenance   |
|  [18]   | Defang                               | `v3.16.1`, 2026-11-20                                   | Maintained    |
|  [19]   | Juju                                 | `v4.0.16`, 2026-10-22                                   | Maintained    |
|  [20]   | Tilt, Skaffold, Garden               | `v0.37.9`, 2026-11-14; `v2.25.0`, 2026-09-16; `0.13.65` | Maintained    |
|  [21]   | `process-compose`                    | `v1.124.0`, 2026-10-26                                  | Maintained    |
|  [22]   | Podman (Quadlet)                     | `v6.2.1`, 2026-11-24                                    | Maintained    |
|  [23]   | Korifi                               | `v0.18.0`, 2026-03-05                                   | Archived      |
|  [24]   | Acorn                                | `v0.10.1`, 2024-02-05                                   | Archived      |
|  [25]   | Humanitec, Massdriver, Porter        | Hosted; no public repository found                      | Context alone |

- Aspire 13 made deployment a pipeline (`DistributedApplicationPipeline` of `PipelineStep` values with dependencies):
  - `aspire publish` writes a Compose file, Helm chart, or Bicep, `aspire deploy` applies, and `aspire do <step>` runs one step
- Aspire 13.3 added Kubernetes and AKS as targets
- Radius v0.62.0 made `Radius.Core` the default resource model, with recipes in Bicep or Terraform per environment, and still runs on Kubernetes
- Encore's self-hosted path builds an image by `encore build docker` and leaves the consumer to bring PostgreSQL, Redis, Pub/Sub, object storage, migrations, and cron

### [04.2]-[MINING]

| [INDEX] | [PEER]                     | [SUBSTRATE] |
| :-----: | :------------------------- | :---------: |
|  [01]   | Aspire                     |     No      |
|  [02]   | Encore                     |     No      |
|  [03]   | Nitric                     |     No      |
|  [04]   | Radius                     |     No      |
|  [05]   | Score                      |     No      |
|  [06]   | Dapr                       |     No      |
|  [07]   | KubeVela, Kratix           |     No      |
|  [08]   | Nomad                      |     No      |
|  [09]   | Docker Compose             |     No      |
|  [10]   | Kamal                      |     No      |
|  [11]   | Uncloud                    |     No      |
|  [12]   | Dokku                      |     No      |
|  [13]   | Coolify, Dokploy, CapRover |     No      |
|  [14]   | Juju                       |     No      |
|  [15]   | `process-compose`, Quadlet |     No      |
|  [16]   | Docker Engine, K3s         |     Yes     |

Mechanism and worth mining of each peer:
- Aspire:
  - Mechanism: Resources carry annotations; references become connection values; DCP runs them locally; pipeline steps deploy
  - Worth mining: Annotations and reference expressions `src/Aspire.Hosting/ApplicationModel`; step graph `src/Aspire.Hosting/Pipelines`; local run `src/Aspire.Hosting/Dcp`; publishers `src/Aspire.Hosting.Docker`, `src/Aspire.Hosting.Kubernetes`
- Encore:
  - Mechanism: Infrastructure derived from app code; daemon runs local PostgreSQL, Redis, and Pub/Sub per app
  - Worth mining: Local parts per app and namespace: `cli/daemon/{sqldb,redis,pubsub,namespace,run}`; runtime reading infra config `runtimes/core`
- Nitric:
  - Mechanism: Resources declared at run time; providers per cloud deploy them
  - Worth mining: Per-cloud provider plug-ins of one resource spec: `cloud` of `nitrictech/nitric`
- Radius:
  - Mechanism: App names a resource type; environment's recipe makes it; recipe engine drives Bicep or Terraform
  - Worth mining: Recipe engine and parameter order: `pkg/recipes/engine`, `pkg/recipes/driver`, `pkg/recipes/terraform`, `pkg/recipes/paramresolver`
- Score:
  - Mechanism: Workload states needs; provisioners (template, command, env) per type fill outputs
  - Worth mining: Provisioner model: `internal/provisioners/{templateprov,cmdprov,envprov,loader}` of `score-compose`
- Dapr:
  - Mechanism: Sidecar beside each app exposes state, pub/sub, and bindings over HTTP and gRPC; components pick backends
  - Worth mining: Component model swapping a backend under one API: `pkg/components`, `pkg/runtime` of `dapr/dapr`; failure: a sidecar per app
- KubeVela, Kratix:
  - Mechanism: Component and trait definitions rendered by CUE into Kubernetes objects
  - Worth mining: Traits as values attached to a component: KubeVela `pkg/appfile`
- Nomad:
  - Mechanism: Scheduler places task groups on nodes by bin packing and constraints, no Kubernetes
  - Worth mining: Placement: `scheduler` of `hashicorp/nomad` (feasibility, ranking, preemption)
- Docker Compose:
  - Mechanism: Project of services; labels and a config hash decide recreate
  - Worth mining: Config hash deciding recreate: `internal/confighash/hash.go` and `pkg/compose` of `docker/compose`, the model Zirbana's labels take
- Kamal:
  - Mechanism: Push over SSH, image per release, kamal-proxy switches traffic
  - Worth mining: Release switch and rollback: `lib/kamal/commands`, `lib/kamal/commander`; `basecamp/kamal-proxy`
- Uncloud:
  - Mechanism: Daemon per machine, cluster state in a CRDT store (Corrosion), Caddy per machine
  - Worth mining: Control-plane-free shared state: `internal/corrosion`, `internal/machine`, `internal/machine/caddyconfig`
- Dokku:
  - Mechanism: One app model on one host and on K3s through schedulers
  - Worth mining: Scheduler plug-ins over one app model: `plugins/scheduler-docker-local`, `plugins/scheduler-k3s` of `dokku/dokku`
- Coolify, Dokploy, CapRover:
  - Mechanism: Panels over Docker or Swarm
  - Worth mining: Failure mode: state in a panel's database, no drift
- Juju:
  - Mechanism: Model of applications and relations; charms carry operations
  - Worth mining: Relations as typed joins between applications: `domain`, `core/relation` of `juju/juju`
- `process-compose`, Quadlet:
  - Mechanism: Processes or containers kept by one supervisor's files
  - Worth mining: Quadlet's container-to-unit generation: `pkg/systemd/quadlet` of Podman, beside Zirbana's `supervisor`
- Docker Engine, K3s:
  - Mechanism: Container runtime and cluster
  - Worth mining: Their APIs

### [04.3]-[CLOSING]

Best ideas to take:
- Aspire: annotations on one resource value as the open extension point
  - Reference expressions resolved at apply into connection values
  - Deployment as a graph of named steps one command can run alone
- Radius and Score: a request apart from the recipe or provisioner that makes it per environment, with environment values overriding pack values
- Encore: local parts per app and namespace from the same declarations production reads
- Nomad: placement as feasibility then ranking, the algorithm phase [R] slice [02] owes
- Uncloud: shared state across machines with no control plane, through a CRDT store each machine holds
- Kamal and Compose: config hash and labels decide recreate, and a proxy switches a release with no failed request
- Dokku: one app model with a scheduler per target, the nearest precedent for `scheduling`

What every peer gets wrong or lacks:
- None holds a self-hosted and a hosted form per member with the move between them derived; Radius, KubeVela, Kratix, and Crossplane need Kubernetes
- Aspire and Encore declare no rented machine, repository setting, or private network, and Aspire's deploy writes files for another tool
- Dapr's sidecar and Coolify's panel each add a process or a database the backend must keep
- None keeps app rows identical across machines and a cluster but Dokku, which keeps apps alone

Source paths a deep-mining pass reads:
- `microsoft/aspire`: `src/Aspire.Hosting/ApplicationModel`, `src/Aspire.Hosting/Pipelines`, `src/Aspire.Hosting/Dcp`, `src/Aspire.Hosting/Publishing`, `src/Aspire.Hosting.Docker`, `src/Aspire.Hosting.Kubernetes`
- `radius-project/radius`: `pkg/recipes`; `score-spec/score-compose`: `internal/provisioners`
- `hashicorp/nomad`: `scheduler`; `psviderski/uncloud`: `internal/corrosion`, `internal/machine`, `internal/daemon`
- `docker/compose`: `pkg/compose`; `basecamp/kamal`: `lib/kamal/commands`; `dokku/dokku`: `plugins/scheduler-k3s`
- `encoredev/encore`: `cli/daemon/sqldb`, `cli/daemon/namespace`, `runtimes/core`

Built code and phases this reshapes:
- `crates/resolver/src/{placement,instances,shares}.rs` and `crates/catalog`, where Radius's parameter order and Nomad's ranking inform phase [R] slices [01] and [02]
- `crates/planner/src/docker.rs` (create bodies, config hashes), which already follows Compose's model
- Phase [07] slice [10] S13 Release (Kamal's switch), phase [11] Cluster (Dokku's K3s scheduler)

## [05]-[AGENT_SURFACE]

### [05.1]-[INVENTORY]

| [INDEX] | [PEER]                            | [FORM]                             | [LICENSE]                 |
| :-----: | :-------------------------------- | :--------------------------------- | :------------------------ |
|  [01]   | Aspire `aspire agent mcp`         | Stdio server inside the CLI        | MIT                       |
|  [02]   | Terraform MCP server              | Go binary, stdio and HTTP          | MPL-2.0                   |
|  [03]   | OpenTofu MCP server               | TypeScript server                  | GitHub reports no SPDX id |
|  [04]   | Pulumi Remote MCP                 | Hosted at `mcp.ai.pulumi.com/mcp`  | Proprietary service       |
|  [05]   | `@pulumi/mcp-server`              | `npm` package                      | Unresolved                |
|  [06]   | Spacelift (`spacectl mcp server`) | Go CLI and hosted server           | MIT (CLI)                 |
|  [07]   | `env0 MCP server`                 | Server                             | Apache-2.0                |
|  [08]   | AWS MCP servers                   | Python servers, many               | Apache-2.0                |
|  [09]   | Azure MCP server                  | .NET server in `microsoft/mcp`     | MIT                       |
|  [10]   | Google Cloud MCP                  | TypeScript servers                 | Apache-2.0                |
|  [11]   | Cloudflare MCP servers            | Workers-hosted servers             | Apache-2.0                |
|  [12]   | Kubernetes MCP server             | Go binary                          | Apache-2.0                |
|  [13]   | Docker MCP Gateway                | Go CLI plug-in                     | MIT                       |
|  [14]   | DigitalOcean MCP                  | Go server                          | MIT                       |
|  [15]   | Grafana MCP                       | Go server                          | Apache-2.0                |
|  [16]   | Encore MCP                        | Server inside the CLI daemon       | MPL-2.0                   |
|  [17]   | Dagger                            | LLM type and MCP inside the engine | Apache-2.0                |
|  [18]   | Swamp                             | TypeScript CLI an agent drives     | GitHub reports no SPDX id |
|  [19]   | `rmcp`                            | Rust MCP SDK                       | GitHub reports no SPDX id |

Release and tools of each peer:

| [INDEX] | [PEER]                            | [LATEST_RELEASE]                   | [TOOLS]                                                  |
| :-----: | :-------------------------------- | :--------------------------------- | :------------------------------------------------------- |
|  [01]   | Aspire `aspire agent mcp`         | `v17.0.0`, 2026-11-18              | Resources, logs, traces, commands of a running app       |
|  [02]   | Terraform MCP server              | `v1.4.1`, 2026-10-23               | Registry search, provider docs, HCP Terraform workspaces |
|  [03]   | OpenTofu MCP server               | `v1.0.0`, 2025-06-06               | Registry search                                          |
|  [04]   | Pulumi Remote MCP                 | Announced 2025-10-07               | Stacks, resource search, policy, Neo tasks               |
|  [05]   | `@pulumi/mcp-server`              | `0.2.0`, 2025-09-26                | Local registry and CLI tools                             |
|  [06]   | Spacelift (`spacectl mcp server`) | `spacectl` `v1.30.0`, 2026-11-13   | GraphQL discover, query, mutate, intent, local preview   |
|  [07]   | `env0 MCP server`                 | `1.1.8`, 2026-11-04                | `env0` environments                                      |
|  [08]   | AWS MCP servers                   | `2026.11.20261119`, 2026-11-20     | Per AWS service, CDK, Terraform, CloudFormation          |
|  [09]   | Azure MCP server                  | `4.0.0-beta.11`, 2026-11-27        | Azure services                                           |
|  [10]   | Google Cloud MCP                  | `storage-mcp` `v0.6.0`, 2026-05-06 | `gcloud`, storage                                        |
|  [11]   | Cloudflare MCP servers            | 2026-10-22                         | Per product: DNS analytics, containers, docs             |
|  [12]   | Kubernetes MCP server             | `v0.1.3`, 2026-11-13               | Kubernetes and OpenShift objects, logs, exec             |
|  [13]   | Docker MCP Gateway                | `v0.44.3` pre, 2026-10-26          | Runs other MCP servers in containers                     |
|  [14]   | DigitalOcean MCP                  | `v1.6.9`, 2026-11-25               | Droplets, apps, networking, databases                    |
|  [15]   | Grafana MCP                       | `v2.4.0`, 2026-11-24               | Dashboards, queries, alerts, incidents                   |
|  [16]   | Encore MCP                        | `v1.58.10`, 2026-11-23             | Services, traces, databases of a local app               |
|  [17]   | Dagger                            | `v0.21.12`, 2026-11-17             | Module functions as tools                                |
|  [18]   | Swamp                             | 2026-11-30                         | Models and workflows an agent writes                     |
|  [19]   | `rmcp`                            | `3.12.0`, 2026-11-26               | Library the engine links                                 |

- Aspire 13 had an HTTP MCP server inside its dashboard, and 13.1 added the CLI's stdio server through `aspire mcp init`, later renamed `aspire agent init`
- Aspire's documentation states the dashboard's server is removed; the tools exist in local development alone
- `pulumi/mcp-server` returns 404 on 2026-11-29, so where Pulumi's local server's source lives is unresolved

### [05.2]-[MINING]

| [INDEX] | [PEER]                   |      [SUBSTRATE]       |
| :-----: | :----------------------- | :--------------------: |
|  [01]   | Aspire                   |           No           |
|  [02]   | Terraform MCP server     |           No           |
|  [03]   | Pulumi Remote MCP        |           No           |
|  [04]   | Spacelift                |           No           |
|  [05]   | Kubernetes MCP           |           No           |
|  [06]   | Encore                   |           No           |
|  [07]   | Docker MCP Gateway       |           No           |
|  [08]   | Swamp, System Initiative |           No           |
|  [09]   | `rmcp`                   | Library already linked |

Mechanism and worth mining of each peer:
- Aspire:
  - Mechanism: CLI starts a stdio server over the running AppHost's backchannel; writes each agent's config
  - Worth mining: Tools over a live app model and agent config writers: `src/Aspire.Cli/Mcp`, `src/Aspire.Hosting/Backchannel`
- Terraform MCP server:
  - Mechanism: Toolsets over the public registry and HCP Terraform's API
  - Worth mining: Toolset grouping and read/write split: `pkg/toolsets`, `pkg/tools/{registry,search,tfe}`
- Pulumi Remote MCP:
  - Mechanism: Hosted server with OAuth, delegating long tasks to an agent (Neo)
  - Worth mining: Failure mode: tools that need a paid edition and a hosted account
- Spacelift:
  - Mechanism: Few general tools (discover a schema, query, mutate) in place of one per object
  - Worth mining: Schema discovery as a tool: `internal/cmd/mcp` of `spacelift-io/spacectl`
- Kubernetes MCP:
  - Mechanism: Generic object tools over the API, no `kubectl`
  - Worth mining: One generic tool set over a typed API: `pkg/toolsets` of `containers/kubernetes-mcp-server`
- Encore:
  - Mechanism: Daemon serves MCP over its local app's services, traces, and databases
  - Worth mining: Tools over local parts and traces: `cli/daemon/mcp`
- Docker MCP Gateway:
  - Mechanism: Each server in a container behind one gateway
  - Worth mining: Failure mode: a gateway process and a catalog per user
- Swamp, System Initiative:
  - Mechanism: Agent writes models and workflows, which run deterministically
  - Worth mining: Typed behaviors an agent composes: `swamp-club/swamp`
- `rmcp`:
  - Mechanism: Rust SDK for servers and clients
  - Worth mining: Its stateless transport for revision 2026-07-28

### [05.3]-[CLOSING]

Best ideas to take:
- Aspire: the CLI writes each agent's MCP configuration and serves tools over stdio from the same binary, with no URL or key a person copies
- Spacelift and Kubernetes MCP: a small set of general tools over a typed schema, in place of one tool per object kind
- Terraform MCP: toolsets a caller enables, with reading tools apart from changing ones
- Encore and Aspire: tools over a running local app's parts, logs, and traces

What every peer gets wrong or lacks:
- Every server reaches one vendor, one registry, or one local app, and none acts by name across a whole backend's machines, parts, apps, and vendors
- Aspire's tools vanish outside local development, and Pulumi's and Spacelift's need a hosted account
- None takes names alone: each tool takes an account, a workspace, an ARN, or a path, where `docs/BRIEF.md` section 02 asks that no act need a key, address, or path

Source paths a deep-mining pass reads:
- `microsoft/aspire`: `src/Aspire.Cli/Mcp`, `src/Aspire.Cli/Commands`, `src/Aspire.Hosting/Backchannel`
- `hashicorp/terraform-mcp-server`: `pkg/toolsets`, `pkg/tools`
- `containers/kubernetes-mcp-server`: `pkg/toolsets`; `encoredev/encore`: `cli/daemon/mcp`
- `modelcontextprotocol/rust-sdk`: `crates/rmcp`

Built code and phases this reshapes:
- Phase [09] Acts and MCP, and ARCHITECTURE section 04.2's MCP rows, where the acts of `docs/DESIGN.md` section 26.1 become the tools
- `crates/cli/src/commands/session.rs`, whose JSON lines framing the MCP adapter already shares

## [06]-[BRIEF_TABLE]

Peers `docs/BRIEF.md` section 06 misses or misstates, against the reads above:
- [01]: Row [03] Aspire, misstated by omission:
  - AppHosts in TypeScript (GA 13.4) and Go (preview 17.0), generators for Python, Java, and Rust
  - Deploy pipelines to Compose, Kubernetes, and Azure, and an MCP server
- [02]: Row [05] Alchemy, misstated:
  - Alchemy v2 is built on Effect, and its clients come from one compiler (distilled) over each vendor's spec, not a client written per vendor
  - State sits per resource in a file, Cloudflare, or S3 store
- [03]: Row [02] SST, dated: v4 since 2026-02-24, over Pulumi and Terraform providers beyond AWS and Cloudflare
- [04]: Row [01] Pulumi: misses journaling, the Any Terraform Provider route, and the Automation API, which drives the engine from a program
- [05]: Missing OpenTofu, Terraform:
  - Engine's planned vendor layer appears in ARCHITECTURE alone
  - Terraform providers are the substrate every vendor peer shares
- [06]: Missing Crossplane, kro: continuous reconciliation and resource graphs, named in `docs/DESIGN.md` section 01.1 alone
- [07]: Missing System Initiative, Swamp: only Rust model of a whole infrastructure graph with change sets, shut down and archived 2026-02-06
- [08]: Missing Nitric, Shuttle, Klotho, Wing: infrastructure from code, Nitric maintained, the other 3 ended
- [09]: Missing CDK, jsii, cdktf: named in ARCHITECTURE section 01; cdktf archived 2025-12-10, its fork CDK Terrain maintained
- [10]: Missing Nomad, Uncloud's state, Juju, Dapr, KubeVela:
  - App models and schedulers with no Kubernetes or with their own
  - Uncloud sits in row [09] as a deploy tool alone
- [11]: Missing Pkl, CUE, KCL, Nickel, Jsonnet: configuration languages, the paradigm Zirbana refuses
- [12]: Missing UniFFI, typeshare, Smithy, TypeSpec: generators of a surface per language, named in ARCHITECTURE section 06.2 alone
- [13]: Missing every MCP server: no row covers the agent surface of `docs/BRIEF.md` section 02
- [14]: Row [06] Radius, Score, holds: Radius still requires Kubernetes at v0.62.0, and `score-compose` writes a Compose file and applies nothing itself

## [07]-[SOURCES]

- 2026-11-29: GitHub repository metadata, releases, and trees of every repository named, by `gh api`
- 2026-11-29: https://crates.io/api/v1/crates/{uniffi,typify,progenitor,schemars,rmcp,tf-provider,hcl-rs,tfplugin6,terraform-rs}
- 2026-11-29: https://registry.npmjs.org/{@pulumi/mcp-server,alchemy,sst,@dagger.io/dagger,cdktf}
- 2026-11-18: https://github.com/microsoft/aspire/releases/tag/v17.0.0
- 2026-03-26: https://devblogs.microsoft.com/aspire/aspire-typescript-apphost/
- 2026-06-01: https://devblogs.microsoft.com/aspire/whats-new-aspire-13-4/
- 2026-01-14: https://github.com/dotnet/aspire/pull/13908
- 2026-05-21: https://github.com/microsoft/aspire/commit/027d003419fbfe1bee605186c251513c3b5a236c
- 2025-11-11: https://devblogs.microsoft.com/aspire/aspire13/
- 2025-12-03: https://devblogs.microsoft.com/aspire/aspire-pipelines/
- 2026-05-07: https://devblogs.microsoft.com/aspire/whats-new-aspire-13-3/
- 2025-12-17: https://devblogs.microsoft.com/aspire/aspire-13-1-holiday-gift/
- 2026-10-13: https://blog.promptly.mt/aspire-runtime-evidence/
- 2025-12-18: https://www.pulumi.com/blog/cdktf-is-deprecated-whats-next-for-your-team/
- 2025-12-12: https://thenewstack.io/ibm-hashicorp-sunsets-terraforms-external-language-support/
- 2025-06-09: https://www.israeltechinsider.com/p/israels-tech-operating-system-needs
- 2026-08-04: https://blakemccarn.dev/blog/sst-v4-iac-framework
- 2026-02-24: https://github.com/sst/sst/releases/tag/4.0.1
- 2026-06-17: https://alchemy.run/blog/2026-06-17-beta-56/
- 2026-07-02: https://alchemy.run/blog/2026-07-02-cloudflare-resource-factory/
- 2026-07-22: https://alchemy.run/blog/2026-07-22-beta-64/
- 2026-08-06: https://alchemy.run/blog/2026-08-06-beta-70/
- 2026-10-24: https://alchemy.run/blog/2026-10-24-optimizing-distilled/
- 2026-05-06: https://github.com/devtools-fm/devtools.fm/discussions/486
- 2026-01-22: https://encore.dev/articles/deploy-aws-without-terraform
- 2026-08-25: https://encore.dev/articles/terraform-alternatives
- 2025-12-09: https://opentofu.org/blog/opentofu-1-11-0/
- 2025-06-25: https://www.thestack.technology/opentofu-1-10-adds-welc/
- 2026-09-29: https://opentofu.org/blog/opentofu-1-13-0/
- 2026-10-08: https://devtoolhub.com/opentofu-1-13-whats-new/
- 2026-10-27: https://blog.corneschi.ro/posts/terraform-whats-new/
- 2026-10-22: https://cohash.com/blog/terraform-1-17-explained
- 2026-01-12: https://www.pulumi.com/blog/journaling/
- 2026-03-05: https://www.pulumi.com/blog/journaling-ga/
- 2026-03-02: https://github.com/pulumi/pulumi/pull/22041
- 2026-08-23: https://ondelva.com/blog/2026/04/terraform-vs-pulumi-vs-opentofu
- 2026-08-16: https://adroit.io/field-notes/opentofu-vs-terraform-2026
- 2026-10-28: https://www.pulumi.com/registry/packages/terraform-provider/api-docs/
- 2025-08-13: https://blog.crossplane.io/announcing-crossplane-2-0/
- 2026-06-05: https://blog.crossplane.io/v2-upgrade-check/
- 2026-02-09: https://infrastructure-as-code.com/posts/devops-noops.html
- 2026-02-20: https://devsecops.fm/episodes/092-from-system-initiative-to-swamp-agent-native-infra-with-paul-stack/
- 2026-11-06: https://blog.radapp.io/posts/2026/11/06/radius-community-update-october-2026/
- 2026-07-08: https://techcommunity.microsoft.com/blog/linuxandopensourceblog/designing-for-cloud-sovereignty-with-radius-and-dapr/4535067
- 2025-10-07: https://www.pulumi.com/blog/remote-mcp-server/
- 2026-11-20: https://plugmcp.ai/blog/pulumi-mcp
- 2026-11-03: https://spacelift.io/blog/opentofu-mcp-server
- 2025-10-17: https://github.com/spacelift-io/spacectl/releases/tag/v1.17.0
- 2026-05-29: https://github.com/dagger/dagger/releases/tag/v0.21.1
- 2026-11-18: https://github.com/apple/pkl/discussions/2000

## [08]-[UNRESOLVED]

- Whether Aspire ships Java, Python, and Rust AppHosts or holds their generators alone: `src/Aspire.Hosting.CodeGeneration.{Java,Python,Rust}` read with each one's `RuntimeSpec`, and Aspire's release notes after 17.0
- Alchemy's lock across concurrent deploys of one stage: `packages/alchemy/src/State/Sync.ts` and `BucketState.ts` of `alchemy-run/alchemy`
- Alchemy's provider count: 88 per its 2026-10-24 post against 130 folders of `alchemy-run/distilled` `packages` read 2026-11-29, which counts folders that may hold no provider
- Where Pulumi's local MCP server's source lives, since `pulumi/mcp-server` answers 404: `npm view @pulumi/mcp-server repository`
- Licenses GitHub reports as none or "Other", each read from its `LICENSE`:
  - Terraform and Nomad (BUSL-1.1 by their own files, unread)
  - Juju, Dokploy, CapRover, Swamp, `rmcp`, the OpenTofu MCP server
- Repositories of Humanitec, Massdriver, Porter, and Upbound's `up`, none found under the names tried: `porter-dev/porter`, `massdriver-cloud/massdriver`, `upbound/up`
- Every mechanism line: read from documents and source layout, each confirmed by the deep-mining pass in the paths its row names
