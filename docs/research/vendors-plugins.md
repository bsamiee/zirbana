# [VENDORS_PLUGINS]

Route (A) for reaching vendor APIs: the engine speaks the Terraform and OpenTofu provider plugin protocol to provider binaries itself, with Zirbana's planner, state, and drift on top, and no `tofu` process. Sources were read on 2026-11-29 from shallow clones at each project's newest tag (`opentofu/opentofu` v1.13.10, `hashicorp/terraform` v1.17.2, `hashicorp/terraform-plugin-go` v0.31.0, `hashicorp/go-plugin` v1.8.0, `zclconf/go-cty` v1.17.0, `pulumi/pulumi-terraform-bridge` v3.143.0, `pulumi/pulumi-terraform-provider` v1.5.1, `crossplane/upjet` v2.5.1, `pleme-io/magma` and `aneoconsulting/tf-provider` at `main`), from the registries' live APIs, and from the dated pages of section 08. A probe ran `hashicorp/random` v3.9.1 (darwin arm64) through the handshake by hand, and its downloads were deleted afterwards.

## [01]-[PROTOCOL]

### [01.1]-[VERSIONS]

| [INDEX] | [FILE]                                                        | [VERSION] | [LICENSE] | [RPCS] | [HOLDS]                                                 |
| :-----: | :------------------------------------------------------------ | :-------: | :-------- | :----: | :------------------------------------------------------ |
|  [01]   | `hashicorp/terraform` `docs/plugin-protocol/tfplugin6.proto`  |   6.11    | MPL-2.0   |   36   | Newest: computed blocks, `store_planned_private`        |
|  [02]   | `hashicorp/terraform` `docs/plugin-protocol/tfplugin5.proto`  |   5.10    | MPL-2.0   |   32   | Same text as OpenTofu's 5.10 but for `go_package`       |
|  [03]   | `opentofu/opentofu` `docs/plugin-protocol/tfplugin6.10.proto` |   6.10    | MPL-2.0   |   36   | 6.11 less `Block.computed`, two capabilities, one field |
|  [04]   | `opentofu/opentofu` `docs/plugin-protocol/tfplugin5.10.proto` |   5.10    | MPL-2.0   |   32   | One immutable file per minor version, 5.0 to 5.10       |
|  [05]   | `terraform-plugin-go` `tfprotov6/internal/tfplugin6/*.proto`  |   6.11    | MPL-2.0   |   36   | Header says 6.11 yet lacks every 6.11 field of row [01] |

- Terraform core is BUSL-1.1 (`hashicorp/terraform` `LICENSE`), while `docs/plugin-protocol` carries its own MPL-2.0 `LICENSE`, so the protocol files are free of the core's terms
- `.proto` files are immutable once a release tag holds them; minor versions add optional features that implementations detect, and a major version is a new package (`tfplugin5`, `tfplugin6`) that the handshake negotiates (`docs/plugin-protocol/README.md` of both repositories)
- Both cores accept protocols 5 and 6 (`internal/plugin/plugin.go` `VersionedPlugins` of Terraform, `internal/plugin/plugin.go` of OpenTofu), and a provider serving 5 alone is common: 13 of the 14 providers in section 04.3 serve 5
- Terraform's 6.11 additions (`Schema.Block.computed`, `ClientCapabilities.store_planned_private` and `computed_blocks_allowed`, `PlanResourceChange.Request.planned_private`) appear in no released provider SDK, since `terraform-plugin-go` v0.31.0 holds none of them

### [01.2]-[HANDSHAKE]

