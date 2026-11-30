# [VENDORS_HISTORY]

Outcomes of every project that reached vendor APIs by one of two routes, read on 2026-11-29: route A speaks the Terraform or OpenTofu provider protocol (tfplugin5 or tfplugin6 over gRPC) to provider binaries, route B owns a client per vendor generated from the vendor's API specification. Two variants sit between them and are named apart: linking a Terraform provider's Go code into the host process (Pulumi's static bridge, Upjet's no-fork mode), and running the `terraform` program (Upjet before 2024, cdktf, Nitric's Terraform providers), which Zirbana has ruled out. Counts read from GitHub went through `gh api` (repository metadata, git trees, issue search) and the Pulumi registry API on 2026-11-29; every other fact carries the index of its page in section 11, and a fact with no source stands in section 10.

## [01]-[OUTCOMES]

| [INDEX] | [PROJECT]                   | [ROUTE]                                             | [SCALE]                                                | [OUTCOME]                                                   | [SRC]            |
| :-----: | :-------------------------- | :-------------------------------------------------- | :----------------------------------------------------- | :---------------------------------------------------------- | :--------------- |
|  [01]   | Pulumi bridged providers    | Go linking; dynamic bridge is route A               | 302 of 367 registry packages                           | Maintained, the default for AWS and GCP                     | [02], [03]       |
|  [02]   | Pulumi `azure-native`       | B, from ARM OpenAPI                                 | 100% of ARM, 1,010 types in 2021                       | Succeeded, recommended for every new Azure project          | [04], [16]       |
|  [03]   | Pulumi `aws-native`         | B, over Cloud Control                               | Every Cloud Control type                               | GA 2024, not recommended as first choice, reliability epic  | [11], [12], [13] |
|  [04]   | Pulumi `google-native`      | B, from Google discovery documents                  | Every discovery API, per API version                   | Paused 2023-11-10, unmaintained 2026-05-11, archived        | [07], [08], [09] |
|  [05]   | Crossplane native providers | B, hand-written and ACK code generation             | 178 CRDs for AWS against about 1,000 AWS resources     | Left to two volunteers once Upbound moved to Upjet          | [26], [27], [28] |
|  [06]   | Crossplane Upjet            | `terraform` program, then Go linking                | 2,045 CRDs for AWS, 50+ community providers            | Maintained, CLI removed 2023-11 to 2024-03                  | [32], [33], [35] |
|  [07]   | CDK for Terraform           | Bindings generated from TF schemas                  | Prebuilt bindings per provider, 5 languages            | Archived 2025-12-10, no product-market fit                  | [40], [41]       |
|  [08]   | AWS CDK L1                  | B, from CloudFormation registry schemas             | Every CloudFormation type                              | Maintained, L2 written by hand above L1                     | [46], [47]       |
|  [09]   | Wing                        | cdktf and AWS CDK targets                           | AWS mature, Azure and GCP in development               | Company closed 2025-04-09 on market                         | [48], [49]       |
|  [10]   | Klotho                      | Generated IaC templates                             | AWS                                                    | Sunset 2024-10-24 on market                                 | [51], [52]       |
|  [11]   | Alchemy v1                  | B, hand-written `fetch` per resource                | Cloudflare, AWS, and others                            | Maintenance; v2 replaced it                                 | [53], [55]       |
|  [12]   | Alchemy v2                  | B, one compiler over specs, agent-written resources | 88 SDK providers; 683 AWS and 230 Cloudflare resources | Beta, 949 issues opened since 2026-04-01                    | [57], [59]       |
|  [13]   | Cloudflare provider v5      | B inside a TF provider, Stainless                   | About 400 resources                                    | 15% of resources broken at launch, 99 stabilized by 2026-08 | [66], [67]       |
|  [14]   | HashiCorp OpenAPI generator | B inside a TF provider                              | Tech preview                                           | No release since v0.3.0, 2024-01-19                         | [73]             |
|  [15]   | Google Magic Modules        | Hand-written YAML per resource                      | 1,001 YAML resources, 129 hand-written resources       | Maintained; its DCL generator ended 2026-03-27              | [75], [78]       |
|  [16]   | HashiCorp `awscc`           | B inside a TF provider, Cloud Control               | 1,831 schemas, 64 suppressed                           | Maintained, weekly generation                               | [79], [80]       |
|  [17]   | System Initiative           | B, assets from vendor schemas                       | All of AWS (Cloud Control) and Azure                   | Product shut down, archived 2026-02-06                      | [84], [86]       |
|  [18]   | Terraformer                 | Route A client of provider binaries                 | Dozens of providers                                    | Archived 2026-03-16, stuck on Terraform v0.12.31 libraries  | [97], [98]       |
|  [19]   | Encore Cloud                | B, own provisioning over cloud APIs                 | AWS and GCP alone                                      | Maintained, closed source                                   | [91], [92]       |
|  [20]   | Nitric                      | Pulumi bridged; cdktf in preview                    | AWS, GCP, Azure                                        | Maintained; cdktf route lost its base                       | [93], [94]       |
|  [21]   | SST v3                      | Pulumi bridged providers                            | 150+ Pulumi and Terraform providers                    | Maintained, left CDK and CloudFormation in 2024             | [95], [96]       |

## [02]-[PULUMI]

Pulumi took both routes and kept both, so its record is the one direct comparison:
- Registry API lists 367 packages: 302 bridged, 49 native, 6 native components, and 10 components; 90 of the bridged packages are parameterized over `terraform-provider`, and 108 name OpenTofu as their source [02]
- Of the native packages, only `azure-native`, `aws-native`, `kubernetes`, and the archived `google-native` come from a vendor specification; the rest (`command`, `std`, vendor-written ones) are hand-written providers [02], [03]
- Static bridge links each Terraform provider's Go code into the Pulumi provider and never runs the binary [03]; the dynamic bridge downloads a provider binary and translates Pulumi's gRPC protocol into tfplugin6, which is route A [18], [19]
- Pulumi opened the dynamic bridge on 2024-08-29 because bridging each provider in its own repository "required a decent amount of up front and ongoing work", so the long tail was out of reach [17]
- Early account (2021): reinventing the Terraform provider ecosystem would have put Pulumi six or seven years behind, and native generation "only works for clouds large enough to publish a usable spec" [24]

Native providers, case by case:

| [INDEX] | [PROVIDER]      | [WHAT_HAPPENED]                                                                                                                                                                                                              | [SRC]             |
| :-----: | :-------------- | :--------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | :---------------- |
|  [01]   | `azure-native`  | Preview 2020-09, default 2021-03-02 at 1,010 types and 210 releases in six months, nightly generation from the spec; docs name it for all new Azure work                                                                     | [04], [05], [16]  |
|  [02]   | `azure-native`  | Override catalog for spec faults: default API versions, name clashes, excluded versions, path renames, property defaults, required empty objects, custom diffs, singleton reset states, forced replacements, read parameters | [15]              |
|  [03]   | `azure-native`  | 16 custom resources hold lifecycles the ARM spec cannot express; playbook: "Special cases are expensive to maintain"                                                                                                         | [01], [15], [101] |
|  [04]   | `aws-native`    | Preview 2021-09-30 with Cloud Control, renamed AWS Cloud Control provider at GA 2024-10-01, 1,000+ resources                                                                                                                 | [10], [11]        |
|  [05]   | `aws-native`    | Docs recommend the bridged AWS provider for new projects and Cloud Control "only when a specific resource is not yet available there"                                                                                        | [12]              |
|  [06]   | `aws-native`    | Epic of 2026-04-24: refresh promotes defaults into inputs, patches drag create-only siblings, the provider "can feel unpredictable even when the user's program is correct"                                                  | [13], [14]        |
|  [07]   | `google-native` | Preview 2021-04-20 from discovery documents; development paused 2023-11-10, last release v0.32.0 on 2023-11-29                                                                                                               | [06], [07]        |
|  [08]   | `google-native` | Pulumi's Josh Kodroff, 2026-03-21: coverage "is not great", and Google's APIs "are not especially RESTful, which makes maintaining a native provider really difficult"                                                       | [09]              |
|  [09]   | `google-native` | Marked unmaintained 2026-05-11 and archived, users sent to the bridged `pulumi-gcp`                                                                                                                                          | [08]              |

Bridge costs Pulumi reports:
- Bridge holds 420 open issues; `pulumi-aws` carries 29 patch files over the upstream Terraform provider, `pulumi-azure` 11 [01]
- Bridge diverged from Terraform core: Create called Diff with a nil prior state where Terraform passes `RawConfig`, `RawState`, and `RawPlan` (2023-03-23) [21], and a state written by one provider version was read through the next version's schema (2024-02-01) [22]
- Epic of 2024-03-22 rewrote the SDKv2 lifecycle to call `PlanResourceChange` "exactly-as" Terraform, rolled out resource by resource where it fixed significant issues [20]
- `upgrade-provider` exists to cut each bridged upgrade toward zero human steps, three manual operations remaining [23]
- Dynamic bridge issues since 2024-12: crashes on destroy, a missing or numeric `id`, a panic on dynamic attributes, a provider required `_id` it would not install, and a provider process left running after `pulumi package gen-sdk` [01]

## [03]-[CROSSPLANE]

| [INDEX] | [STEP]                   | [FACT]                                                                                                                                                  | [SRC]      |
| :-----: | :----------------------- | :------------------------------------------------------------------------------------------------------------------------------------------------------ | :--------- |
|  [01]   | Native providers         | 2020-11: ACK and Azure Service Operator code generators adapted to emit Crossplane resources toward 100% coverage                                       | [39]       |
|  [02]   | Coverage problem         | Upbound, 2022-10-31: adoption is "zero or one", users leave if 10% is uncovered; classic AWS provider lacked about 200 of about 1,000 resources         | [26]       |
|  [03]   | Terrajet                 | Generated CRDs over a controller wrapping the `terraform` program, "support for a resource in a matter of minutes"                                      | [25]       |
|  [04]   | Upjet                    | Second generation with configuration for metadata Terraform lacks, and manual implementations beside generated ones (EKS auth)                          | [26]       |
|  [05]   | CRD count                | `provider-aws` installed over 900 CRDs; control planes stayed unresponsive up to an hour, so providers split into families on 2023-06-13                | [28], [29] |
|  [06]   | CLI cost                 | Design doc: about 600 MB per provider process, 50 MB per `terraform` call at 2 to 3 calls per reconcile, about 300 MB per provider binary process       | [28]       |
|  [07]   | Shared provider binaries | Interim mode kept one provider binary per configuration over `TF_REATTACH_PROVIDERS`, restarted after a reuse budget (default 100) against memory leaks | [30], [31] |
|  [08]   | No-fork                  | Merged 2023-11-16: CRUD functions called in process from the provider's Go schema, an in-memory state cache in place of workspaces                      | [32]       |
|  [09]   | Result                   | 1,000 IAM attachments: ready in 1 s against 19.55 min, peak memory 421 MiB against 1.79 GiB; nodes from c4.4xlarge to m5.large                          | [33]       |
|  [10]   | Upbound's reason         | "Terraform CLI was never architected to be used in this continuous reconciliation manner"                                                               | [33]       |
|  [11]   | Last CLI users           | `provider-ovh` 2.19.1 (2026-09-03): 106 resources through SDKv2, 70 through the framework, zero through the CLI                                         | [34]       |
|  [12]   | Today                    | 2,045 CRDs held in every provider pod's cache cost about 630 MiB until crossplane-runtime v2.4 (2026-08-20)                                             | [35]       |
|  [13]   | Licensing                | Official provider images after 2025-03-25 need a subscription past 12 months; community builds in `crossplane-contrib` stay free                        | [36], [37] |

Upjet's own guidance keeps a native provider for a platform with no Terraform provider, custom reconciliation, or performance that Terraform execution cannot meet [38].

## [04]-[CDK_FAMILY]

| [INDEX] | [PROJECT] | [FACT]                                                                                                                     | [SRC]      |
| :-----: | :-------- | :------------------------------------------------------------------------------------------------------------------------- | :--------- |
|  [01]   | cdktf     | Sunset 2025-12-10: "did not find product-market fit at scale", HashiCorp keeps Terraform core                              | [40]       |
|  [02]   | cdktf     | Prebuilt bindings archived the same day, older ones incompatible with `cdktf` past 0.21.0                                  | [41]       |
|  [03]   | cdktf     | Binding generation needs about 13 GB for some providers, so the CLI sets a 16 GB Node heap                                 | [42]       |
|  [04]   | cdktf     | AWS bindings reached over 25,000 classes for one attribute, so a disallow list skips them                                  | [43]       |
|  [05]   | cdktf     | Python AWS bindings are one 19 MB `__init__.py` that IDEs fail to index; Go users met out-of-memory builds                 | [44], [45] |
|  [06]   | AWS CDK   | L1 constructs generated from CloudFormation schemas weekly; L2 constructs hand-written with defaults and grants            | [46]       |
|  [07]   | AWS CDK   | `awscdk-service-spec` layers sources and carries about 30 patch files over AWS's own schemas                               | [01], [47] |
|  [08]   | Wing      | Platforms `tf-aws`, `tf-azure`, `tf-gcp` over cdktf, and an AWS CDK platform                                               | [48]       |
|  [09]   | Wing      | Closed: developer experience "is not always seen as business-critical", autonomy over cloud services an enterprise problem | [49], [50] |
|  [10]   | Wing      | Elad Ben-Israel: "I don't think there's a pizza shop that you won't have a Terraform provider at this point"               | [50]       |
|  [11]   | Klotho    | Sunset after 3 pivots: "no market for the problem we're trying to solve that sustains a startup"                           | [51]       |

## [05]-[ALCHEMY]

| [INDEX] | [STEP]        | [FACT]                                                                                                                                                                      | [SRC]                  |
| :-----: | :------------ | :-------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | :--------------------- |
|  [01]   | v1 resources  | Each resource a memoized async function calling the vendor with `fetch`, written by an agent from `.cursorrules`                                                            | [53], [54]             |
|  [02]   | v1 limit      | Sam Goodwin: v1 "threw away one of the most important things of infrastructure as code, which is planning", which limits scale                                              | [55]                   |
|  [03]   | v2 SDKs       | distilled v1 (2026-08-06): one compiler converts OpenAPI, Smithy, Discovery, ARM, and GraphQL into Smithy, 20 packages and about 45,000 operations                          | [58]                   |
|  [04]   | v2 reason     | Team of three: "hand-writing lifecycle code for thousands of cloud resources isn't an option", and Alchemy cannot reuse Terraform or Pulumi providers                       | [56]                   |
|  [05]   | v2 Cloudflare | Agent fleets grew 22 resources to 230 in six days, with about 700 live tests and 720 SDK patches in one 101,178-line PR                                                     | [56]                   |
|  [06]   | v2 patches    | 1,087 patched operations over 52% of the SDK; 377 error matchers read the message text, since the spec omits the error                                                      | [56]                   |
|  [07]   | v2 AWS        | 206 services, 683 resources, 2,842 bindings, one PR, with an account audit for leaked resources each round                                                                  | [57]                   |
|  [08]   | v2 lesson     | "code generated from a spec is only as truthful as the spec, and real APIs drift from their specs"; Cloudflare's spec is "just blatantly wrong"                             | [56], [60]             |
|  [09]   | v2 issues     | 949 issues since 2026-04-01, 666 open; read and drift faults recur: dropped `versionId` reports false drift, saved state differs from read, metadata changes never deployed | [01], [61], [62], [63] |

## [06]-[TERRAFORM_GENERATION]

Providers generated inside the Terraform ecosystem show what sits between a specification and a working resource:

| [INDEX] | [PROJECT]     | [FACT]                                                                                                                                                                         | [SRC]      |
| :-----: | :------------ | :----------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | :--------- |
|  [01]   | Cloudflare v5 | Hand-written v4 took 3 to 4 pull requests per change and never covered every attribute                                                                                         | [64]       |
|  [02]   | Cloudflare v5 | Terraform needs every value known at apply, so the spec had to name defaults, request-dependent responses, and computed fields; schema quality rose "by an order of magnitude" | [64]       |
|  [03]   | Cloudflare v5 | GA 2025-02-03, a ground-up rewrite with renamed resources and attributes; Stainless sold the generator from 2025-05-06                                                         | [65], [72] |
|  [04]   | Cloudflare v5 | 2025-05-12: "unexpectedly high number of issues", about 15% of resources; 2025-06-09: "many more issues than we anticipated", unlike every other generated SDK                 | [66]       |
|  [05]   | Cloudflare v5 | Perpetual drift after a minor upgrade, a state upgrade broken between 5.18 and 5.19 on state never written by v4                                                               | [68], [69] |
|  [06]   | Cloudflare v5 | 99 of about 400 resources stabilized by 2026-08-06; the rest are fixed only once issues recur                                                                                  | [67]       |
|  [07]   | Cloudflare v5 | Migration tool calls v5.29.0 the first version with no known issues; 818 issues in 22 months after GA against 564 in the 22 months before                                      | [01], [70] |
|  [08]   | Cloudflare v5 | One user's migration: 3 weeks, 240 state removals and 258 imports for 200+ resources                                                                                           | [71]       |
|  [09]   | HashiCorp     | OpenAPI generator maps create and read schemas to attributes and needs a config naming each CRUD operation                                                                     | [73]       |
|  [10]   | HashiCorp     | `oneOf` and `anyOf` have no form in Terraform's type system, so the generator leaves them unsupported                                                                          | [74]       |
|  [11]   | Magic Modules | Each resource is a YAML file a person writes; hand-written resources are accepted only when two or more CRUD methods would be overridden                                       | [76]       |
|  [12]   | Magic Modules | 1,442 hand-written Go templates hook into generated resources: 200 custom flatteners, 135 encoders, 106 custom imports, 98 pre-deletes, 22 state migrations                    | [01]       |
|  [13]   | Magic Modules | DCL with `tpgtools` (2021-01-13) aimed at "a much lower ongoing maintenance cost"; its last 18 resources became hand-written on 2026-03-27                                     | [77], [78] |
|  [14]   | `awscc`       | Weekly generation from CloudFormation schemas; 64 of 1,831 schemas suppressed because the generator cannot handle them                                                         | [79], [80] |
|  [15]   | `awscc`       | Write-only properties must be copied from prior state on read (2021) and sent as `add` in patches (2024)                                                                       | [81], [82] |
|  [16]   | Speakeasy     | Generator reports an impedance mismatch where request and response give one property different types                                                                           | [83]       |

## [07]-[OWNED_CLIENTS]

| [INDEX] | [PROJECT]         | [FACT]                                                                                                                                                                | [SRC]            |
| :-----: | :---------------- | :-------------------------------------------------------------------------------------------------------------------------------------------------------------------- | :--------------- |
|  [01]   | System Initiative | Assets held TypeScript functions (action, refresh, qualification, code generation) in Firecracker, one CRUD set shared by every AWS schema                            | [88]             |
|  [02]   | System Initiative | AWS assets generated from Cloud Control, gaps filled from CloudFormation schemas; Azure from REST specs, Google from discovery documents                              | [87], [89]       |
|  [03]   | System Initiative | Adam Jacob: rebuilt at least 6 times, "too fundamentally weird"; product off and repository archived 2026-02-06                                                       | [84], [85], [86] |
|  [04]   | System Initiative | Paul Stack: it was extensible "the way anything is if you're willing to write the code yourself"; Swamp includes zero models                                          | [87]             |
|  [05]   | Swamp             | Generates models from AWS Cloud Control and the OpenAPI specs of Hetzner, DigitalOcean, Cloudflare, Tailscale, Vercel, GCP; Hetzner is simplest as its API is uniform | [90]             |
|  [06]   | Encore Cloud      | Provisions in a user's AWS or GCP account through their APIs, PATCH-style compare-and-set, drift-aware, no full sync                                                  | [91], [92]       |
|  [07]   | Nitric            | Tried cdktf providers, chose Pulumi's for "greater usage, support, and stability"; Terraform providers remain a cdktf preview                                         | [93], [94]       |
|  [08]   | SST               | Moved from CDK to Pulumi's bridged Terraform providers to leave CloudFormation's black box and reach Cloudflare and other vendors                                     | [95]             |
|  [09]   | SST               | Faults handled by PRs to Terraform providers, patches, forks, and Pulumi's team                                                                                       | [95]             |
|  [10]   | Terraformer       | Called `ReadResource` and `ImportResourceState` on provider binaries; archived after its pinned Terraform v0.12.31 libraries broke reads                              | [97], [98]       |

## [08]-[LIFECYCLE_KNOWLEDGE]

Every specification route carried a hand layer, and its size is the maintenance cost route B owns per vendor:

| [INDEX] | [PROJECT]         | [SPEC]                 | [HAND_LAYER]                                                                   | [SRC]      |
| :-----: | :---------------- | :--------------------- | :----------------------------------------------------------------------------- | :--------- |
|  [01]   | Magic Modules     | Hand-written YAML      | 1,442 templates, 129 hand-written resources                                    | [01]       |
|  [02]   | `azure-native`    | ARM OpenAPI            | 16 custom resources, override files for ten fault kinds                        | [01], [15] |
|  [03]   | `aws-native`      | CloudFormation schemas | Patch-path and input-ownership work open in 2026                               | [13], [14] |
|  [04]   | `awscc`           | CloudFormation schemas | 64 schemas suppressed, write-only handling                                     | [80], [81] |
|  [05]   | AWS CDK L1        | CloudFormation schemas | About 30 patch files                                                           | [01]       |
|  [06]   | Alchemy distilled | Cloudflare spec        | 1,087 patched operations, 425 error tags                                       | [56]       |
|  [07]   | Cloudflare v5     | Cloudflare OpenAPI     | Spec rewritten for defaults and computed fields; 15% of resources broken at GA | [64], [66] |
|  [08]   | Upjet             | Terraform schemas      | Per-resource configuration for references and metadata, manual controllers     | [26]       |

Faults that recur across every row: write-only and create-only fields, server defaults that read back as drift, errors the spec omits, PUT and GET responses of different shapes, resources with no delete, eventual consistency after create, and renames between API versions.

## [09]-[LESSONS]

Lessons binding Zirbana's choice:

| [INDEX] | [LESSON]                                                                                                                                                 | [EVIDENCE]                                                           |
| :-----: | :------------------------------------------------------------------------------------------------------------------------------------------------------- | :------------------------------------------------------------------- |
|  [01]   | Breadth comes from Terraform providers: every product needing many vendors ended on them, and Pulumi added route A for the long tail                     | 02 bridged share and dynamic bridge; 03 [02]; 07 [07], [08]; 04 [10] |
|  [02]   | Route B succeeds per vendor only where the vendor's API is uniform CRUD (ARM, Kubernetes, Hetzner) and fails where it is not (Google)                    | 02 table [01], [08]; 07 [05]                                         |
|  [03]   | Specs give types, never lifecycle: each generator carries a hand layer forever, and Terraform providers are that layer already written                   | Section 08; 06 [02], [12], [13]                                      |
|  [04]   | Even vendors generating their own provider from their own spec broke 15% of resources and took 18 months to stabilize a quarter of them                  | 06 [04], [06]                                                        |
|  [05]   | Route A's cost is one faithful client of Terraform core's semantics (prior state, raw config, plan then apply, state upgrade), paid once for all vendors | 02 bridge costs; 07 [10]                                             |
|  [06]   | Process cost decides route A: the `terraform` program per reconcile failed, a long-lived binary per provider configuration held about 300 MB and leaked  | 03 [06], [07], [09]                                                  |
|  [07]   | Generated vendor names break users on each regeneration unless a layer of the host absorbs them                                                          | 06 [03], [07], [08]; 02 table [07]                                   |
|  [08]   | Per-vendor bindings generated into consumer languages cost gigabytes and IDE failures                                                                    | 04 [03], [04], [05]                                                  |
|  [09]   | Projects that ended (cdktf, Wing, Klotho, System Initiative) ended on market fit, never on the vendor route                                              | 04 [01], [09], [11]; 07 [03]                                         |
|  [10]   | Every project at scale runs two routes at once (Pulumi bridged and native, Upjet generated and manual, Magic Modules YAML and hand-written)              | 02; 03 [04]; 06 [11]                                                 |

What each lesson means for Zirbana:
- [01]: and [03]: route A starts with every vendor a company of section 04 of the brief meets, its lifecycle knowledge written and tested by the vendor or its community; route B starts at zero coverage per vendor, the place Crossplane and Alchemy each began
- [02]: route B's cost differs by vendor, so a route B estimate reads each vendor's spec first, and DigitalOcean, Cloudflare, Tailscale, and Backblaze are not uniform by assumption
- [05]: Zirbana's route A owes a tfplugin6 and tfplugin5 client in Rust that matches OpenTofu's core, where protocol majors set compatibility and minors only add [99], on unknown values, `PlanResourceChange` before `ApplyResourceChange`, `UpgradeResourceState`, and private state, with a test against OpenTofu's own behavior per call
- [06]: Zirbana plans per run, never per reconcile, so a provider binary starts once per provider configuration per run and stops at its end, which is the shape Crossplane lacked; Rust cannot link Go, so Crossplane's final in-process fix is out of reach
- [07]: consumers never see a provider's resource names (`providers` maps typed values), so a provider major is absorbed in one `providers` file, pinned and tried live before each upgrade
- [08]: Zirbana generates no per-vendor bindings for consumers, so cdktf's cost does not transfer under either route
- [10]: Zirbana's rule of one form for a shaping choice conflicts with what every project at scale does, so a vendor with no Terraform provider is a case the owner rules on

## [10]-[UNRESOLVED]

- Pulumi's statement of why `google-native` paused in 2023: PR #933 carries no reason, and the only stated reason is the 2026-03-21 comment
- Count of `azure-native` resource types today, against 1,010 in 2021: read `bin/metadata-compact.json` of a release
- Memory of a Terraform provider binary run out of process per resource count, apart from Crossplane's pod totals: measure `hashicorp/aws` and `cloudflare/cloudflare` under a tfplugin6 client
- Whether Nitric replaced its cdktf Terraform providers after 2025-12-10: read `nitrictech/nitric` releases since then
- Whether the dynamic bridge's faults are mapping faults or protocol-client faults: read `pulumi/pulumi-terraform-provider` issues #55, #58, #61, #117
- Encore Cloud's provisioning code and its vendor count over time: closed source, no public figure found
- Whether Wing's or Klotho's people named the vendor route among their causes: no statement found beyond market fit
- Third-party counts not used: a review naming twenty `awscc` perpetual-diff issues in October 2026, and an anonymous Pulumi community answer against `aws-native` [100]

## [11]-[SOURCES]

| [INDEX] | [SOURCE]                                                                                                                                                    | [DATE]     |
| :-----: | :---------------------------------------------------------------------------------------------------------------------------------------------------------- | :--------- |
|  [01]   | `gh api` metadata, git trees, issue lists, and issue search of every repository named                                                                       | 2026-11-29 |
|  [02]   | https://api.pulumi.com/api/registry/packages                                                                                                                | 2026-11-29 |
|  [03]   | https://www.pulumi.com/docs/iac/concepts/providers/                                                                                                         | 2026-11-29 |
|  [04]   | https://www.pulumi.com/blog/full-coverage-of-azure-resources-with-azure-native/                                                                             | 2021-03-02 |
|  [05]   | https://www.pulumi.com/blog/pulumiup-native-providers/                                                                                                      | 2021-04-20 |
|  [06]   | https://www.pulumi.com/blog/pulumiup-google-native-provider/                                                                                                | 2021-04-20 |
|  [07]   | https://github.com/pulumi/pulumi-google-native/pull/933                                                                                                     | 2023-11-10 |
|  [08]   | https://github.com/pulumi/pulumi-google-native/issues/1247                                                                                                  | 2026-05-11 |
|  [09]   | https://github.com/pulumi/docs/issues/17741                                                                                                                 | 2026-03-21 |
|  [10]   | https://www.pulumi.com/blog/announcing-aws-native/                                                                                                          | 2021-09-30 |
|  [11]   | https://www.pulumi.com/blog/pulumi-aws-cloudcontrol-provider/                                                                                               | 2024-10-01 |
|  [12]   | https://www.pulumi.com/docs/iac/guides/clouds/aws/providers/                                                                                                | 2026-11-29 |
|  [13]   | https://github.com/pulumi/pulumi-aws-native/issues/2942                                                                                                     | 2026-04-24 |
|  [14]   | https://github.com/pulumi/pulumi-aws-native/issues/2944                                                                                                     | 2026-04-24 |
|  [15]   | https://github.com/pulumi/pulumi-azure-native/blob/master/playbooks/customizing-resources.md                                                                | 2024-10-16 |
|  [16]   | https://www.pulumi.com/docs/iac/guides/clouds/azure/                                                                                                        | 2026-11-29 |
|  [17]   | https://www.pulumi.com/blog/any-terraform-provider/                                                                                                         | 2024-08-29 |
|  [18]   | https://pkg.go.dev/github.com/pulumi/pulumi-terraform-bridge/v3/dynamic                                                                                     | 2026-11-29 |
|  [19]   | https://www.pulumi.com/blog/terraforms-data-model-on-pulumis-engine/                                                                                        | 2026-08-04 |
|  [20]   | https://github.com/pulumi/pulumi-terraform-bridge/issues/1785                                                                                               | 2024-03-22 |
|  [21]   | https://github.com/pulumi/pulumi-terraform-bridge/issues/911                                                                                                | 2023-03-23 |
|  [22]   | https://github.com/pulumi/pulumi-terraform-bridge/issues/1667                                                                                               | 2024-02-01 |
|  [23]   | https://github.com/pulumi/upgrade-provider                                                                                                                  | 2026-11-29 |
|  [24]   | https://devsecops.fm/episodes/025-all-the-things-you-wanted-to-know-about-pulumi-explained/                                                                 | 2021-03-11 |
|  [25]   | https://github.com/crossplane/crossplane/blob/master/design/design-doc-provider-strategy.md                                                                 | 2026-11-29 |
|  [26]   | https://www.upbound.io/blog/first-official-providers                                                                                                        | 2022-10-31 |
|  [27]   | https://github.com/crossplane-contrib/provider-aws/issues/1954                                                                                              | 2023-12-19 |
|  [28]   | https://github.com/crossplane/crossplane/blob/master/design/design-doc-smaller-providers.md                                                                 | 2026-11-29 |
|  [29]   | https://blog.crossplane.io/crd-scaling-provider-families/                                                                                                   | 2023-06-13 |
|  [30]   | https://github.com/crossplane/upjet/blob/v0.10.0/docs/sizing-guide.md                                                                                       | 2026-11-29 |
|  [31]   | https://github.com/crossplane/upjet/issues/192                                                                                                              | 2023-04-17 |
|  [32]   | https://github.com/crossplane/upjet/pull/294                                                                                                                | 2023-11-16 |
|  [33]   | https://blog.crossplane.io/new-providers-for-crossplane-donated-by-upbound-bring-up-to-4x-cost-savings/                                                     | 2024-03-14 |
|  [34]   | https://edixos.com/en/blog/provider-ovh-2-19-1/                                                                                                             | 2026-09-03 |
|  [35]   | https://blog.crossplane.io/cutting-provider-memory-by-80-crossplane-runtime-v2-4-and-client-caching/                                                        | 2026-10-08 |
|  [36]   | https://www.upbound.io/blog/an-update-on-upbounds-official-providers                                                                                        | 2025-02-25 |
|  [37]   | https://docs.upbound.io/manuals/packages/policies/                                                                                                          | 2025-10-14 |
|  [38]   | https://github.com/crossplane/upjet/blob/main/README.md                                                                                                     | 2026-11-29 |
|  [39]   | https://blog.crossplane.io/accelerating-crossplane-provider-coverage-with-ack-and-azure-code-generation-towards-100-percent-coverage-of-all-cloud-services/ | 2020-11-17 |
|  [40]   | https://github.com/hashicorp/terraform-cdk                                                                                                                  | 2025-12-10 |
|  [41]   | https://github.com/cdktf/cdktf-provider-aws/commit/bb5c0d73a105dd925ac781d3671e59b932e10ab0                                                                 | 2025-12-10 |
|  [42]   | https://github.com/hashicorp/terraform-cdk/blob/main/packages/%40cdktf/provider-generator/lib/get/constructs-maker.ts                                       | 2026-11-29 |
|  [43]   | https://github.com/hashicorp/terraform-cdk/pull/2932                                                                                                        | 2026-11-29 |
|  [44]   | https://github.com/aws/jsii/issues/2436                                                                                                                     | 2026-11-29 |
|  [45]   | https://github.com/hashicorp/terraform-cdk/issues/2160                                                                                                      | 2026-11-29 |
|  [46]   | https://docs.aws.amazon.com/cdk/v2/guide/constructs.html                                                                                                    | 2026-11-29 |
|  [47]   | https://github.com/cdklabs/awscdk-service-spec                                                                                                              | 2026-11-29 |
|  [48]   | https://github.com/winglang/wing/blob/main/docs/api/02-cli-user-manual.md                                                                                   | 2026-11-29 |
|  [49]   | https://www.linkedin.com/posts/hackingonstuff_after-an-amazing-ride-weve-made-the-tough-activity-7315622240585179137-LQK5                                   | 2025-04-09 |
|  [50]   | https://packetpushers.net/podcasts/day-two-devops/d2do283-lessons-learned-when-a-startup-doesnt-take-wing/                                                  | 2025-09-24 |
|  [51]   | https://www.linkedin.com/posts/alashiban_after-1000-user-conversations-over-the-past-activity-7255287013325590528-3XEM                                      | 2024-10-24 |
|  [52]   | https://klo.dev/                                                                                                                                            | 2026-11-29 |
|  [53]   | https://v1.alchemy.run/guides/custom-resources/                                                                                                             | 2026-11-29 |
|  [54]   | https://v1.alchemy.run/blog/2025-07-01-how-alchemy-is-different/                                                                                            | 2025-07-01 |
|  [55]   | https://www.youtube.com/watch?v=MtKHzAH6uXM                                                                                                                 | 2026-05-11 |
|  [56]   | https://alchemy.run/blog/2026-07-02-cloudflare-resource-factory/                                                                                            | 2026-07-02 |
|  [57]   | https://alchemy.run/blog/2026-07-22-beta-64/                                                                                                                | 2026-07-22 |
|  [58]   | https://alchemy.run/blog/2026-08-06-beta-70/                                                                                                                | 2026-08-06 |
|  [59]   | https://alchemy.run/blog/2026-10-24-optimizing-distilled/                                                                                                   | 2026-10-24 |
|  [60]   | https://distilled.cloud/                                                                                                                                    | 2026-11-29 |
|  [61]   | https://github.com/alchemy-run/alchemy/issues/1900                                                                                                          | 2026-09-29 |
|  [62]   | https://github.com/alchemy-run/alchemy/issues/2647                                                                                                          | 2026-10-27 |
|  [63]   | https://github.com/alchemy-run/alchemy/issues/747                                                                                                           | 2026-07-06 |
|  [64]   | https://blog.cloudflare.com/automatically-generating-cloudflares-terraform-provider/                                                                        | 2024-09-24 |
|  [65]   | https://developers.cloudflare.com/changelog/post/2025-02-03-terraform-v5-provider/                                                                          | 2025-02-03 |
|  [66]   | https://github.com/cloudflare/terraform-provider-cloudflare/issues/5573                                                                                     | 2025-05-12 |
|  [67]   | https://github.com/cloudflare/terraform-provider-cloudflare/issues/6237                                                                                     | 2026-08-06 |
|  [68]   | https://github.com/cloudflare/terraform-provider-cloudflare/issues/5378                                                                                     | 2025-03-23 |
|  [69]   | https://github.com/cloudflare/terraform-provider-cloudflare/issues/7073                                                                                     | 2026-11-29 |
|  [70]   | https://github.com/cloudflare/tf-migrate                                                                                                                    | 2026-11-29 |
|  [71]   | https://medium.com/alan/how-we-migrated-200-terraform-resources-from-cloudflare-v4-to-v5-a-3-week-labor-ac2922360b93                                        | 2026-01-08 |
|  [72]   | https://www.stainless.com/changelog/terraform-provider-general-availability/                                                                                | 2025-05-06 |
|  [73]   | https://developer.hashicorp.com/terraform/plugin/code-generation/openapi-generator                                                                          | 2026-11-29 |
|  [74]   | https://github.com/hashicorp/terraform-plugin-codegen-openapi/issues/94                                                                                     | 2023-11-20 |
|  [75]   | https://googlecloudplatform.github.io/magic-modules/                                                                                                        | 2026-11-29 |
|  [76]   | https://googlecloudplatform.github.io/magic-modules/develop/add-resource/                                                                                   | 2026-11-29 |
|  [77]   | https://github.com/hashicorp/terraform-provider-google/issues/8206                                                                                          | 2021-01-13 |
|  [78]   | https://github.com/GoogleCloudPlatform/magic-modules/pull/16759                                                                                             | 2026-03-27 |
|  [79]   | https://search.opentofu.org/provider/hashicorp/awscc/latest                                                                                                 | 2026-11-29 |
|  [80]   | https://raw.githubusercontent.com/hashicorp/terraform-provider-awscc/main/internal/provider/all_schemas.hcl                                                 | 2026-11-29 |
|  [81]   | https://github.com/hashicorp/terraform-provider-awscc/issues/42                                                                                             | 2021-07-14 |
|  [82]   | https://github.com/hashicorp/terraform-provider-awscc/issues/1737                                                                                           | 2024-05-22 |
|  [83]   | https://www.speakeasy.com/docs/terraform/customize-terraform/common-troubleshooting                                                                         | 2026-11-29 |
|  [84]   | https://github.com/systeminit/si/issues/8343                                                                                                                | 2026-02-06 |
|  [85]   | https://github.com/systeminit/embrace-ai-presentation/blob/main/talk/full-talk.md                                                                           | 2026-11-29 |
|  [86]   | https://redmonk.com/videos/adam-jacob-ai-maximalist/                                                                                                        | 2026-11-29 |
|  [87]   | https://devsecops.fm/episodes/092-from-system-initiative-to-swamp-agent-native-infra-with-paul-stack/                                                       | 2026-02-20 |
|  [88]   | https://docs.systeminit.com/reference/asset/function                                                                                                        | 2026-11-29 |
|  [89]   | https://awscommunityadria.com/2025/sessions/106-vrbas/                                                                                                      | 2025-09    |
|  [90]   | https://github.com/systeminit/swamp-extensions/tree/main/codegen/designs                                                                                    | 2026-11-29 |
|  [91]   | https://encore.dev/blog/encore-cloud-two                                                                                                                    | 2025-12-16 |
|  [92]   | https://github.com/encoredev/encore/blob/714593ca/docs/platform/infrastructure/configuration.md                                                             | 2026-11-29 |
|  [93]   | https://nitric.io/blog/why-nitric-chose-pulumi                                                                                                              | 2023-10-20 |
|  [94]   | https://nitric.io/docs/providers/terraform                                                                                                                  | 2026-11-29 |
|  [95]   | https://sst.dev/blog/moving-away-from-cdk/                                                                                                                  | 2024-01-29 |
|  [96]   | https://sst.dev/docs/all-providers/                                                                                                                         | 2026-11-29 |
|  [97]   | https://github.com/GoogleCloudPlatform/terraformer                                                                                                          | 2026-03-16 |
|  [98]   | https://github.com/GoogleCloudPlatform/terraformer/issues/2108                                                                                              | 2025-10-21 |
|  [99]   | https://developer.hashicorp.com/terraform/plugin/terraform-plugin-protocol                                                                                  | 2026-11-29 |
|  [100]  | https://archive.pulumi.com/t/32657878/people-who-use-aws-native-provider-cloud-control-extensively                                                          | 2025-11-01 |
|  [101]  | https://github.com/pulumi/pulumi-azure-native/blob/master/docs/runbooks/default-resources.md                                                                | 2026-11-29 |
