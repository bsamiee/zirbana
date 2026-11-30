# [VENDORS_HISTORY]

Outcomes of every project that reached vendor APIs by one of 2 routes, read on 2026-11-29: route A speaks the Terraform or OpenTofu provider protocol (tfplugin5 or tfplugin6 over gRPC) to provider binaries, route B owns a client per vendor generated from the vendor's API specification. Between them sit 2 variants, named apart: linking a Terraform provider's Go code into the host process (Pulumi's static bridge, Upjet's no-fork mode), and running the `terraform` program (Upjet before 2024, cdktf, Nitric's Terraform providers), which Zirbana has ruled out. Counts read from GitHub went through `gh api` (repository metadata, git trees, issue search) and the Pulumi registry API on 2026-11-29; every other fact carries the index of its page in section 11, and a fact with no source stands in section 10.

## [01]-[OUTCOMES]

| [INDEX] | [PROJECT]                   | [ROUTE]                                             |
| :-----: | :-------------------------- | :-------------------------------------------------- |
|  [01]   | Pulumi bridged providers    | Go linking; dynamic bridge is route A               |
|  [02]   | Pulumi `azure-native`       | B, from ARM OpenAPI                                 |
|  [03]   | Pulumi `aws-native`         | B, over Cloud Control                               |
|  [04]   | Pulumi `google-native`      | B, from Google discovery documents                  |
|  [05]   | Crossplane native providers | B, hand-written and ACK code generation             |
|  [06]   | Crossplane Upjet            | `terraform` program, then Go linking                |
|  [07]   | CDK for Terraform           | Bindings generated from TF schemas                  |
|  [08]   | AWS CDK L1                  | B, from CloudFormation registry schemas             |
|  [09]   | Wing                        | CDK for Terraform and AWS CDK targets               |
|  [10]   | Klotho                      | Generated IaC templates                             |
|  [11]   | Alchemy v1                  | B, hand-written `fetch` per resource                |
|  [12]   | Alchemy v2                  | B, one compiler over specs, agent-written resources |
|  [13]   | Cloudflare provider v5      | B inside a TF provider, Stainless                   |
|  [14]   | HashiCorp OpenAPI generator | B inside a TF provider                              |
|  [15]   | Google Magic Modules        | Hand-written YAML per resource                      |
|  [16]   | HashiCorp `awscc`           | B inside a TF provider, Cloud Control               |
|  [17]   | System Initiative           | B, assets from vendor schemas                       |
|  [18]   | Terraformer                 | Route A client of provider binaries                 |
|  [19]   | Encore Cloud                | B, own provisioning over cloud APIs                 |
|  [20]   | Nitric                      | Pulumi bridged; cdktf in preview                    |
|  [21]   | SST v3                      | Pulumi bridged providers                            |

Scale each project reached:

| [INDEX] | [PROJECT]                   | [SCALE]                                                |
| :-----: | :-------------------------- | :----------------------------------------------------- |
|  [01]   | Pulumi bridged providers    | 302 of 367 registry packages                           |
|  [02]   | Pulumi `azure-native`       | 100% of ARM, 1,010 types in 2021                       |
|  [03]   | Pulumi `aws-native`         | Every Cloud Control type                               |
|  [04]   | Pulumi `google-native`      | Every discovery API, per API version                   |
|  [05]   | Crossplane native providers | 178 CRDs for AWS against about 1,000 AWS resources     |
|  [06]   | Crossplane Upjet            | 2,045 CRDs for AWS, 50+ community providers            |
|  [07]   | CDK for Terraform           | Prebuilt bindings per provider, 5 languages            |
|  [08]   | AWS CDK L1                  | Every CloudFormation type                              |
|  [09]   | Wing                        | AWS mature, Azure and GCP in development               |
|  [10]   | Klotho                      | AWS                                                    |
|  [11]   | Alchemy v1                  | Cloudflare, AWS, and others                            |
|  [12]   | Alchemy v2                  | 88 SDK providers; 683 AWS and 230 Cloudflare resources |
|  [13]   | Cloudflare provider v5      | About 400 resources                                    |
|  [14]   | HashiCorp OpenAPI generator | Tech preview                                           |
|  [15]   | Google Magic Modules        | 1,001 YAML resources, 129 hand-written resources       |
|  [16]   | HashiCorp `awscc`           | 1,831 schemas, 64 suppressed                           |
|  [17]   | System Initiative           | All of AWS (Cloud Control) and Azure                   |
|  [18]   | Terraformer                 | Dozens of providers                                    |
|  [19]   | Encore Cloud                | AWS and GCP alone                                      |
|  [20]   | Nitric                      | AWS, GCP, Azure                                        |
|  [21]   | SST v3                      | 150+ Pulumi and Terraform providers                    |

Outcome of each project:

| [INDEX] | [PROJECT]                   | [OUTCOME]                                                   | [SRC]            |
| :-----: | :-------------------------- | :---------------------------------------------------------- | :--------------- |
|  [01]   | Pulumi bridged providers    | Maintained, the default for AWS and GCP                     | [02], [03]       |
|  [02]   | Pulumi `azure-native`       | Succeeded, recommended for every new Azure project          | [04], [16]       |
|  [03]   | Pulumi `aws-native`         | GA 2024, not recommended as first choice, reliability epic  | [11], [12], [13] |
|  [04]   | Pulumi `google-native`      | Paused 2023-11-10, unmaintained 2026-05-11, archived        | [07], [08], [09] |
|  [05]   | Crossplane native providers | Left to 2 volunteers once Upbound moved to Upjet            | [26], [27], [28] |
|  [06]   | Crossplane Upjet            | Maintained, CLI removed 2023-11 to 2024-03                  | [32], [33], [35] |
|  [07]   | CDK for Terraform           | Archived 2025-12-10, no product-market fit                  | [40], [41]       |
|  [08]   | AWS CDK L1                  | Maintained, L2 written by hand above L1                     | [46], [47]       |
|  [09]   | Wing                        | Company closed 2025-04-09 on market                         | [48], [49]       |
|  [10]   | Klotho                      | Sunset 2024-10-24 on market                                 | [51], [52]       |
|  [11]   | Alchemy v1                  | Maintenance; v2 replaced it                                 | [53], [55]       |
|  [12]   | Alchemy v2                  | Beta, 949 issues opened since 2026-04-01                    | [57], [59]       |
|  [13]   | Cloudflare provider v5      | 15% of resources broken at launch, 99 stabilized by 2026-08 | [66], [67]       |
|  [14]   | HashiCorp OpenAPI generator | No release since v0.3.0, 2024-01-19                         | [73]             |
|  [15]   | Google Magic Modules        | Maintained; its DCL generator ended 2026-03-27              | [75], [78]       |
|  [16]   | HashiCorp `awscc`           | Maintained, weekly generation                               | [79], [80]       |
|  [17]   | System Initiative           | Product shut down, archived 2026-02-06                      | [84], [86]       |
|  [18]   | Terraformer                 | Archived 2026-03-16, stuck on Terraform v0.12.31 libraries  | [97], [98]       |
|  [19]   | Encore Cloud                | Maintained, closed source                                   | [91], [92]       |
|  [20]   | Nitric                      | Maintained; cdktf route lost its base                       | [93], [94]       |
|  [21]   | SST v3                      | Maintained, left CDK and CloudFormation in 2024             | [95], [96]       |

## [02]-[PULUMI]

Pulumi took both routes and kept both, so its record is the one direct comparison:
- Registry API lists 367 packages: 302 bridged, 49 native, 6 native components, and 10 components [02]
- Of the bridged packages, 90 are parameterized over `terraform-provider`, and 108 name OpenTofu as their source [02]
- Of the native packages, only `azure-native`, `aws-native`, `kubernetes`, and the archived `google-native` come from a vendor specification [02], [03]
- Rest of the native packages (`command`, `std`, vendor-written ones) are hand-written providers [02], [03]
- Static bridge links each Terraform provider's Go code into the Pulumi provider and never runs the binary [03]
- Dynamic bridge downloads a provider binary and translates Pulumi's gRPC protocol into tfplugin6, which is route A [18], [19]
- Pulumi opened the dynamic bridge on 2024-08-29 because the long tail was out of reach [17]
  - Bridging each provider in its own repository "required a decent amount of up front and ongoing work"
- Early account (2021) [24]:
  - Reinventing the Terraform provider ecosystem would have put Pulumi six or seven years behind
  - Native generation "only works for clouds large enough to publish a usable spec"

Native providers, case by case:
- [01]: `azure-native` [04], [05], [16]
  - Preview 2020-09, default 2021-03-02 at 1,010 types and 210 releases in six months, nightly generation from the spec
  - Docs name it for all new Azure work
- [02]: `azure-native` — Override catalog for spec faults [15]:
  - Default API versions, name clashes, excluded versions, path renames, property defaults
  - Required empty objects, custom diffs, singleton reset states, forced replacements, read parameters
- [03]: `azure-native` — 16 custom resources hold lifecycles the ARM spec cannot express; playbook: "Special cases are expensive to maintain" [01], [15], [101]
- [04]: `aws-native` — Preview 2021-09-30 with Cloud Control, renamed AWS Cloud Control provider at GA 2024-10-01, 1,000+ resources [10], [11]
- [05]: `aws-native` — Docs recommend the bridged AWS provider for new projects and Cloud Control "only when a specific resource is not yet available there" [12]
- [06]: `aws-native` — Epic of 2026-04-24 [13], [14]:
  - Refresh promotes defaults into inputs, patches drag create-only siblings
  - Provider "can feel unpredictable even when the user's program is correct"
- [07]: `google-native` — Preview 2021-04-20 from discovery documents; development paused 2023-11-10, last release v0.32.0 on 2023-11-29 [06], [07]
- [08]: `google-native` — Pulumi's Josh Kodroff, 2026-03-21 [09]:
  - Coverage "is not great"
  - Google's APIs "are not especially RESTful, which makes maintaining a native provider really difficult"
- [09]: `google-native` — Marked unmaintained 2026-05-11 and archived, users sent to the bridged `pulumi-gcp` [08]

Bridge costs Pulumi reports:
- Bridge holds 420 open issues; `pulumi-aws` carries 29 patch files over the upstream Terraform provider, `pulumi-azure` 11 [01]
- Bridge diverged from Terraform core:
  - Create called Diff with a nil prior state where Terraform passes `RawConfig`, `RawState`, and `RawPlan` (2023-03-23) [21]
  - State written by one provider version was read through the next version's schema (2024-02-01) [22]
- Epic of 2024-03-22 rewrote the SDKv2 lifecycle to call `PlanResourceChange` "exactly-as" Terraform [20]
- Rewrite rolled out resource by resource where it fixed significant issues [20]
- `upgrade-provider` exists to cut each bridged upgrade toward zero human steps, 3 manual operations remaining [23]
- Dynamic bridge issues since 2024-12 [01]:
  - Crashes on destroy, a missing or numeric `id`, a panic on dynamic attributes, a provider required `_id` it would not install
  - Provider process left running after `pulumi package gen-sdk`

## [03]-[CROSSPLANE]

- [01]: Native providers — 2020-11: ACK and Azure Service Operator code generators adapted to emit Crossplane resources toward 100% coverage [39]
- [02]: Coverage problem [26]
  - Upbound, 2022-10-31: adoption is "zero or one", users leave if 10% is uncovered
  - Classic AWS provider lacked about 200 of about 1,000 resources
- [03]: Terrajet — Generated CRDs over a controller wrapping the `terraform` program, "support for a resource in a matter of minutes" [25]
- [04]: Upjet — Second generation with configuration for metadata Terraform lacks, and manual implementations beside generated ones (EKS auth) [26]
- [05]: CRD count [28], [29]
  - `provider-aws` installed over 900 CRDs
  - Control planes stayed unresponsive up to an hour, so providers split into families on 2023-06-13
- [06]: CLI cost [28]
  - Design doc: about 600 MB per provider process, 50 MB per `terraform` call at 2 to 3 calls per reconcile, about 300 MB per provider binary process
- [07]: Shared provider binaries [30], [31]
  - Interim mode kept one provider binary per configuration over `TF_REATTACH_PROVIDERS`, restarted after a reuse budget (default 100) against memory leaks
- [08]: No-fork [32]
  - Merged 2023-11-16: CRUD functions called in process from the provider's Go schema, an in-memory state cache in place of workspaces
- [09]: Result — 1,000 IAM attachments: ready in 1 s against 19.55 min, peak memory 421 MiB against 1.79 GiB; nodes from c4.4xlarge to m5.large [33]
- [10]: Upbound's reason — "Terraform CLI was never architected to be used in this continuous reconciliation manner" [33]
- [11]: Last CLI users — `provider-ovh` 2.19.1 (2026-09-03): 106 resources through SDKv2, 70 through the framework, zero through the CLI [34]
- [12]: Today — 2,045 CRDs held in every provider pod's cache cost about 630 MiB until crossplane-runtime v2.4 (2026-08-20) [35]
- [13]: Licensing — Official provider images after 2025-03-25 need a subscription past 12 months; community builds in `crossplane-contrib` stay free [36], [37]

Upjet's own guidance keeps a native provider for a platform with no Terraform provider, custom reconciliation, or performance that Terraform execution cannot meet [38].

## [04]-[CDK_FAMILY]

- [01]: CDK for Terraform — Sunset 2025-12-10: "did not find product-market fit at scale", HashiCorp keeps Terraform core [40]
- [02]: CDK for Terraform — Prebuilt bindings archived the same day, older ones incompatible with `cdktf` past 0.21.0 [41]
- [03]: CDK for Terraform — Binding generation needs about 13 GB for some providers, so the CLI sets a 16 GB Node heap [42]
- [04]: CDK for Terraform — AWS bindings reached over 25,000 classes for one attribute, so a disallow list skips them [43]
- [05]: CDK for Terraform — Python AWS bindings are one 19 MB `__init__.py` that IDEs fail to index; Go users met out-of-memory builds [44], [45]
- [06]: AWS CDK — L1 constructs generated from CloudFormation schemas weekly; L2 constructs hand-written with defaults and grants [46]
- [07]: AWS CDK — `awscdk-service-spec` layers sources and carries about 30 patch files over AWS's own schemas [01], [47]
- [08]: Wing — Platforms `tf-aws`, `tf-azure`, `tf-gcp` over cdktf, and an AWS CDK platform [48]
- [09]: Wing — Closed: developer experience "is not always seen as business-critical", autonomy over cloud services an enterprise problem [49], [50]
- [10]: Wing — Elad Ben-Israel: "I don't think there's a pizza shop that you won't have a Terraform provider at this point" [50]
- [11]: Klotho — Sunset after 3 pivots: "no market for the problem we're trying to solve that sustains a startup" [51]

## [05]-[ALCHEMY]

- [01]: Alchemy v1 resources — Each resource a memoized async function calling the vendor with `fetch`, written by an agent from `.cursorrules` [53], [54]
- [02]: Alchemy v1 limit — Sam Goodwin [55]:
  - Alchemy v1 "threw away one of the most important things of infrastructure as code, which is planning", which limits scale
- [03]: Alchemy v2 SDKs [58]
  - Distilled v1 (2026-08-06): one compiler converts OpenAPI, Smithy, Discovery, ARM, and GraphQL into Smithy, 20 packages and about 45,000 operations
- [04]: Alchemy v2 reason [56]
  - Team of 3: "hand-writing lifecycle code for thousands of cloud resources isn't an option"
  - Alchemy cannot reuse Terraform or Pulumi providers
- [05]: Alchemy v2 Cloudflare — Agent fleets grew 22 resources to 230 in six days [56]
  - Growth came with about 700 live tests and 720 SDK patches in one 101,178-line PR
- [06]: Alchemy v2 patches — 1,087 patched operations over 52% of the SDK [56]
  - 377 error matchers read the message text, since the spec omits the error
- [07]: Alchemy v2 AWS — 206 services, 683 resources, 2,842 bindings, one PR, with an account audit for leaked resources each round [57]
- [08]: Alchemy v2 lesson [56], [60]
  - "code generated from a spec is only as truthful as the spec, and real APIs drift from their specs"
  - Cloudflare's spec is "just blatantly wrong"
- [09]: Alchemy v2 issues [01], [61], [62], [63]
  - 949 issues since 2026-04-01, 666 open
  - Read and drift faults recur: dropped `versionId` reports false drift, saved state differs from read, metadata changes never deployed

## [06]-[TERRAFORM_GENERATION]

Providers generated inside the Terraform ecosystem show what sits between a specification and a working resource:
- [01]: Cloudflare v5 — Hand-written v4 took 3 to 4 pull requests per change and never covered every attribute [64]
- [02]: Cloudflare v5 [64]
  - Terraform needs every value known at apply, so the spec had to name defaults, request-dependent responses, and computed fields
  - Schema quality rose "by an order of magnitude"
- [03]: Cloudflare v5 [65], [72]
  - GA 2025-02-03, a ground-up rewrite with renamed resources and attributes
  - Stainless sold the generator from 2025-05-06
- [04]: Cloudflare v5 [66]
  - 2025-05-12: "unexpectedly high number of issues", about 15% of resources
  - 2025-06-09: "many more issues than we anticipated", unlike every other generated SDK
- [05]: Cloudflare v5 — Perpetual drift after a minor upgrade, a state upgrade broken between 5.18 and 5.19 on state never written by v4 [68], [69]
- [06]: Cloudflare v5 — 99 of about 400 resources stabilized by 2026-08-06; the rest are fixed only once issues recur [67]
- [07]: Cloudflare v5 [01], [70]
  - Migration tool calls v5.29.0 the first version with no known issues
  - 818 issues in 22 months after GA against 564 in the 22 months before
- [08]: Cloudflare v5 — One user's migration: 3 weeks, 240 state removals and 258 imports for 200+ resources [71]
- [09]: HashiCorp — OpenAPI generator maps create and read schemas to attributes and needs a config naming each CRUD operation [73]
- [10]: HashiCorp — `oneOf` and `anyOf` have no form in Terraform's type system, so the generator leaves them unsupported [74]
- [11]: Magic Modules [76]
  - Each resource is a YAML file a person writes
  - Hand-written resources are accepted only when 2 or more CRUD methods would be overridden
- [12]: Magic Modules — 1,442 hand-written Go templates hook into generated resources [01]:
  - 200 custom flatteners, 135 encoders, 106 custom imports, 98 pre-deletes, 22 state migrations
- [13]: Magic Modules [77], [78]
  - DCL with `tpgtools` (2021-01-13) aimed at "a much lower ongoing maintenance cost"
  - Its last 18 resources became hand-written on 2026-03-27
- [14]: `awscc` — Weekly generation from CloudFormation schemas; 64 of 1,831 schemas suppressed because the generator cannot handle them [79], [80]
- [15]: `awscc` — Write-only properties must be copied from prior state on read (2021) and sent as `add` in patches (2024) [81], [82]
- [16]: Speakeasy — Generator reports an impedance mismatch where request and response give one property different types [83]

## [07]-[OWNED_CLIENTS]

- [01]: System Initiative [88]
  - Assets held TypeScript functions (action, refresh, qualification, code generation) in Firecracker, one CRUD set shared by every AWS schema
- [02]: System Initiative [87], [89]
  - AWS assets generated from Cloud Control, gaps filled from CloudFormation schemas
  - Azure from REST specs, Google from discovery documents
- [03]: System Initiative [84], [85], [86]
  - Adam Jacob: rebuilt at least 6 times, "too fundamentally weird"
  - Product off and repository archived 2026-02-06
- [04]: System Initiative [87]
  - Paul Stack: it was extensible "the way anything is if you're willing to write the code yourself"
  - Swamp includes zero models
- [05]: Swamp [90]
  - Generates models from AWS Cloud Control and the OpenAPI specs of Hetzner, DigitalOcean, Cloudflare, Tailscale, Vercel, GCP
  - Hetzner is simplest as its API is uniform
- [06]: Encore Cloud — Provisions in a user's AWS or GCP account through their APIs, PATCH-style compare-and-set, drift-aware, no full sync [91], [92]
- [07]: Nitric [93], [94]
  - Tried cdktf providers, chose Pulumi's for "greater usage, support, and stability"
  - Terraform providers remain a cdktf preview
- [08]: SST — Moved from CDK to Pulumi's bridged Terraform providers to leave CloudFormation's black box and reach Cloudflare and other vendors [95]
- [09]: SST — Faults handled by PRs to Terraform providers, patches, forks, and Pulumi's team [95]
- [10]: Terraformer — Called `ReadResource` and `ImportResourceState` on provider binaries; archived after its pinned Terraform v0.12.31 libraries broke reads [97], [98]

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
- [01]: Breadth comes from Terraform providers: every product needing many vendors ended on them, and Pulumi added route A for the long tail
  - Evidence: 02 bridged share and dynamic bridge; 03 [02]; 07 [07], [08]; 04 [10]
- [02]: Route B succeeds per vendor only where the vendor's API is uniform CRUD (ARM, Kubernetes, Hetzner) and fails where it is not (Google)
  - Evidence: 02 table [01], [08]; 07 [05]
- [03]: Specs give types, never lifecycle: each generator carries a hand layer forever, and Terraform providers are that layer already written
  - Evidence: Section 08; 06 [02], [12], [13]
- [04]: Even vendors generating their own provider from their own spec broke 15% of resources and took 18 months to stabilize a quarter of them
  - Evidence: 06 [04], [06]
- [05]: Route A's cost is one faithful client of Terraform core's semantics, paid once for all vendors
  - Semantics: prior state, raw config, plan then apply, state upgrade
  - Evidence: 02 bridge costs; 07 [10]
- [06]: Process cost decides route A: the `terraform` program per reconcile failed, a long-lived binary per provider configuration held about 300 MB and leaked
  - Evidence: 03 [06], [07], [09]
- [07]: Generated vendor names break users on each regeneration unless a layer of the host absorbs them
  - Evidence: 06 [03], [07], [08]; 02 table [07]
- [08]: Per-vendor bindings generated into consumer languages cost gigabytes and IDE failures
  - Evidence: 04 [03], [04], [05]
- [09]: Projects that ended (cdktf, Wing, Klotho, System Initiative) ended on market fit, never on the vendor route
  - Evidence: 04 [01], [09], [11]; 07 [03]
- [10]: Every project at scale runs 2 routes at once (Pulumi bridged and native, Upjet generated and manual, Magic Modules YAML and hand-written)
  - Evidence: 02; 03 [04]; 06 [11]

What each lesson means for Zirbana:
- [01], [03]: Route A starts with every vendor a company of section 04 of the brief meets
  - Vendor or its community wrote and tested each provider's lifecycle knowledge
  - Route B starts at zero coverage per vendor, the place Crossplane and Alchemy each began
- [02]: Route B's cost differs by vendor, so a route B estimate reads each vendor's spec first
  - DigitalOcean, Cloudflare, Tailscale, and Backblaze are not uniform by assumption
- [05]: Zirbana's route A owes a tfplugin6 and tfplugin5 client in Rust that matches OpenTofu's core
  - Protocol majors set compatibility and minors only add [99]
  - Client matches core on unknown values, `PlanResourceChange` before `ApplyResourceChange`, `UpgradeResourceState`, and private state
  - Each call gets a test against OpenTofu's own behavior
- [06]: Zirbana plans per run, never per reconcile, so a provider binary starts once per provider configuration per run and stops at its end
  - Crossplane lacked that shape
  - Rust cannot link Go, so Crossplane's final in-process fix is out of reach
- [07]: Consumers never see a provider's resource names (`providers` maps typed values)
  - Provider major is therefore absorbed in one `providers` file, pinned and tried live before each upgrade
- [08]: Zirbana generates no per-vendor bindings for consumers, so cdktf's cost does not transfer under either route
- [10]: Zirbana's rule of one form for a shaping choice conflicts with what every project at scale does
  - Each vendor with no Terraform provider is therefore a case the owner rules on

## [10]-[UNRESOLVED]

- Pulumi's statement of why `google-native` paused in 2023: PR #933 carries no reason, and the only stated reason is the 2026-03-21 comment
- Count of `azure-native` resource types today, against 1,010 in 2021: read `bin/metadata-compact.json` of a release
- Memory of a Terraform provider binary run out of process per resource count, apart from Crossplane's pod totals
  - Measure `hashicorp/aws` and `cloudflare/cloudflare` under a tfplugin6 client
- Whether Nitric replaced its cdktf Terraform providers after 2025-12-10: read `nitrictech/nitric` releases since then
- Whether the dynamic bridge's faults are mapping faults or protocol-client faults: read `pulumi/pulumi-terraform-provider` issues #55, #58, #61, #117
- Encore Cloud's provisioning code and its vendor count over time: closed source, no public figure found
- Whether Wing's or Klotho's people named the vendor route among their causes: no statement found beyond market fit
- Third-party counts not used: a review naming twenty `awscc` perpetual-diff issues in October 2026, and an anonymous Pulumi community answer against `aws-native` [100]

## [11]-[SOURCES]

- [01]: 2026-11-29 — `gh api` metadata, git trees, issue lists, and issue search of every repository named
- [02]: 2026-11-29 — <https://api.pulumi.com/api/registry/packages>
- [03]: 2026-11-29 — <https://www.pulumi.com/docs/iac/concepts/providers/>
- [04]: 2021-03-02 — <https://www.pulumi.com/blog/full-coverage-of-azure-resources-with-azure-native/>
- [05]: 2021-04-20 — <https://www.pulumi.com/blog/pulumiup-native-providers/>
- [06]: 2021-04-20 — <https://www.pulumi.com/blog/pulumiup-google-native-provider/>
- [07]: 2023-11-10 — <https://github.com/pulumi/pulumi-google-native/pull/933>
- [08]: 2026-05-11 — <https://github.com/pulumi/pulumi-google-native/issues/1247>
- [09]: 2026-03-21 — <https://github.com/pulumi/docs/issues/17741>
- [10]: 2021-09-30 — <https://www.pulumi.com/blog/announcing-aws-native/>
- [11]: 2024-10-01 — <https://www.pulumi.com/blog/pulumi-aws-cloudcontrol-provider/>
- [12]: 2026-11-29 — <https://www.pulumi.com/docs/iac/guides/clouds/aws/providers/>
- [13]: 2026-04-24 — <https://github.com/pulumi/pulumi-aws-native/issues/2942>
- [14]: 2026-04-24 — <https://github.com/pulumi/pulumi-aws-native/issues/2944>
- [15]: 2024-10-16 — <https://github.com/pulumi/pulumi-azure-native/blob/master/playbooks/customizing-resources.md>
- [16]: 2026-11-29 — <https://www.pulumi.com/docs/iac/guides/clouds/azure/>
- [17]: 2024-08-29 — <https://www.pulumi.com/blog/any-terraform-provider/>
- [18]: 2026-11-29 — <https://pkg.go.dev/github.com/pulumi/pulumi-terraform-bridge/v3/dynamic>
- [19]: 2026-08-04 — <https://www.pulumi.com/blog/terraforms-data-model-on-pulumis-engine/>
- [20]: 2024-03-22 — <https://github.com/pulumi/pulumi-terraform-bridge/issues/1785>
- [21]: 2023-03-23 — <https://github.com/pulumi/pulumi-terraform-bridge/issues/911>
- [22]: 2024-02-01 — <https://github.com/pulumi/pulumi-terraform-bridge/issues/1667>
- [23]: 2026-11-29 — <https://github.com/pulumi/upgrade-provider>
- [24]: 2021-03-11 — <https://devsecops.fm/episodes/025-all-the-things-you-wanted-to-know-about-pulumi-explained/>
- [25]: 2026-11-29 — <https://github.com/crossplane/crossplane/blob/master/design/design-doc-provider-strategy.md>
- [26]: 2022-10-31 — <https://www.upbound.io/blog/first-official-providers>
- [27]: 2023-12-19 — <https://github.com/crossplane-contrib/provider-aws/issues/1954>
- [28]: 2026-11-29 — <https://github.com/crossplane/crossplane/blob/master/design/design-doc-smaller-providers.md>
- [29]: 2023-06-13 — <https://blog.crossplane.io/crd-scaling-provider-families/>
- [30]: 2026-11-29 — <https://github.com/crossplane/upjet/blob/v0.10.0/docs/sizing-guide.md>
- [31]: 2023-04-17 — <https://github.com/crossplane/upjet/issues/192>
- [32]: 2023-11-16 — <https://github.com/crossplane/upjet/pull/294>
- [33]: 2024-03-14 — <https://blog.crossplane.io/new-providers-for-crossplane-donated-by-upbound-bring-up-to-4x-cost-savings/>
- [34]: 2026-09-03 — <https://edixos.com/en/blog/provider-ovh-2-19-1/>
- [35]: 2026-10-08 — <https://blog.crossplane.io/cutting-provider-memory-by-80-crossplane-runtime-v2-4-and-client-caching/>
- [36]: 2025-02-25 — <https://www.upbound.io/blog/an-update-on-upbounds-official-providers>
- [37]: 2025-10-14 — <https://docs.upbound.io/manuals/packages/policies/>
- [38]: 2026-11-29 — <https://github.com/crossplane/upjet/blob/main/README.md>
- [39]: 2020-11-17 — [blog.crossplane.io: accelerating Crossplane provider coverage with ACK and Azure code generation][crossplane-ack]
- [40]: 2025-12-10 — <https://github.com/hashicorp/terraform-cdk>
- [41]: 2025-12-10 — <https://github.com/cdktf/cdktf-provider-aws/commit/bb5c0d73a105dd925ac781d3671e59b932e10ab0>
- [42]: 2026-11-29 — <https://github.com/hashicorp/terraform-cdk/blob/main/packages/%40cdktf/provider-generator/lib/get/constructs-maker.ts>
- [43]: 2026-11-29 — <https://github.com/hashicorp/terraform-cdk/pull/2932>
- [44]: 2026-11-29 — <https://github.com/aws/jsii/issues/2436>
- [45]: 2026-11-29 — <https://github.com/hashicorp/terraform-cdk/issues/2160>
- [46]: 2026-11-29 — <https://docs.aws.amazon.com/cdk/v2/guide/constructs.html>
- [47]: 2026-11-29 — <https://github.com/cdklabs/awscdk-service-spec>
- [48]: 2026-11-29 — <https://github.com/winglang/wing/blob/main/docs/api/02-cli-user-manual.md>
- [49]: 2025-04-09 — <https://www.linkedin.com/posts/hackingonstuff_after-an-amazing-ride-weve-made-the-tough-activity-7315622240585179137-LQK5>
- [50]: 2025-09-24 — <https://packetpushers.net/podcasts/day-two-devops/d2do283-lessons-learned-when-a-startup-doesnt-take-wing/>
- [51]: 2024-10-24 — <https://www.linkedin.com/posts/alashiban_after-1000-user-conversations-over-the-past-activity-7255287013325590528-3XEM>
- [52]: 2026-11-29 — <https://klo.dev/>
- [53]: 2026-11-29 — <https://v1.alchemy.run/guides/custom-resources/>
- [54]: 2025-07-01 — <https://v1.alchemy.run/blog/2025-07-01-how-alchemy-is-different/>
- [55]: 2026-05-11 — <https://www.youtube.com/watch?v=MtKHzAH6uXM>
- [56]: 2026-07-02 — <https://alchemy.run/blog/2026-07-02-cloudflare-resource-factory/>
- [57]: 2026-07-22 — <https://alchemy.run/blog/2026-07-22-beta-64/>
- [58]: 2026-08-06 — <https://alchemy.run/blog/2026-08-06-beta-70/>
- [59]: 2026-10-24 — <https://alchemy.run/blog/2026-10-24-optimizing-distilled/>
- [60]: 2026-11-29 — <https://distilled.cloud/>
- [61]: 2026-09-29 — <https://github.com/alchemy-run/alchemy/issues/1900>
- [62]: 2026-10-27 — <https://github.com/alchemy-run/alchemy/issues/2647>
- [63]: 2026-07-06 — <https://github.com/alchemy-run/alchemy/issues/747>
- [64]: 2024-09-24 — <https://blog.cloudflare.com/automatically-generating-cloudflares-terraform-provider/>
- [65]: 2025-02-03 — <https://developers.cloudflare.com/changelog/post/2025-02-03-terraform-v5-provider/>
- [66]: 2025-05-12 — <https://github.com/cloudflare/terraform-provider-cloudflare/issues/5573>
- [67]: 2026-08-06 — <https://github.com/cloudflare/terraform-provider-cloudflare/issues/6237>
- [68]: 2025-03-23 — <https://github.com/cloudflare/terraform-provider-cloudflare/issues/5378>
- [69]: 2026-11-29 — <https://github.com/cloudflare/terraform-provider-cloudflare/issues/7073>
- [70]: 2026-11-29 — <https://github.com/cloudflare/tf-migrate>
- [71]: 2026-01-08 — <https://medium.com/alan/how-we-migrated-200-terraform-resources-from-cloudflare-v4-to-v5-a-3-week-labor-ac2922360b93>
- [72]: 2025-05-06 — <https://www.stainless.com/changelog/terraform-provider-general-availability/>
- [73]: 2026-11-29 — <https://developer.hashicorp.com/terraform/plugin/code-generation/openapi-generator>
- [74]: 2023-11-20 — <https://github.com/hashicorp/terraform-plugin-codegen-openapi/issues/94>
- [75]: 2026-11-29 — <https://googlecloudplatform.github.io/magic-modules/>
- [76]: 2026-11-29 — <https://googlecloudplatform.github.io/magic-modules/develop/add-resource/>
- [77]: 2021-01-13 — <https://github.com/hashicorp/terraform-provider-google/issues/8206>
- [78]: 2026-03-27 — <https://github.com/GoogleCloudPlatform/magic-modules/pull/16759>
- [79]: 2026-11-29 — <https://search.opentofu.org/provider/hashicorp/awscc/latest>
- [80]: 2026-11-29 — <https://raw.githubusercontent.com/hashicorp/terraform-provider-awscc/main/internal/provider/all_schemas.hcl>
- [81]: 2021-07-14 — <https://github.com/hashicorp/terraform-provider-awscc/issues/42>
- [82]: 2024-05-22 — <https://github.com/hashicorp/terraform-provider-awscc/issues/1737>
- [83]: 2026-11-29 — <https://www.speakeasy.com/docs/terraform/customize-terraform/common-troubleshooting>
- [84]: 2026-02-06 — <https://github.com/systeminit/si/issues/8343>
- [85]: 2026-11-29 — <https://github.com/systeminit/embrace-ai-presentation/blob/main/talk/full-talk.md>
- [86]: 2026-11-29 — <https://redmonk.com/videos/adam-jacob-ai-maximalist/>
- [87]: 2026-02-20 — <https://devsecops.fm/episodes/092-from-system-initiative-to-swamp-agent-native-infra-with-paul-stack/>
- [88]: 2026-11-29 — <https://docs.systeminit.com/reference/asset/function>
- [89]: 2025-09 — <https://awscommunityadria.com/2025/sessions/106-vrbas/>
- [90]: 2026-11-29 — <https://github.com/systeminit/swamp-extensions/tree/main/codegen/designs>
- [91]: 2025-12-16 — [encore.dev blog: Encore Cloud post][encore-cloud]
- [92]: 2026-11-29 — <https://github.com/encoredev/encore/blob/714593ca/docs/platform/infrastructure/configuration.md>
- [93]: 2023-10-20 — <https://nitric.io/blog/why-nitric-chose-pulumi>
- [94]: 2026-11-29 — <https://nitric.io/docs/providers/terraform>
- [95]: 2024-01-29 — <https://sst.dev/blog/moving-away-from-cdk/>
- [96]: 2026-11-29 — <https://sst.dev/docs/all-providers/>
- [97]: 2026-03-16 — <https://github.com/GoogleCloudPlatform/terraformer>
- [98]: 2025-10-21 — <https://github.com/GoogleCloudPlatform/terraformer/issues/2108>
- [99]: 2026-11-29 — <https://developer.hashicorp.com/terraform/plugin/terraform-plugin-protocol>
- [100]: 2025-11-01 — <https://archive.pulumi.com/t/32657878/people-who-use-aws-native-provider-cloud-control-extensively>
- [101]: 2026-11-29 — <https://github.com/pulumi/pulumi-azure-native/blob/master/docs/runbooks/default-resources.md>

[crossplane-ack]: https://blog.crossplane.io/accelerating-crossplane-provider-coverage-with-ack-and-azure-code-generation-towards-100-percent-coverage-of-all-cloud-services/
[encore-cloud]: https://encore.dev/blog/encore-cloud-two