`hashicorp/go-plugin` starts and reaches a provider, and every provider SDK serves through it (`go-plugin/server.go`, `client.go`, `mtls.go`, `grpc_server.go`):
- Host sets `TF_PLUGIN_MAGIC_COOKIE=d602bf8f470bc67ca7faa0386276bbdd4330efaf76d1a219cb4d6991ca9872b2` (`opentofu/internal/plugin/serve.go`); without it the binary prints "This binary is a plugin" to stderr and exits 1, which the probe showed
- Host sets `PLUGIN_PROTOCOL_VERSIONS=5,6`, and the server picks the newest version it shares, or its own default when none matches: given `6` alone, `hashicorp/random` still answered `5`, so the host must check the version it receives
- Optional variables: `PLUGIN_MIN_PORT` and `PLUGIN_MAX_PORT` (TCP on Windows), `PLUGIN_UNIX_SOCKET_DIR` and `PLUGIN_UNIX_SOCKET_GROUP` (socket placement), `PLUGIN_MULTIPLEX_GRPC` (adds a seventh handshake field)
- Server prints one stdout line `CORE|APP|NETWORK|ADDRESS|PROTOCOL|CERT`; the probe read `1|5|unix|/var/folders/<dir>/T/plugin<n>|grpc|`, a Unix socket under the temporary directory, with an empty certificate field
- Empty certificate field means plaintext HTTP/2 over the socket: go-plugin serves TLS only when `PLUGIN_CLIENT_CERT` is set, and OpenTofu turns it off by `TF_DISABLE_PLUGIN_TLS` (`internal/command/meta_providers.go`)
- AutoMTLS: host puts its own certificate in `PLUGIN_CLIENT_CERT` as raw PEM, and the server answers with base64 (raw standard alphabet, no padding) DER of a fresh self-signed certificate in field six, which the probe decoded as ECDSA P-521, `ecdsa-with-SHA512`, `CA:TRUE`, `DNS:localhost`, `O=HashiCorp`, valid 30 years (`mtls.go` `generateCert`)
- Client waits 1 minute for the line by default (`ClientConfig.StartTimeout`)
- Server registers, beside the provider service: `grpc.health.v1.Health` with service name `plugin`, server reflection, `plugin.GRPCBroker` (`StartStream`, bidirectional, for callbacks no provider RPC uses), `plugin.GRPCController` (`Shutdown`), and `plugin.GRPCStdio` (`StreamStdio`, the provider's redirected stdout and stderr, readable once)
- Provider logs leave on stderr as hclog JSON lines, the probe's first being `{"@level":"debug","@message":"plugin address",...}`
- Hosts end a provider with `GRPCController.Shutdown` after `StopProvider` cancels running calls (`grpc_client.go` `Close`)
- No RPC names a provider configuration, so one process serves one `ConfigureProvider` call, and a second configuration (another account or region) is a second process

### [01.3]-[RPCS]

`tfplugin6.Provider` at 6.11, with what OpenTofu v1.13.10 and Terraform v1.17.2 call (`internal/plugin6/grpc_provider.go` of each):

| [INDEX] | [RPC]                                                | [HOST_DUTY]                                                      | [TOFU] | [TF] |
| :-----: | :--------------------------------------------------- | :--------------------------------------------------------------- | :----: | :--: |
|  [01]   | `GetProviderSchema`                                  | Every schema, functions, capabilities; once per binary version   |  Yes   | Yes  |
|  [02]   | `GetMetadata`                                        | Type names alone, for `get_provider_schema_optional` providers   |   No   |  No  |
|  [03]   | `ValidateProviderConfig`                             | Check provider configuration before configure                    |  Yes   | Yes  |
|  [04]   | `ConfigureProvider`                                  | Credentials and settings; first call after validation            |  Yes   | Yes  |
|  [05]   | `ValidateResourceConfig`                             | Check one resource's configuration                               |  Yes   | Yes  |
|  [06]   | `UpgradeResourceState`                               | Every stored state, on every read, before any other call on it   |  Yes   | Yes  |
|  [07]   | `ReadResource`                                       | Refresh and drift; null `new_state` means the object is gone     |  Yes   | Yes  |
|  [08]   | `PlanResourceChange`                                 | Planned state and `requires_replace` paths from prior and config |  Yes   | Yes  |
|  [09]   | `ApplyResourceChange`                                | Create, update, delete (null planned state)                      |  Yes   | Yes  |
|  [10]   | `ImportResourceState`                                | Id or identity to one or more objects, each then read            |  Yes   | Yes  |
|  [11]   | `MoveResourceState`                                  | State of one resource type moved to another type or provider     |  Yes   | Yes  |
|  [12]   | `GetResourceIdentitySchemas`                         | Identity attributes per type, with `required_for_import`         |  Yes   | Yes  |
|  [13]   | `UpgradeResourceIdentity`                            | Stored identity to the current identity version                  |  Yes   | Yes  |
|  [14]   | `ValidateDataResourceConfig`, `ReadDataSource`       | Data sources                                                     |  Yes   | Yes  |
|  [15]   | `Validate`/`Open`/`Renew`/`CloseEphemeralResource`   | Ephemeral values never written to state                          |  Yes   | Yes  |
|  [16]   | `GetFunctions`, `CallFunction`                       | Provider-defined pure functions                                  |  Yes   | Yes  |
|  [17]   | `GenerateResourceConfig`                             | Configuration from an imported state                             |   No   | Yes  |
|  [18]   | `ListResource`, `ValidateListResourceConfig`         | Streams existing objects of a type, for bulk discovery           |   No   | Yes  |
|  [19]   | `PlanAction`, `InvokeAction`, `ValidateActionConfig` | Provider actions (Terraform 1.14 `action` blocks)                |   No   | Yes  |
|  [20]   | State store RPCs (7)                                 | Provider-held state with locks                                   |   No   | Yes  |
|  [21]   | `StopProvider`                                       | Cancel running calls                                             |  Yes   | Yes  |

Capabilities and features the host states or reads:
- `ClientCapabilities.deferral_allowed` lets a provider answer `Deferred` (`RESOURCE_CONFIG_UNKNOWN`, `PROVIDER_CONFIG_UNKNOWN`, `ABSENT_PREREQ`) in place of a plan; Terraform sets it in Stacks and behind its experimental `-allow-deferral` (`internal/command/arguments/extended.go`), and OpenTofu never does
- `ClientCapabilities.write_only_attributes_allowed` is the one capability OpenTofu sends; write-only attributes (`Schema.Attribute.write_only`) reach the provider in config and must be null in every state and plan the host stores
- `ServerCapabilities.plan_destroy` asks for a `PlanResourceChange` before a delete, and `get_provider_schema_optional` lets the host reuse a cached schema
- `Schema.Attribute.sensitive` is schema data alone: no value on the wire carries a mark, so the host derives secrecy from the schema
- `private` bytes come back from plan, apply, read, and import, and the host stores them beside the state and returns them on the next call; SDKv2 keeps timeouts and schema version there
- `legacy_type_system` in plan and apply answers marks SDKv2 providers, whose plans core accepts even when they break planned-value rules (`internal/tofu/node_resource_abstract_instance.go`)
- Resource timeouts are no protocol feature: SDKv2 adds a `timeouts` block to each resource's schema that has timeouts (`helper/schema/core_schema.go` v2.41.1), set like any configuration, so the host's gRPC calls carry no deadline shorter than that block's value
- OpenTofu raises the receive bound of `GetProviderSchema` to 64 MiB, providers send up to 256 MiB (`tf6server/server.go`), and tonic's default decoding bound is 4 MiB, so the client sets `max_decoding_message_size`

### [01.4]-[VALUES]

`DynamicValue` holds `msgpack` or `json` bytes typed by the schema (`docs/plugin-protocol/object-wire-format.md`):
- Types travel as JSON type constraints: `"string"`, `"number"`, `"bool"`, `["list",T]`, `["set",T]`, `["map",T]`, `["object",{...}]`, `["tuple",[...]]`, `"dynamic"`
- Numbers are a MessagePack integer, float, or decimal string wider than 64-bit float
- `"dynamic"` is a two-element array: JSON type bytes, then the value
- Nested blocks: `SINGLE` is one block value or nil, `LIST` an ordered array, `SET` an unordered array, `MAP` a map keyed by label, `GROUP` like `SINGLE` with a synthesized block when absent
- Unknown values are MessagePack extensions: code 0 with its body ignored, or code 12 with a refinement map (1 not null, 2 string prefix, 3 and 4 number bounds, 5 and 6 collection length bounds); a refined unknown keeps at least one key, an unrefined one uses code 0, and a reader treats any extension code as unknown (`go-cty/cty/msgpack/unknown.go`)
- Refinements a provider plans must hold in its applied state
- Hosts send MessagePack; JSON is the form of `RawState.json` in `UpgradeResourceState`, written in the schema of the provider version that stored it
- Sets compare by element value, so a reorder of set elements is no change

### [01.5]-[CORE_RULES]

Behavior a provider expects from core, which any host without Terraform core must reproduce (`opentofu/internal/plans/objchange`, 1,742 lines without tests, and `internal/tofu/node_resource_abstract_instance.go`):

| [INDEX] | [RULE]                   | [OWNER_IN_OPENTOFU]                      | [MEANING]                                                           |
| :-----: | :----------------------- | :--------------------------------------- | :------------------------------------------------------------------ |
|  [01]   | Proposed new state       | `objchange.ProposedNew`                  | Config merged over prior: computed attributes left null keep prior  |
|  [02]   | Plan validity            | `objchange.AssertPlanValid`              | Planned values match config where config is known                   |
|  [03]   | Apply consistency        | `objchange.AssertObjectCompatible`       | Applied state matches every known planned value                     |
|  [04]   | Legacy SDK normalization | `objchange.NormalizeObjectFromLegacySDK` | Null and empty collections and blocks made consistent               |
|  [05]   | Ignored changes          | `processIgnoreChanges`                   | Ignored paths take prior values before planning and after           |
|  [06]   | Replace                  | `requires_replace` handling              | Paths in the answer force delete and create, in configured order    |
|  [07]   | Upgrade on read          | `upgrade_resource_state.go`              | Removed attributes stripped, then the provider upgrades every state |
|  [08]   | Import then read         | `node_resource_plan_instance.go`         | Each imported object is read before it enters state                 |
|  [09]   | Sensitive marks          | `Block.ValueMarks`                       | Marks from schema on every planned and stored value                 |
|  [10]   | Write-only nullification | Plan and apply paths                     | Write-only values reach the provider and never state                |

- Legacy-type-system providers break rows [02] and [03] in practice, and core logs those breaks as warnings, so a host refusing them refuses most SDKv2 providers
- Every non-Terraform host copies row [01]: Pulumi copies OpenTofu v1.11.4's `objchange` by `go generate` (`pkg/vendored/generate.go`), and Upjet adapts Terraform v1.5.5's into `pkg/controller/proposed_state.go`

## [02]-[PULUMI]

### [02.1]-[LAYERS]

| [INDEX] | [MODE]       | [ENTRY]                                 | [HOW_IT_REACHES_THE_PROVIDER]                                          |
| :-----: | :----------- | :-------------------------------------- | :--------------------------------------------------------------------- |
|  [01]   | Static SDKv2 | `pkg/tfbridge`, `pkg/tfshim/sdk-v2`     | Provider's Go code linked in, SDK internals reached by `//go:linkname` |
|  [02]   | Static PF    | `pkg/pf/tfbridge`, `pkg/tfshim/schema`  | Linked `tfprotov6.ProviderServer`, in process                          |
|  [03]   | Muxed        | `pkg/x/muxer`                           | SDKv2 and PF resources of one provider under one Pulumi provider       |
|  [04]   | Dynamic      | `dynamic/`, `pulumi-terraform-provider` | Downloaded binary, go-plugin client, protocol 5 or 6 out of process    |

- Dynamic mode is "Any Terraform Provider": `pulumi package add terraform-provider <ns>/<name> [version]` (Pulumi 3.147.0 or later) generates a local SDK and records two pinned versions, the bridge's and the provider's
- Dynamic mode resolves from `registry.opentofu.org` by default, caches binaries under `$PULUMI_HOME/dynamic_tf_plugins`, and starts them through copied OpenTofu internals (`getproviders`, `providercache`, `plugin`) with go-plugin's handshake (`dynamic/internal/shim/run/loader.go`)
- Protocol 5 servers become protocol 6 through `tf5to6server.UpgradeServer` of `terraform-plugin-mux`, so the bridge handles one protocol
- Dynamic mode is 2,288 lines of Go at its README's count, since every lifecycle call goes through the PF bridge of row [02]
- Dynamic mode writes full documentation only when given a local upstream repository (`dynamic/main.go`), since SDKv2 schemas hold few descriptions and Pulumi reads docs from each provider's Markdown (`pkg/tfgen/docs.go`)
- Bridge rebuilds its own Go stubs of `tfplugin5` and `tfplugin6` to avoid Go's "proto already registered" panic (`pkg/vendored/README.md`)

### [02.2]-[MAPPING]

| [INDEX] | [CONCERN] | [PULUMI_FORM]                                                                                              |
| :-----: | :-------- | :--------------------------------------------------------------------------------------------------------- |
|  [01]   | State     | Pulumi-shaped properties (camelCase, flattened `MaxItems=1`), with schema version and private in `__meta`  |
|  [02]   | Diff      | `PlanResourceChange` called inside Pulumi's `Diff`, its planned state compared at Pulumi's level           |
|  [03]   | Replace   | `requires_replace` paths to top-level replace keys; `DeleteBeforeReplace` set per resource by hand         |
|  [04]   | Import    | `ImportResourceState` then read; more than one imported object is refused (`pf/tfbridge/provider_read.go`) |
|  [05]   | Ids       | Every resource needs a string `id`; PF resources without one need a hand-written `ComputeID`               |
|  [06]   | Secrets   | Sensitive attributes become Pulumi secrets; write-only attributes became secrets too                       |
|  [07]   | Unknowns  | SDKv1-era sentinel string `74D93920-ED26-11E3-AC10-0800200C9A66` inside values (`pkg/tfbridge/schema.go`)  |
|  [08]   | Timeouts  | Pulumi's custom timeouts written into the `timeouts` block (`pkg/tfbridge/provider.go` `DecodeTimeouts`)   |

### [02.3]-[BREAKAGES]

What broke for Pulumi, each a cost of fitting Terraform's model into another engine's shape:

| [INDEX] | [AREA]            | [EVIDENCE]                                     | [FACT]                                                                                       |
| :-----: | :---------------- | :--------------------------------------------- | :------------------------------------------------------------------------------------------- |
|  [01]   | Diff fidelity     | Bridge #1504, #1895                            | Detailed diff guessed from flatmap `InstanceDiff` keys, wrong for set paths                  |
|  [02]   | Lifecycle rewrite | Bridge #1785, 2024-03 to 2024-09               | SDKv2 path rewritten as `PlanResourceChange`, as core runs it; old path panicked providers   |
|  [03]   | Previews          | Bridge #2598, default by #2987, 2025-04        | Accurate previews from the provider's planned state, rolled out per provider tier            |
|  [04]   | Replace preview   | Bridge #2660, open since 2024-11-22            | Computed attributes of a replaced resource not shown unknown                                 |
|  [05]   | Flattening        | Bridge #2979, #2914                            | `MaxItems=1` flattening breaks when a provider changes `MaxItems`                            |
|  [06]   | Stored state      | Bridge #1667                                   | State rebuilt from Pulumi's shape distorts `RawState`, giving wrong replace plans            |
|  [07]   | Upgrades          | `pulumi-cloudflare` #1156, #1497 (2026-02-18)  | Schema-version resets of an SDKv2 to PF move refused; `UpgradeResourceState` failures        |
|  [08]   | Moves             | Bridge #3388                                   | Type migrations call `UpgradeResourceState` in place of `MoveResourceState`                  |
|  [09]   | Import version    | `axiomhq/terraform-provider-axiom` #98         | Imported state tagged version 0 then upgraded, which providers did not expect                |
|  [10]   | Write-only        | Bridge #2938, #3201 (open), #3306 (2026-01-21) | Suppressed first, then stored encrypted against the contract, refused in dynamic mode        |
|  [11]   | Ephemeral         | Bridge #3231, open since 2025-11-03            | Ephemeral resources unsupported                                                              |
|  [12]   | Secrets           | Bridge #1028, #1051 (open), #3284              | Secret bits lost through properties and functions, and sensitivity lost from marshalled info |

## [03]-[OTHER_HOSTS]

| [INDEX] | [HOST]                           | [LANGUAGE] | [FORM]                                                       | [STATE]                                    |
| :-----: | :------------------------------- | :--------- | :----------------------------------------------------------- | :----------------------------------------- |
|  [01]   | OpenTofu                         | Go         | Reference host; all core rules of section 01.5               | MPL-2.0, v1.13.10, 2026-11-23              |
|  [02]   | Terraform                        | Go         | Protocol owner; newest RPCs                                  | BUSL-1.1, v1.17.2, 2026-11-11              |
|  [03]   | Upjet                            | Go         | Generates Crossplane providers from `providers schema -json` | Apache-2.0, v2.5.1, 2026-09-30             |
|  [04]   | `terraform-exec`                 | Go         | Drives the CLI, context alone                                | MPL-2.0, v0.26.0, 2026-10-30               |
|  [05]   | `pleme-io/magma`                 | Rust       | Host with `magma-protocol`, `magma-plugin`, `magma-cty`      | MIT, 0.1.47, one star, created 2026-05-18  |
|  [06]   | `aneoconsulting/tf-provider`     | Rust       | Provider side (`tfplugin6` server), no host                  | 0.2.2 on crates.io 2024-07-20, `main` 2026 |
|  [07]   | `grr-plugin`                     | Rust       | Plugin side of go-plugin, for Rust plugins of Go hosts       | 0.3.1, 2026-11-11                          |
|  [08]   | `tf-bindgen`, `tfschema-bindgen` | Rust       | Rust from `providers schema -json`                           | 0.1.0 2023, 0.1.5 2021, stale              |

Upjet:
- Modes per resource: `terraform` CLI processes (legacy), SDKv2 code linked in process, and Plugin Framework servers linked in process over `tfprotov6` (`pkg/controller/external_tfpluginsdk.go`, `external_tfpluginfw.go`)
- In-process mode (#294, 2023-11-16) dropped CLI forks and holds an in-memory state cache, about 200 MB at 10,000 managed resources by its pull request
- Not-found detection matches diagnostic text per provider (`IsNotFoundDiagnosticFn`, "Missing Resource Identity After Read")
- `provider-upjet-alibabacloud`'s in-process release shrank images from 214 MB to 87 MB and fixed empty optional collections reading as unknown after import or restart
- Upjet's in-process modes link provider Go code, so none of them serve a Rust engine

`pleme-io/magma` shows the Rust pieces and their traps:
- `magma-protocol` compiles vendored `tfplugin5.proto` and `tfplugin6.proto` by `tonic-build` 0.13 with `protoc` from `PATH` or `protoc-bin-vendored`, a release behind the workspace's tonic 0.14.9 and prost 0.14.6
- `magma-plugin` serves plaintext by default and offers AutoMTLS through a verifier that accepts every handshake signature unchecked, since `ring` has no P-521
- `magma-plugin` base64-encodes the PEM it puts in `PLUGIN_CLIENT_CERT`, where go-plugin reads raw PEM (`server.go` `AppendCertsFromPEM`), so its mTLS path cannot work
- Neither magma nor `tf-provider` is a dependency to take: one is an unreviewed single-author project on older tonic, the other serves the wrong side

## [04]-[DISTRIBUTION]

### [04.1]-[REGISTRY]

Provider registry protocol (`opentofu/website/docs/internals/provider-registry-protocol.mdx`):
- Discovery: `GET https://<host>/.well-known/terraform.json` names `providers.v1`; both `registry.opentofu.org` and `registry.terraform.io` answered `/v1/providers/`
- Versions: `GET <base><namespace>/<type>/versions` lists each version with `protocols` (`MAJOR.MINOR`, highest minor per major) and `platforms` (`os`, `arch`)
- Package: `GET <base><namespace>/<type>/<version>/download/<os>/<arch>` answers `protocols`, `filename`, `download_url`, `shasums_url`, `shasums_signature_url`, `shasum` (SHA-256 of the zip), `signing_keys.gpg_public_keys[]` (`key_id`, `ascii_armor`), and `packages` with `hashes` and `package_size` for every platform
- `registry.opentofu.org` answers `packages` with `zh:` and `h1:` for all 16 platforms of `digitalocean/digitalocean` v2.109.0, so a pin records every platform's hashes from one call
- Download URLs point at the vendor's own GitHub release (`digitalocean/terraform-provider-digitalocean` releases), the same for both registries
- `registry.terraform.io` terms allow downloads "solely for use with, or in support of, HashiCorp Terraform", so a non-Terraform engine resolves through `registry.opentofu.org`, a network mirror (`provider-network-mirror-protocol.mdx`), or an OCI mirror (`internal/getproviders/oci_registry_mirror_source.go`)
- Version constraints (`~>`, `>=`) are Terraform's own grammar (`getproviders.ParseVersionConstraints`), which Rust's `semver` requirements do not parse; an engine pinning one exact version per provider needs no constraint resolver

### [04.2]-[HASHES_AND_SIGNING]

- `zh:` is the SHA-256 hex of the distribution zip, the value `shasum` and `SHA256SUMS` hold
- `h1:` is Go's `dirhash.Hash1` over the unpacked files, verifiable against an extracted directory where `zh:` is not (`internal/getproviders/hash.go`)
- `.terraform.lock.hcl` holds, per provider, `version`, `constraints`, and `hashes` (`internal/depsfile/locks_file.go`); the file is the CLI's record, and an engine stores the same facts in its own pins
- Signing is GPG over `SHA256SUMS`: OpenTofu checks the detached signature against the registry's keys with ProtonMail's `go-crypto` (`package_authentication.go`)
- OpenTofu enforces a signature whenever the registry returns a key, and for its default registry skips the check where no key is published unless `OPENTOFU_ENFORCE_GPG_VALIDATION=true` (`ShouldEnforceGPGValidationForProvider`)
- OpenTofu's registry takes keys from public organization members, checks expiry at submission, and since 2026-06-30 accepts expired keys that signed older releases (`opentofu/registry` `PROCEDURES.md`, #4560)
- Live answers carried keys for `digitalocean/digitalocean` (`F82037E524B9C0E8`) and `hashicorp/random` (`0C0AF313E5FD9F80`)

### [04.3]-[PLATFORMS]

Newest stable release of each provider on `registry.opentofu.org`, every one with `linux_amd64`, `linux_arm64`, and `darwin_arm64` builds:

| [INDEX] | [PROVIDER]                  | [VERSION] | [PROTOCOL] | [LICENSE]    |
| :-----: | :-------------------------- | :-------: | :--------: | :----------- |
|  [01]   | `hashicorp/aws`             |  6.74.0   |    5.0     | MPL-2.0      |
|  [02]   | `hashicorp/google`          |  8.12.0   |    5.0     | MPL-2.0      |
|  [03]   | `hashicorp/azurerm`         |  5.15.0   |    5.0     | MPL-2.0      |
|  [04]   | `hashicorp/random`          |   3.9.1   |    5.0     | MPL-2.0      |
|  [05]   | `cloudflare/cloudflare`     |  5.29.0   |    6.0     | Apache-2.0   |
|  [06]   | `digitalocean/digitalocean` |  2.109.0  |    5.0     | MPL-2.0      |
|  [07]   | `hostinger/hostinger`       |  0.1.23   |    5.0     | MPL-2.0      |
|  [08]   | `linode/linode`             |  4.10.0   |    5.0     | MPL-2.0      |
|  [09]   | `vultr/vultr`               |  2.33.2   |    5.0     | MPL-2.0      |
|  [10]   | `ovh/ovh`                   |  2.26.0   |    5.0     | MPL-2.0      |
|  [11]   | `backblaze/b2`              |  0.14.1   |    5.0     | GitHub: none |
|  [12]   | `dopplerhq/doppler`         |  1.23.2   |    5.0     | Apache-2.0   |
|  [13]   | `tailscale/tailscale`       |  0.30.0   |    5.0     | MIT          |
|  [14]   | `integrations/github`       |  6.13.0   |    5.0     | MIT          |

- Linux builds are static Go executables (`file` read `statically linked` for `hashicorp/random` linux arm64 and `digitalocean/digitalocean` linux amd64), so they run on musl hosts with no libc of their own
- Unpacked binaries measured 17.1 MB (`random`) and 25.6 MB (`digitalocean`)
- No provider in the table moved to a source-available license; HashiCorp's BUSL change of 2023 covers Terraform core, and HashiCorp's own providers remain MPL-2.0

## [05]-[SCHEMA_TO_TYPES]

`GetProviderSchema` answers, per provider binary version: the provider's configuration schema, `resource_schemas`, `data_source_schemas`, `ephemeral_resource_schemas`, `list_resource_schemas`, `state_store_schemas`, `action_schemas`, `functions`, `provider_meta`, and `server_capabilities`. Each `Schema` holds a `version` and a `Block` of `attributes` (name, JSON type bytes or a `nested_type` object, `required`, `optional`, `computed`, `sensitive`, `write_only`, `deprecated`, `description` with its kind) and `block_types` (nesting mode, `min_items`, `max_items`). Identity schemas come from `GetResourceIdentitySchemas`.

How peers turned that into typed SDKs:
- Pulumi `tfgen` lowers the schema into a Pulumi package schema (`pkg/tfgen/generate.go`), with per-provider overlays (`pkg/tfbridge/info`) for renames, tokens, and `MaxItemsOne`, and language generators write each SDK
- `cdktf` ran `terraform init` then `terraform providers schema -json` (`packages/@cdktf/provider-schema/src/provider-schema.ts`) and generated jsii constructs, published as prebuilt `@cdktf/provider-*` packages
- `cdktf` was archived on 2025-12-10 because it "did not find product-market fit at scale", by its own README; CDK Terrain (`open-constructs/cdk-terrain`) continues the fork
- Upjet writes Go API types, CRDs, and one controller per resource from the same JSON

Zirbana's pipeline would absorb provider schemas with no hand-written type per vendor resource:
- `cargo xtask write` starts each pinned provider binary through the engine's own host, calls `GetProviderSchema` and `GetResourceIdentitySchemas`, and writes one committed snapshot per provider version in proto3's JSON mapping (`prost-reflect` serializes any message by its descriptor)
- Generator in `codegen` lowers each snapshot into Rust types of `providers`: a struct per resource type, a field per attribute, nested types per block with `SINGLE`, `LIST`, `SET`, `MAP`, and `GROUP` as their Rust forms, deriving `serde` and `schemars`, marked generated and checked stale by `cargo xtask check` as `zirbana.schema.json` is
- Those types then reach `zirbana.schema.json` and every declaring package through the existing description reader, as any option type does
- Descriptions from SDKv2 providers are often empty, and their text lives in each provider repository's Markdown (`docs/resources/*.md`, older `website/docs/r/*.html.markdown`), the source Pulumi reads
- What a consumer states at `digitalocean.server({...})` stays a product choice of which generated fields a form exposes; the generated type is what the vendor driver sends

## [06]-[RISKS]

| [INDEX] | [RISK]             | [FACT]                                                                                                                        |
| :-----: | :----------------- | :---------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | Protocol stability | Tagged `.proto` files are immutable and minors additive, while OpenTofu's v1 promises cover only the client side of providers |
|  [02]   | Protocol owner     | HashiCorp (IBM) defines each version; OpenTofu copies it a release behind (6.10 against 6.11)                                 |
|  [03]   | Feature divergence | Actions, list resources, state stores, config generation, and deferral run in Terraform alone; OpenTofu #3309 tracks actions  |
|  [04]   | Provider SDK mix   | 13 of 14 major providers serve protocol 5, mostly SDKv2 or muxed with `legacy_type_system` plans                              |
|  [05]   | Core expectations  | Section 01.5's ten rules are the host's to reproduce, and every peer host copies or adapts Terraform's Go for them            |
|  [06]   | Quirks by text     | Not-found and identity states surface as diagnostics that hosts match by summary text per provider                            |
|  [07]   | State upgrades     | Providers reset or change schema versions across SDK moves, and Pulumi's failures in section 02.3 came from that              |
|  [08]   | Registry terms     | `registry.terraform.io` is for Terraform alone                                                                                |
|  [09]   | Signing gaps       | OpenTofu's default registry installs a provider with no published key unless enforcement is set                               |
|  [10]   | Process cost       | One Go process per provider configuration; resident memory of large providers is unresolved                                   |

## [07]-[BUILD]

### [07.1]-[CRATES]

Workspace pins already hold `tonic` 0.14.9, `tonic-prost` 0.14.9, `prost` 0.14.6, `hyper`, `hyper-util`, `tower-service`, `rustls` through `hyper-rustls` with `aws-lc-rs`, `flate2`, `tar`, `semver`, and a SHA-256:

| [INDEX] | [CRATE]                   | [VERSION] | [LICENSE]         | [ROLE]                                                                                   |
| :-----: | :------------------------ | :-------: | :---------------- | :--------------------------------------------------------------------------------------- |
|  [01]   | `tonic-prost-build`       |  0.14.9   | MIT               | Client stubs of `tfplugin5`, `tfplugin6`, go-plugin's gRPC services                      |
|  [02]   | `protox`                  |  0.10.0   | MIT OR Apache-2.0 | Pure-Rust `.proto` compiler on prost 0.14; no `protoc` on any machine                    |
|  [03]   | `rmpv`                    |   1.3.1   | MIT               | MessagePack values with extensions, under the cty codec                                  |
|  [04]   | `rustls` with `aws-lc-rs` |  0.23.46  | Apache-2.0 OR MIT | P-521 verification for AutoMTLS, which `ring` lacks                                      |
|  [05]   | `rcgen`                   |  0.14.10  | MIT OR Apache-2.0 | Host certificate for AutoMTLS                                                            |
|  [06]   | `pgp`                     |  0.21.1   | MIT OR Apache-2.0 | Detached signature of `SHA256SUMS`; `sequoia-openpgp` is LGPL, which `deny.toml` refuses |
|  [07]   | `zip`                     |   9.9.0   | MIT               | Provider archive unpacked into the engine's folder                                       |
|  [08]   | `prost-reflect`           |  0.16.5   | MIT OR Apache-2.0 | Proto3 JSON of schema snapshots, codegen alone                                           |

Build steps:
- Proto files: Terraform v1.17.2's `docs/plugin-protocol/tfplugin5.proto` (5.10) and `tfplugin6.proto` (6.11) with their MPL-2.0 license, and go-plugin v1.8.0's `grpc_broker.proto`, `grpc_controller.proto`, `grpc_stdio.proto`, held unmodified in the protocol module and replaced whole at each new tag
- Generation: `protox::compile` to a `FileDescriptorSet`, then `tonic_prost_build::configure().build_server(false).compile_fds(..)`, as a build script of the protocol module or as `cargo xtask write` output committed beside the protos
- Transport: tonic's `Endpoint::connect_with_connector` over a `tower` service that opens the handshake's Unix socket (`tokio::net::UnixStream`) or TCP address, the same `tower` route the BuildKit client of `drivers` uses
- TLS: plaintext over the Unix socket is go-plugin's own mode with `PLUGIN_CLIENT_CERT` unset; AutoMTLS needs a rustls `ServerCertVerifier` pinning the handshake's DER and checking signatures through aws-lc-rs, since webpki refuses a `CA:TRUE` end entity (`CaUsedAsEndEntity`)

### [07.2]-[ENGINE_PARTS]

What the engine holds, under `drivers` (`vendor`) and `store`:

| [INDEX] | [PART]           | [DUTY]                                                                                                                |
| :-----: | :--------------- | :-------------------------------------------------------------------------------------------------------------------- |
|  [01]   | Protocol module  | Generated stubs of both majors, a v5 to v6 conversion of requests and answers at one boundary                         |
|  [02]   | Plugin client    | Child process with cookie and versions, handshake parse and version check, connect, stdio stream, stop, shutdown      |
|  [03]   | Cty codec        | Schema-typed MessagePack and JSON values, unknowns with refinements, sets, dynamic values                             |
|  [04]   | Core rules       | Section 01.5's ten rules over decoded values                                                                          |
|  [05]   | Registry client  | Discovery, versions, download metadata, archive fetch, `zh:` check, GPG check of `SHA256SUMS`                         |
|  [06]   | Pins             | Per provider in `providers`: address, version, protocol, `zh:` and `h1:` per platform                                 |
|  [07]   | State record     | Per resource: provider address and version, type, schema version, JSON state, private bytes, identity and its version |
|  [08]   | Planner link     | Prior, config, and planned values with paths of `requires_replace`, write-only, and sensitive attributes              |
|  [09]   | Schema snapshots | Committed per provider version, read by `codegen`                                                                     |

What Zirbana writes itself, and why no tool does:
- Plugin client: no maintained Rust go-plugin client exists (section 03), and go-plugin's handshake is a small documented contract over standard gRPC
- Cty codec: no maintained Rust crate implements `object-wire-format.md` for a host; `magma-cty` is a one-star project and `tf-provider`'s values serve the provider side
- Core rules: no host library exposes them outside Go, and Pulumi and Upjet each copy Terraform's Go source to get them
- Registry client: the protocol is JSON endpoints and a signature check; no Rust client with OpenTofu's signing policy exists
- Lowering of schema snapshots into Rust types: Zirbana's description format is its own, as Pulumi's `tfgen` is Pulumi's
- No `.terraform.lock.hcl` or HCL writer enters: pins in `providers` hold every hash the registry's `packages` answer gives, verified by `zh:` against the downloaded zip

### [07.3]-[LIMITS]

Every limit route (A) imposes:
- Vendor reach is the set of published providers at their own coverage and quality; a vendor or resource with no provider needs a provider written first, in Go or in Rust through `tf-provider`
- Resource shapes are each provider's: attribute names, blocks, sets, id and import formats, and which changes replace
- Each provider configuration is one Go child process, downloaded per OS and architecture, 17 to 26 MB where measured, cloud providers unmeasured
- Protocol evolution is HashiCorp's; Terraform-only RPCs (list resources, actions, state stores, config generation) reach Zirbana only from the Terraform copy of the proto, and only from providers whose SDK serves them
- Planning across dependent resources in one pass needs the planner to carry unknown values with refinements; otherwise values cross units as known values, as the current design does
- Discovery of objects no state records needs `ListResource`, and which providers of section 04.3 serve it is unread
- Long creates block in one unary `ApplyResourceChange`, bounded by the provider's own `timeouts` block, with no progress stream
- Signing assurance stops at the keys a registry publishes
- `registry.terraform.io` is closed to the engine by its terms
- Credentials reach a provider as its configuration or as its process's environment, one process per credential set

## [08]-[SOURCES]

| [INDEX] | [SOURCE]                                                                                                                                                                                                         | [DATE]     |
| :-----: | :--------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | :--------- |
|  [01]   | `opentofu/opentofu` v1.13.10: `docs/plugin-protocol`, `internal/plugin`, `internal/plugin6`, `internal/plans/objchange`, `internal/tofu`, `internal/getproviders`, `internal/depsfile`, `website/docs/internals` | 2026-11-23 |
|  [02]   | `hashicorp/terraform` v1.17.2: `docs/plugin-protocol`, `internal/plugin6`, `internal/command/arguments`, `LICENSE`                                                                                               | 2026-11-11 |
|  [03]   | `hashicorp/terraform-plugin-go` v0.31.0: `tfprotov5`, `tfprotov6`                                                                                                                                                | 2026-03-10 |
|  [04]   | `hashicorp/go-plugin` v1.8.0: `server.go`, `client.go`, `mtls.go`, `grpc_server.go`, `grpc_client.go`, `internal/plugin`                                                                                         | 2026-04-29 |
|  [05]   | `hashicorp/terraform-plugin-sdk` v2.41.1: `helper/schema/core_schema.go`, `grpc_provider.go`                                                                                                                     | 2026-11-18 |
|  [06]   | `zclconf/go-cty` v1.17.0: `cty/msgpack`                                                                                                                                                                          | 2025-09-05 |
|  [07]   | `pulumi/pulumi-terraform-bridge` v3.143.0: `docs`, `dynamic`, `pkg/vendored`, `pkg/tfbridge`, `pkg/pf`, `pkg/tfgen`                                                                                              | 2026-11-04 |
|  [08]   | `pulumi/pulumi-terraform-provider` v1.5.1                                                                                                                                                                        | 2026-10-28 |
|  [09]   | `crossplane/upjet` v2.5.1: `pkg/controller`                                                                                                                                                                      | 2026-09-30 |
|  [10]   | `pleme-io/magma` `main`: `magma-protocol`, `magma-plugin`, `magma-cty`                                                                                                                                           | 2026-11-29 |
|  [11]   | `aneoconsulting/tf-provider` `main`                                                                                                                                                                              | 2026-04-16 |
|  [12]   | `hashicorp/terraform-cdk` `README.md`, `packages/@cdktf/provider-schema`                                                                                                                                         | 2026-11-29 |
|  [13]   | `rustls/rustls` v/0.23.46 `rustls/src/crypto/{aws_lc_rs,ring}/mod.rs`; `rustls/webpki` v/0.103.17 `src/verify_cert.rs`                                                                                           | 2026-10-14 |
|  [14]   | `hyperium/tonic` `tonic-prost-build-v0.14.9` `tonic-prost-build/src/lib.rs`                                                                                                                                      | 2026-10-29 |
|  [15]   | crates.io API: `tonic-prost-build`, `protox`, `rmpv`, `rcgen`, `pgp`, `sequoia-openpgp`, `zip`, `prost-reflect`, `magma-*`, `tf-provider`, `grr-plugin`, `tf-bindgen`, `tfschema-bindgen`                        | 2026-11-29 |
|  [16]   | `registry.opentofu.org` and `registry.terraform.io`: `/.well-known/terraform.json`, `/v1/providers/<ns>/<type>/versions`, `/download/<os>/<arch>`                                                                | 2026-11-29 |
|  [17]   | Probe of `hashicorp/random` v3.9.1 darwin arm64: handshake line, AutoMTLS certificate                                                                                                                            | 2026-11-29 |
|  [18]   | https://www.pulumi.com/docs/iac/concepts/providers/any-terraform-provider/                                                                                                                                       | 2026-11-29 |
|  [19]   | https://www.pulumi.com/blog/any-terraform-provider/                                                                                                                                                              | 2024-08-29 |
|  [20]   | https://github.com/pulumi/pulumi-terraform-bridge/issues/1785                                                                                                                                                    | 2024-03-22 |
|  [21]   | https://github.com/pulumi/pulumi-terraform-bridge/issues/2598                                                                                                                                                    | 2024-11-06 |
|  [22]   | https://github.com/pulumi/pulumi-terraform-bridge/issues/1504                                                                                                                                                    | 2026-11-29 |
|  [23]   | https://github.com/pulumi/pulumi-terraform-bridge/issues/1895                                                                                                                                                    | 2026-11-29 |
|  [24]   | https://github.com/pulumi/pulumi-terraform-bridge/issues/2660                                                                                                                                                    | 2024-11-22 |
|  [25]   | https://github.com/pulumi/pulumi-terraform-bridge/issues/2979                                                                                                                                                    | 2026-11-29 |
|  [26]   | https://github.com/pulumi/pulumi-terraform-bridge/issues/2914                                                                                                                                                    | 2026-11-29 |
|  [27]   | https://github.com/pulumi/pulumi-terraform-bridge/issues/1667                                                                                                                                                    | 2024-02-01 |
|  [28]   | https://github.com/pulumi/pulumi-cloudflare/issues/1156                                                                                                                                                          | 2026-11-29 |
|  [29]   | https://github.com/pulumi/pulumi-cloudflare/issues/1497                                                                                                                                                          | 2026-02-18 |
|  [30]   | https://github.com/pulumi/pulumi-terraform-bridge/issues/3388                                                                                                                                                    | 2026-11-29 |
|  [31]   | https://github.com/axiomhq/terraform-provider-axiom/pull/98                                                                                                                                                      | 2026-11-29 |
|  [32]   | https://github.com/pulumi/pulumi-terraform-bridge/issues/2938                                                                                                                                                    | 2025-03-10 |
|  [33]   | https://github.com/pulumi/pulumi-terraform-bridge/issues/3201                                                                                                                                                    | 2025-10-07 |
|  [34]   | https://github.com/pulumi/pulumi-terraform-bridge/issues/3306                                                                                                                                                    | 2026-01-21 |
|  [35]   | https://github.com/pulumi/pulumi-terraform-bridge/issues/3231                                                                                                                                                    | 2025-11-03 |
|  [36]   | https://github.com/pulumi/pulumi-terraform-bridge/issues/1028                                                                                                                                                    | 2023-04-24 |
|  [37]   | https://github.com/pulumi/pulumi-terraform-bridge/issues/1051                                                                                                                                                    | 2023-04-28 |
|  [38]   | https://github.com/pulumi/pulumi-terraform-bridge/issues/3284                                                                                                                                                    | 2025-12-22 |
|  [39]   | https://github.com/crossplane/upjet/pull/294                                                                                                                                                                     | 2023-11-16 |
|  [40]   | https://github.com/crossplane-contrib/provider-upjet-alibabacloud/releases                                                                                                                                       | 2026-11-29 |
|  [41]   | https://github.com/SAP/crossplane-provider-btp/issues/207                                                                                                                                                        | 2026-11-29 |
|  [42]   | https://github.com/opentofu/opentofu/issues/3309                                                                                                                                                                 | 2025-09-26 |
|  [43]   | https://opentofu.org/docs/cli/plugins/signing/                                                                                                                                                                   | 2026-11-29 |
|  [44]   | https://opentofu.org/docs/language/v1-compatibility-promises/                                                                                                                                                    | 2026-11-29 |
|  [45]   | https://github.com/opentofu/registry/blob/main/PROCEDURES.md                                                                                                                                                     | 2026-11-29 |
|  [46]   | https://github.com/opentofu/registry/pull/4560                                                                                                                                                                   | 2026-06-30 |
|  [47]   | https://registry.terraform.io/terms                                                                                                                                                                              | 2026-11-29 |
|  [48]   | https://spacelift.io/blog/terraform-license-change                                                                                                                                                               | 2026-09-02 |
|  [49]   | https://www.hashicorp.com/en/license-faq                                                                                                                                                                         | 2026-11-29 |

Dates name a release or publication where one exists, otherwise the read date.

## [09]-[UNRESOLVED]

- Resident memory and schema size of the large providers (`hashicorp/aws`, `hashicorp/google`, `hashicorp/azurerm`): one `GetProviderSchema` call and a process read per provider settle both
- Share of SDKv2 attributes with empty `description` in each major provider's schema: a count over a schema snapshot
- Whether code generated from MPL-2.0 `.proto` files carries MPL-2.0 file terms; Pulumi (Apache-2.0) and magma (MIT) each hold copies, which settles practice and not law
- `backblaze/b2` license: GitHub reports no SPDX id, and its `LICENSE` file is unread
- Whether `terraform-plugin-go`'s `main` holds the 6.11 additions unreleased, read from its `main` branch
- Whether Spacelift and env0 host providers themselves or drive the `tofu` and `terraform` CLIs alone: their runner documentation, unread
